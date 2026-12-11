//! `<selectedcontent>` (HTML customizable select): the element shows a copy
//! of its select's selected option, kept up to date as the selectedness
//! changes.
//!
//! As in Chromium, every selectedcontent of a select is kept up to date (not
//! one inside another selectedcontent or a nested select), and not while the
//! select is `multiple`. The steps:
//!
//! - a selectedcontent's post-connection steps fill it (insertion while
//!   connected);
//! - an option's insertion, an attribute that can change the selectedness
//!   (`selected`, `disabled`, `multiple`, `size`) and `option.selected` update
//!   the select when its selected option changed ("ask for a reset");
//! - `select.value`, `select.selectedIndex` and a form reset update it always;
//! - an option's removal or move, and a selectedcontent's move into another
//!   select, update in a microtask (`run_selectedcontent_updates`, run by the
//!   bindings with the mutation observer microtask).
//!
//! The parser's own step (clone an option into selectedcontent when popped)
//! is `Dom::maybe_clone_option_into_selectedcontent`. Nothing here runs
//! before a document has created a selectedcontent (`selectedcontent_seen`).

use markup5ever::local_name;

use crate::dom::Dom;
use crate::error::DomResult;
use crate::node::{NodeId, NIL};

impl Dom {
    pub(crate) fn is_selectedcontent(&self, i: u32) -> bool {
        self.html_local(i).is_some_and(|l| &**l == "selectedcontent")
    }

    fn has_ancestor_select(&self, node: u32) -> bool {
        let mut p = self.n(node).parent;
        while p != NIL {
            if self.html_local(p) == Some(&local_name!("select")) {
                return true;
            }
            p = self.n(p).parent;
        }
        false
    }

    fn selectedcontent_attr_target(&self, select: u32) -> Option<u32> {
        let target = self
            .invoker_target(self.id_of(select), crate::dom::InvokerTarget::SelectedContentElement)
            .ok()
            .flatten()?;
        let sc = self.check(target).ok()?;
        (self.is_selectedcontent(sc) && !self.has_ancestor_selectedcontent(sc)).then_some(sc)
    }

    fn has_ancestor_selectedcontent(&self, node: u32) -> bool {
        let mut p = self.n(node).parent;
        while p != NIL {
            if self.is_selectedcontent(p) {
                return true;
            }
            p = self.n(p).parent;
        }
        false
    }

    /// The select a selectedcontent shows the option of: its nearest select
    /// ancestor (when not inside another selectedcontent or nested select),
    /// else a `<select>` referencing it via `selectedcontentelement`.
    fn selectedcontent_select(&self, sc: u32) -> u32 {
        let mut p = self.n(sc).parent;
        while p != NIL {
            match self.html_local(p).map(|l| &**l) {
                Some("select") => {
                    return if self.has_ancestor_select(p) { NIL } else { p };
                }
                Some("selectedcontent") => return NIL,
                _ => {}
            }
            p = self.n(p).parent;
        }
        if self.selectedcontent_attr_seen {
            let root = self.root_idx(sc);
            let mut cur = self.following_in(root, root);
            while cur != NIL {
                if self.html_local(cur) == Some(&local_name!("select"))
                    && !self.has_ancestor_select(cur)
                    && self.selectedcontent_attr_target(cur) == Some(sc)
                {
                    return cur;
                }
                cur = self.following_in(cur, root);
            }
        }
        NIL
    }

    /// The selectedcontent elements `select` keeps up to date, tree order:
    /// its descendants outside nested selects and other selectedcontents,
    /// plus any `selectedcontentelement` target
    /// (none if `select` itself is nested inside another select).
    pub(crate) fn select_selectedcontents(&self, select: u32) -> Vec<u32> {
        if self.has_ancestor_select(select) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cur = self.n(select).first_child;
        while cur != NIL {
            let descend = match self.html_local(cur).map(|l| &**l) {
                Some("selectedcontent") => {
                    out.push(cur);
                    false
                }
                Some("select") => false,
                _ => self.n(cur).element().is_some(),
            };
            cur = if descend { self.following_in(cur, select) } else { self.following_skipping(cur, select) };
        }
        if self.selectedcontent_attr_seen || !self.invoker_targets.is_empty() {
            if let Some(sc) = self.selectedcontent_attr_target(select) {
                if !out.contains(&sc) {
                    out.push(sc);
                }
            }
        }
        out
    }

    /// The option `select`'s selectedcontents show: its first selected
    /// option, `Some(NIL)` when none is, `None` for a multiple select (whose
    /// selectedcontents are not kept up to date).
    fn selectedcontent_shown_option(&self, select: u32) -> Option<u32> {
        let e = self.n(select).element()?;
        if e.attr_local(&local_name!("multiple")).is_some() {
            return None;
        }
        Some(self.selected_options_idx(select).first().copied().unwrap_or(NIL))
    }

    /// Fills `sc` with clones of `option`'s children (empties it for NIL).
    fn fill_selectedcontent(&mut self, option: u32, sc: u32) {
        let was = std::mem::replace(&mut self.selectedcontent_updating, true);
        let id = self.id_of(sc);
        let _: DomResult<()> = if option == NIL {
            if self.n(sc).first_child == NIL {
                Ok(())
            } else {
                self.replace_all(id, None)
            }
        } else {
            self.clone_selected_option_into(option, sc)
        };
        self.selectedcontent_updating = was;
    }

    /// Fills `sc`, one of `select`'s selectedcontents, from `option`, the selected one. When the
    /// select's selectedcontents show another option (or none is recorded), the select's update
    /// fills them all and records it: a later change that leaves the selected option as it is
    /// then updates nothing (a list box without a selected option keeps its selectedcontent when
    /// an unselected option is removed), and none is left showing an option no longer selected.
    fn fill_one_selectedcontent(&mut self, select: u32, option: u32, sc: u32) {
        let shown = self.n(select).element().and_then(|e| e.control()).and_then(|c| c.selectedcontent_option);
        if shown == Some(option) {
            self.fill_selectedcontent(option, sc);
        } else {
            self.update_select_selectedcontent(select, true);
        }
    }

    /// Fills `sc` with `<div>` wrappers containing clones of each selected
    /// option's children for `<select multiple>`.
    fn fill_selectedcontent_multiple(&mut self, select: u32, sc: u32) {
        let was = std::mem::replace(&mut self.selectedcontent_updating, true);
        let options = self.selected_options_idx(select);
        let _: DomResult<()> = (|| {
            let sc_id = self.id_of(sc);
            if options.is_empty() {
                if self.n(sc).first_child != NIL {
                    self.replace_all(sc_id, None)?;
                }
                return Ok(());
            }
            let doc = self.id_of(self.n(sc).owner_doc);
            let fragment = self.create_fragment(doc)?;
            for opt in options {
                let div = self.create_element(doc, "div")?;
                let children: Vec<NodeId> = self.child_idx_iter(opt).map(|c| self.id_of(c)).collect();
                for child in children {
                    let clone = self.clone_node(child, true, None)?;
                    self.append_child(div, clone)?;
                }
                self.append_child(fragment, div)?;
            }
            self.replace_all(sc_id, Some(fragment))
        })();
        self.selectedcontent_updating = was;
    }

    /// Whether `select` is a `<select multiple>` that updates `<selectedcontent>`
    /// (dropdown `<select multiple size="1">`, not a multi-select listbox).
    fn is_multiple_selectedcontent(&self, select: u32) -> bool {
        self.is_multiple(select) && self.is_select_dropdown_box_idx(select)
    }

    /// The parser inserted node `n` (`<selectedcontent>` or `<option>`).
    pub(crate) fn selectedcontent_parsed(&mut self, n: u32) {
        if self.html_local(n) == Some(&local_name!("option")) {
            let select = self.option_nearest_ancestor_select(n);
            if select != NIL && !self.is_multiple(select) {
                self.update_select_selectedcontent(select, false);
            }
            return;
        }
        if !self.is_selectedcontent(n) {
            return;
        }
        let select = self.selectedcontent_select(n);
        if select == NIL || self.is_multiple(select) {
            if select != NIL {
                self.note_selectedcontent_option(select, NIL);
            }
            return;
        }
        if let Some(option) = self.selectedcontent_shown_option(select) {
            self.fill_one_selectedcontent(select, option, n);
            self.note_selectedcontent_option(select, option);
        } else {
            self.note_selectedcontent_option(select, NIL);
        }
    }

    /// The parser popped `</select>`: fill `<selectedcontent>`s of a
    /// `<select multiple size="1">` once all its `<selectedcontent>`s and `<option>`s exist.
    pub(crate) fn selectedcontent_select_popped(&mut self, select: u32) {
        if self.html_local(select) == Some(&local_name!("select")) && self.is_multiple_selectedcontent(select) {
            self.update_select_selectedcontent(select, true);
        }
    }

    /// Records the option `select`'s selectedcontents were filled from.
    pub(crate) fn note_selectedcontent_option(&mut self, select: u32, option: u32) {
        if let Some(e) = self.n_mut(select).element_mut() {
            e.control_or_insert().selectedcontent_option = Some(option);
        }
    }

    fn set_selectedcontent_flags(&mut self, select: u32, pending: Option<bool>, queued: Option<bool>) {
        if let Some(e) = self.n_mut(select).element_mut() {
            let c = e.control_or_insert();
            if let Some(p) = pending {
                c.pending_selectedcontent_update = p;
            }
            if let Some(q) = queued {
                c.queued_selectedcontent_update = q;
            }
        }
    }

    /// Updates `select`'s selectedcontents to its selected option: always
    /// when `force`, else only when that option is not the one they show.
    pub(crate) fn update_select_selectedcontent(&mut self, select: u32, force: bool) {
        if !self.selectedcontent_seen || self.selectedcontent_updating || select == NIL {
            return;
        }
        self.set_selectedcontent_flags(select, Some(false), Some(false));
        if self.is_multiple_selectedcontent(select) {
            self.note_selectedcontent_option(select, NIL);
            for sc in self.select_selectedcontents(select) {
                self.fill_selectedcontent_multiple(select, sc);
                if self.selectedcontent_flushing && !self.selectedcontent_filled_in_flush.contains(&sc) {
                    self.selectedcontent_filled_in_flush.push(sc);
                }
            }
            return;
        }
        let Some(option) = self.selectedcontent_shown_option(select) else { return };
        let shown = self.n(select).element().and_then(|e| e.control()).and_then(|c| c.selectedcontent_option);
        if !force && shown == Some(option) {
            return;
        }
        self.note_selectedcontent_option(select, option);
        for sc in self.select_selectedcontents(select) {
            self.fill_selectedcontent(option, sc);
            if self.selectedcontent_flushing && !self.selectedcontent_filled_in_flush.contains(&sc) {
                self.selectedcontent_filled_in_flush.push(sc);
            }
        }
    }

    /// `update_select_selectedcontent(select, true)` for the bindings: a
    /// form reset changed the select's selectedness.
    pub fn selectedcontent_after_reset(&mut self, select: NodeId) -> DomResult<()> {
        let s = self.check(select)?;
        self.update_select_selectedcontent(s, true);
        Ok(())
    }

    /// Queues a microtask update for `select` (when `force` is true, updates
    /// all of `select`'s `<selectedcontent>`s even if `selectedcontent_option`
    /// matches).
    pub(crate) fn queue_selectedcontent_update(&mut self, select: u32, force: bool) {
        if !self.selectedcontent_seen || self.selectedcontent_updating || select == NIL {
            return;
        }
        self.set_selectedcontent_flags(select, None, Some(true));
        let id = self.id_of(select);
        if let Some(existing) = self.selectedcontent_pending.iter_mut().find(|(n, _)| *n == id) {
            existing.1 |= force;
            return;
        }
        if self.add_ref(id).is_ok() {
            self.selectedcontent_pending.push((id, force));
            self.touch_hook();
        }
    }

    /// Whether `run_selectedcontent_updates` has anything to do.
    pub fn has_selectedcontent_updates(&self) -> bool {
        !self.selectedcontent_pending.is_empty()
    }

    /// Runs the updates queued for a microtask: only updates `select` if
    /// `queued_selectedcontent_update` is still set (not superseded by a
    /// synchronous update).
    pub fn run_selectedcontent_updates(&mut self) {
        for (id, force) in std::mem::take(&mut self.selectedcontent_pending) {
            if let Ok(i) = self.check(id) {
                let still_queued = self
                    .n(i)
                    .element()
                    .and_then(|e| e.control())
                    .is_some_and(|c| c.queued_selectedcontent_update);
                if still_queued {
                    self.update_select_selectedcontent(i, force);
                }
            }
            self.release(id);
        }
    }

    /// The select whose list of options an option inserted into `parent`
    /// joins (the option element nearest ancestor select rules, from
    /// `parent`).
    fn select_for_options_under(&self, parent: u32) -> u32 {
        let mut optgroup = false;
        let mut p = parent;
        while p != NIL {
            match self.html_local(p).map(|l| &**l) {
                Some("datalist" | "hr" | "option" | "selectedcontent") => return NIL,
                Some("optgroup") => {
                    if optgroup {
                        return NIL;
                    }
                    optgroup = true;
                }
                Some("select") => return p,
                _ => {}
            }
            p = self.n(p).parent;
        }
        NIL
    }

    /// Whether `node`'s inclusive subtree holds an option.
    fn subtree_has_option(&self, node: u32) -> bool {
        let mut cur = node;
        while cur != NIL {
            if self.html_local(cur) == Some(&local_name!("option")) {
                return true;
            }
            cur = self.following_in(cur, node);
        }
        false
    }

    /// After `nodes` were inserted into `parent`: connected insertions defer
    /// updates to post-connection steps (`selectedcontent_post_connection` and
    /// `option_post_connection` in tree order with `<script>`); disconnected
    /// insertions update the disconnected `<select>` immediately.
    pub(crate) fn selectedcontent_after_insert(&mut self, nodes: &[u32], parent: u32, connected: bool) {
        if self.selectedcontent_updating || !connected {
            return;
        }
        let select = self.select_for_options_under(parent);
        if select != NIL && nodes.iter().any(|&k| self.subtree_has_option(k)) {
            self.set_selectedcontent_flags(select, Some(true), None);
        }
    }

    /// Marks the start of a post-connection flush batch in `flush_mutation_events`.
    pub fn begin_selectedcontent_flush(&mut self) {
        self.selectedcontent_flushing = true;
        self.selectedcontent_filled_in_flush.clear();
    }

    /// Clears the per-flush-batch deduplication set at the end of `flush_iframes`.
    pub fn clear_selectedcontent_filled_in_flush(&mut self) {
        self.selectedcontent_flushing = false;
        self.selectedcontent_filled_in_flush.clear();
    }

    /// Post-connection step for `<selectedcontent>` (`IframeChange::SelectedContent`).
    pub fn selectedcontent_post_connection(&mut self, sc: NodeId) {
        let Ok(sc) = self.check(sc) else { return };
        if !self.selectedcontent_seen || self.selectedcontent_updating || !self.is_connected_idx(sc) {
            return;
        }
        if self.selectedcontent_filled_in_flush.contains(&sc) {
            return;
        }
        let select = self.selectedcontent_select(sc);
        if select == NIL {
            return;
        }
        let (pending, queued) = self
            .n(select)
            .element()
            .and_then(|e| e.control())
            .map(|c| (c.pending_selectedcontent_update, c.queued_selectedcontent_update))
            .unwrap_or((false, false));
        if queued {
            return;
        }
        if pending {
            self.update_select_selectedcontent(select, false);
        } else if self.is_multiple_selectedcontent(select) {
            self.fill_selectedcontent_multiple(select, sc);
        } else if let Some(option) = self.selectedcontent_shown_option(select) {
            self.fill_one_selectedcontent(select, option, sc);
        }
    }

    /// Post-connection step for `<option>` (`IframeChange::Option`).
    pub fn option_post_connection(&mut self, opt: NodeId) {
        let Ok(opt) = self.check(opt) else { return };
        if !self.selectedcontent_seen || self.selectedcontent_updating || !self.is_connected_idx(opt) {
            return;
        }
        let select = self.option_nearest_ancestor_select(opt);
        if select == NIL {
            return;
        }
        let pending = self
            .n(select)
            .element()
            .and_then(|e| e.control())
            .is_some_and(|c| c.pending_selectedcontent_update);
        if pending {
            self.update_select_selectedcontent(select, false);
        }
    }

    /// Before `node` moves: its selectedcontents with the select each shows.
    pub(crate) fn selectedcontents_before_move(&self, node: u32) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let mut cur = node;
        while cur != NIL {
            if self.is_selectedcontent(cur) {
                out.push((cur, self.selectedcontent_select(cur)));
            }
            cur = self.following_in(cur, node);
        }
        out
    }

    /// After `node` moved: options that joined a select queue its update
    /// (the select they left queued its own on leaving), and a selectedcontent
    /// now in another select queues filling.
    pub(crate) fn selectedcontent_after_move(&mut self, node: u32, before: Vec<(u32, u32)>) {
        if self.selectedcontent_updating {
            return;
        }
        let select = self.select_for_options_under(self.n(node).parent);
        if select != NIL && self.subtree_has_option(node) {
            self.queue_selectedcontent_update(select, false);
        }
        for (sc, old) in before {
            let new_select = self.selectedcontent_select(sc);
            if new_select != old && new_select != NIL {
                self.queue_selectedcontent_update(new_select, true);
            }
        }
    }

    /// After attribute `local` of `i` changed: one that can change a
    /// select's selectedness asks it for a reset.
    pub(crate) fn selectedcontent_after_attr(&mut self, i: u32, local: &str) {
        match (self.html_local(i).map(|l| &**l), local) {
            (Some("select"), "selectedcontentelement") => {
                self.update_select_selectedcontent(i, true);
            }
            (Some("selectedcontent"), "id") if self.selectedcontent_attr_seen => {
                let select = self.selectedcontent_select(i);
                if select != NIL {
                    self.update_select_selectedcontent(select, true);
                }
            }
            (Some("select"), "multiple" | "size") => self.update_select_selectedcontent(i, false),
            (Some("option"), "selected" | "disabled") => {
                let select = self.option_nearest_ancestor_select(i);
                self.update_select_selectedcontent(select, false);
            }
            (Some("optgroup"), "disabled") => {
                let select = self.select_for_options_under(i);
                self.update_select_selectedcontent(select, false);
            }
            _ => {}
        }
    }
}
