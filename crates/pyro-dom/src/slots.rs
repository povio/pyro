//! Slot assignment changes ("signal a slot change"): after a mutation that
//! can reassign slottables, the slots whose assigned nodes differ from the
//! last observed list are queued for a `slotchange` event, which the
//! bindings fire in the mutation observer microtask.

use std::cell::RefCell;

use markup5ever::local_name;
use rustc_hash::FxHashMap;

use crate::dom::Dom;
use crate::error::DomResult;
use crate::node::{shadow_flags, NodeId, NodeKind, NIL};

struct ShadowSlotCache {
    /// Identity (index + generation) of the shadow root node, guarding against slot reuse.
    sr_id: NodeId,
    /// All `<slot>` elements in tree order in this shadow root.
    slots: Vec<u32>,
    /// First `<slot>` in tree order for each slot name (empty string for unnamed).
    first_by_name: FxHashMap<Box<str>, u32>,
    /// Assigned slottables per slot index (only for slots with >= 1 assigned node).
    assigned: FxHashMap<u32, Vec<u32>>,
    /// `(slot_version, manual_version)` when `assigned` was populated.
    assigned_ver: (u64, u64),
    assigned_valid: bool,
}

#[derive(Default)]
pub(crate) struct SlotState {
    /// Assigned nodes last observed per slot (by index).
    assignments: FxHashMap<u32, Vec<u32>>,
    /// Slots to fire `slotchange` at, in signal order.
    signaled: Vec<u32>,
    /// DOM "manually assigned nodes" of each slot `HTMLSlotElement.assign()` was called on
    /// (a node is in one slot's list at most), in the order given. They are its assigned nodes
    /// while the slot is in a shadow tree that assigns manually and they are children of its host.
    pub(crate) manual: FxHashMap<NodeId, Vec<NodeId>>,
    /// Lazily-built per-shadow-root slot lookup & assignment cache.
    root_caches: RefCell<FxHashMap<u32, ShadowSlotCache>>,
    /// Bumped on every `slot.assign(...)` mutation so cached assigned lists refresh.
    manual_version: u64,
    /// Bumped on shadow-host child, slot-tree, or `slot`/`name` attribute changes.
    slot_version: u64,
}

impl SlotState {
    #[inline]
    pub(crate) fn invalidate_root_slots(&mut self, sr: u32) {
        self.root_caches.get_mut().remove(&sr);
    }
}

impl Dom {
    /// Ensures `root_caches[sr]` has up-to-date `slots` and `first_by_name` for shadow root `sr`.
    fn ensure_root_slot_map(&self, sr: u32) {
        let sr_id = self.id_of(sr);
        {
            let caches = self.slot_state.root_caches.borrow();
            if caches.get(&sr).is_some_and(|c| c.sr_id == sr_id) {
                return;
            }
        }
        let mut slots = Vec::new();
        let mut first_by_name: FxHashMap<Box<str>, u32> = FxHashMap::default();
        let mut cur = self.n(sr).first_child;
        while cur != NIL {
            if self.is_slot(cur) {
                slots.push(cur);
                let name = self
                    .n(cur)
                    .element()
                    .and_then(|e| e.attr_local(&local_name!("name")))
                    .unwrap_or("");
                if !first_by_name.contains_key(name) {
                    first_by_name.insert(name.into(), cur);
                }
            }
            cur = self.following_in(cur, sr);
        }
        self.slot_state.root_caches.borrow_mut().insert(
            sr,
            ShadowSlotCache {
                sr_id,
                slots,
                first_by_name,
                assigned: FxHashMap::default(),
                assigned_ver: (0, 0),
                assigned_valid: false,
            },
        );
    }

    /// O(1) lookup of the first `<slot>` with `name` in shadow root `sr` (named assignment).
    #[inline]
    pub(crate) fn find_named_slot_cached(&self, sr: u32, name: &str) -> Option<u32> {
        self.ensure_root_slot_map(sr);
        let caches = self.slot_state.root_caches.borrow();
        caches.get(&sr).and_then(|c| c.first_by_name.get(name).copied())
    }

    /// Ensures `root_caches[sr].assigned` is populated for the current `(slot_version, manual_version)`
    /// in a single O(L) pass over the host's light children (or manual assignments).
    fn ensure_root_assigned(&self, sr: u32) {
        self.ensure_root_slot_map(sr);
        let ver = (self.slot_state.slot_version, self.slot_state.manual_version);
        {
            let caches = self.slot_state.root_caches.borrow();
            if caches.get(&sr).is_some_and(|c| c.assigned_valid && c.assigned_ver == ver) {
                return;
            }
        }
        let (host, manual) = match &self.n(sr).kind {
            NodeKind::Fragment(f) if f.shadow.is_some() => (f.host, f.flags & shadow_flags::MANUAL_SLOTS != 0),
            _ => return,
        };
        let mut caches = self.slot_state.root_caches.borrow_mut();
        let Some(cache) = caches.get_mut(&sr) else { return };
        cache.assigned.clear();
        if host != NIL {
            if manual {
                for &slot in &cache.slots {
                    if let Some(list) = self.slot_state.manual.get(&self.id_of(slot)) {
                        let nodes: Vec<u32> = list
                            .iter()
                            .filter_map(|&n| self.check(n).ok())
                            .filter(|&n| {
                                self.n(n).parent == host
                                    && matches!(self.n(n).kind, NodeKind::Element(_) | NodeKind::Text(_))
                            })
                            .collect();
                        if !nodes.is_empty() {
                            cache.assigned.insert(slot, nodes);
                        }
                    }
                }
            } else if !cache.first_by_name.is_empty() {
                for c in self.child_idx_iter(host) {
                    let slot_name = match &self.n(c).kind {
                        NodeKind::Text(_) => Some(""),
                        NodeKind::Element(ce) => Some(ce.attr_local(&local_name!("slot")).unwrap_or("")),
                        _ => None,
                    };
                    if let Some(sn) = slot_name {
                        if let Some(&slot) = cache.first_by_name.get(sn) {
                            cache.assigned.entry(slot).or_default().push(c);
                        }
                    }
                }
            }
        }
        cache.assigned_ver = ver;
        cache.assigned_valid = true;
    }

    /// O(1) cached check whether `slot` has at least one assigned slottable.
    #[inline]
    pub(crate) fn has_slot_assigned_cached(&self, sr: u32, slot: u32) -> bool {
        self.ensure_root_assigned(sr);
        let caches = self.slot_state.root_caches.borrow();
        caches
            .get(&sr)
            .and_then(|c| c.assigned.get(&slot))
            .is_some_and(|v| !v.is_empty())
    }

    /// O(1) cached assigned slottables of `slot` in shadow root `sr`.
    #[inline]
    pub(crate) fn slot_assigned_cached(&self, sr: u32, slot: u32) -> Vec<u32> {
        self.ensure_root_assigned(sr);
        let caches = self.slot_state.root_caches.borrow();
        caches
            .get(&sr)
            .and_then(|c| c.assigned.get(&slot))
            .cloned()
            .unwrap_or_default()
    }

    /// Recompute the assigned list, queuing slotchange only when it differs.
    fn check_slot(&mut self, slot: u32) -> bool {
        let now = self.slot_assigned(slot);
        self.apply_slot_assignment(slot, now)
    }

    #[inline]
    fn apply_slot_assignment(&mut self, slot: u32, now: Vec<u32>) -> bool {
        if now.is_empty() {
            if self.slot_state.assignments.remove(&slot).is_none() {
                return false;
            }
        } else {
            if self.slot_state.assignments.get(&slot) == Some(&now) {
                return false;
            }
            self.slot_state.assignments.insert(slot, now);
        }
        if !self.slot_state.signaled.contains(&slot) {
            self.slot_state.signaled.push(slot);
            self.touch_hook();
        }
        true
    }

    /// Checks every slot of the shadow tree rooted at `root` in a single O(S + L) pass.
    fn check_slots_in_root(&mut self, root: u32) -> bool {
        self.ensure_root_assigned(root);
        let (slots, assigned): (Vec<u32>, FxHashMap<u32, Vec<u32>>) = {
            let caches = self.slot_state.root_caches.borrow();
            match caches.get(&root) {
                Some(c) => (c.slots.clone(), c.assigned.clone()),
                None => return false,
            }
        };
        let mut changed = false;
        for slot in slots {
            let now = assigned.get(&slot).cloned().unwrap_or_default();
            changed |= self.apply_slot_assignment(slot, now);
        }
        changed
    }

    /// Fast path when light children `nodes` were inserted into or removed from shadow host `host`:
    /// for a named-assignment shadow root, only the slot(s) matching `nodes`'s `slot` names can change.
    fn check_host_light_change(&mut self, host: u32, sr: u32, nodes: &[u32]) {
        let is_manual = matches!(
            &self.n(sr).kind,
            NodeKind::Fragment(f) if f.shadow.is_some() && f.flags & shadow_flags::MANUAL_SLOTS != 0
        );
        if is_manual || nodes.len() > 4 {
            self.check_slots_in_root(sr);
            return;
        }
        // Single-node append at the end of `host`: O(1) update without scanning `host`'s children.
        if nodes.len() == 1 {
            let n = nodes[0];
            if self.n(n).parent == host && self.n(n).next == NIL {
                let slot_name = match &self.n(n).kind {
                    NodeKind::Text(_) => Some(""),
                    NodeKind::Element(ce) => Some(ce.attr_local(&local_name!("slot")).unwrap_or("")),
                    _ => None,
                };
                if let Some(sn) = slot_name {
                    if let Some(slot) = self.find_named_slot_cached(sr, sn) {
                        self.slot_state.assignments.entry(slot).or_default().push(n);
                        if !self.slot_state.signaled.contains(&slot) {
                            self.slot_state.signaled.push(slot);
                            self.touch_hook();
                        }
                    }
                }
                return;
            }
        }
        // Small insert-before or remove: only recompute the affected slot(s).
        let mut affected: [u32; 4] = [NIL; 4];
        let mut affected_len = 0usize;
        for &n in nodes {
            let slot_name = match &self.n(n).kind {
                NodeKind::Text(_) => Some(""),
                NodeKind::Element(ce) => Some(ce.attr_local(&local_name!("slot")).unwrap_or("")),
                _ => None,
            };
            if let Some(sn) = slot_name {
                if let Some(slot) = self.find_named_slot_cached(sr, sn) {
                    if !affected[..affected_len].contains(&slot) {
                        affected[affected_len] = slot;
                        affected_len += 1;
                    }
                }
            }
        }
        if affected_len == 0 {
            return;
        }
        self.ensure_root_assigned(sr);
        for &slot in &affected[..affected_len] {
            let now = {
                let caches = self.slot_state.root_caches.borrow();
                caches.get(&sr).and_then(|c| c.assigned.get(&slot)).cloned().unwrap_or_default()
            };
            self.apply_slot_assignment(slot, now);
        }
    }

    /// The shadow root `host` hosts (by name or manually assigning: a child of the host that
    /// comes or goes changes either's assignment).
    fn named_shadow_root(&self, host: u32) -> Option<u32> {
        let sr = self.n(host).element()?.shadow_root;
        if sr == NIL {
            return None;
        }
        match &self.n(sr).kind {
            NodeKind::Fragment(f) if f.shadow.is_some() => Some(sr),
            _ => None,
        }
    }

    /// `HTMLSlotElement.assign(...nodes)` (DOM "manually assigned nodes"): `slot` takes `nodes`
    /// (each once, in order) from the slots they were assigned to, its old nodes are unassigned,
    /// and the slots of the trees concerned are checked for `slotchange`.
    pub fn slot_assign(&mut self, slot: NodeId, nodes: &[NodeId]) -> DomResult<()> {
        let slot_idx = self.check(slot)?;
        let mut touched = vec![slot];
        let old_manual = self.slot_state.manual.remove(&slot).unwrap_or_default();
        let mut set: Vec<NodeId> = Vec::with_capacity(nodes.len());
        for &node in nodes {
            if set.contains(&node) {
                continue;
            }
            for (other, list) in self.slot_state.manual.iter_mut() {
                if list.contains(&node) {
                    list.retain(|n| *n != node);
                    touched.push(*other);
                }
            }
            set.push(node);
        }
        let manual_changed = old_manual != set;
        self.slot_state.manual.insert(slot, set);
        self.slot_state.manual.retain(|_, list| !list.is_empty());
        self.slot_state.manual_version = self.slot_state.manual_version.wrapping_add(1);
        // DOM "assign slottables for a tree" for the roots of the slots concerned.
        let mut roots: Vec<u32> = Vec::new();
        for id in touched {
            let Ok(i) = self.check(id) else { continue };
            if self.in_shadow_tree(i) {
                let root = self.root_idx(i);
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
        let mut changed = false;
        for root in roots {
            changed |= self.check_slots_in_root(root);
        }
        // When `slot.assign(...)` changes this slot's manually assigned node list (even if the
        // newly assigned nodes belong to a different host), signal `slotchange` on this slot.
        if manual_changed && self.in_shadow_tree(slot_idx) && !self.slot_state.signaled.contains(&slot_idx) {
            self.slot_state.signaled.push(slot_idx);
            self.touch_hook();
            changed = true;
        }
        if changed {
            // The flat tree changed without a light-tree mutation. Cached
            // layout and paint snapshots must pick up the new slot contents.
            self.bump();
        }
        Ok(())
    }

    /// Whether `node`'s subtree holds a slot element.
    fn subtree_has_slot(&self, node: u32) -> bool {
        if self.is_slot(node) {
            return true;
        }
        let mut cur = self.n(node).first_child;
        while cur != NIL {
            if self.is_slot(cur) {
                return true;
            }
            cur = self.following_in(cur, node);
        }
        false
    }

    /// The children of `parent` changed (`nodes` were inserted or removed,
    /// already linked or unlinked).
    pub(crate) fn slots_after_child_change(&mut self, parent: u32, nodes: &[u32]) {
        // Every step below concerns a shadow tree or a shadow host: none
        // without a shadow root.
        if parent == NIL || self.shadow_root_count() == 0 {
            return;
        }
        self.signal_fallback_change(parent);
        if let Some(sr) = self.named_shadow_root(parent) {
            self.slot_state.slot_version = self.slot_state.slot_version.wrapping_add(1);
            self.check_host_light_change(parent, sr, nodes);
        }
        if self.in_shadow_tree(parent) && nodes.iter().any(|&n| self.subtree_has_slot(n)) {
            self.slot_state.slot_version = self.slot_state.slot_version.wrapping_add(1);
            let root = self.root_idx(parent);
            self.slot_state.invalidate_root_slots(root);
            self.check_slots_in_root(root);
            // Removal assigns slottables in the former parent's tree first,
            // then in the removed subtree. Detached slots lose their list.
            for &n in nodes {
                if self.n(n).parent == NIL {
                    for slot in self.slots_in_subtree(n) {
                        self.check_slot(slot);
                    }
                }
            }
        }
    }

    /// DOM insert, remove and move: "if parent's root is a shadow root, and
    /// parent is a slot whose assigned nodes is the empty list, then run
    /// signal a slot change for parent" (its fallback content changed).
    fn signal_fallback_change(&mut self, parent: u32) {
        if self.is_slot(parent)
            && self.in_shadow_tree(parent)
            && !self.has_slot_assigned(parent)
            && !self.slot_state.signaled.contains(&parent)
        {
            self.slot_state.signaled.push(parent);
            self.touch_hook();
        }
    }

    /// The slots of `node`'s subtree, `node` included, in tree order.
    fn slots_in_subtree(&self, node: u32) -> Vec<u32> {
        let mut slots = Vec::new();
        if self.is_slot(node) {
            slots.push(node);
        }
        let mut cur = self.n(node).first_child;
        while cur != NIL {
            if self.is_slot(cur) {
                slots.push(cur);
            }
            cur = self.following_in(cur, node);
        }
        slots
    }

    /// DOM "move": `node` went from `old_parent` to `new_parent` (already
    /// linked there). Unlike a removal, a moved slot keeps the assignment it
    /// was last seen with, so one that loses or gains its assigned nodes by
    /// leaving or entering a shadow tree is signaled.
    pub(crate) fn slots_after_move(&mut self, old_parent: u32, new_parent: u32, node: u32) {
        self.slot_state.slot_version = self.slot_state.slot_version.wrapping_add(1);
        self.signal_fallback_change(old_parent);
        if let Some(sr) = self.named_shadow_root(old_parent) {
            self.check_slots_in_root(sr);
        }
        let moved_slots = self.slots_in_subtree(node);
        if !moved_slots.is_empty() && self.in_shadow_tree(old_parent) {
            let root = self.root_idx(old_parent);
            self.slot_state.invalidate_root_slots(root);
            self.check_slots_in_root(root);
        }
        if let Some(sr) = self.named_shadow_root(new_parent) {
            self.check_slots_in_root(sr);
        }
        self.signal_fallback_change(new_parent);
        if !moved_slots.is_empty() {
            if self.in_shadow_tree(new_parent) {
                let root = self.root_idx(new_parent);
                self.slot_state.invalidate_root_slots(root);
                self.check_slots_in_root(root);
            } else {
                for slot in moved_slots {
                    self.check_slot(slot);
                }
            }
        }
    }

    /// Attribute `local` of element `el` changed.
    pub(crate) fn slots_after_attr_change(&mut self, el: u32, local: &str) {
        match local {
            "slot" => {
                self.slot_state.slot_version = self.slot_state.slot_version.wrapping_add(1);
                let parent = self.n(el).parent;
                if parent != NIL {
                    if let Some(sr) = self.named_shadow_root(parent) {
                        self.check_slots_in_root(sr);
                    }
                }
            }
            "name" if self.is_slot(el) && self.in_shadow_tree(el) => {
                self.slot_state.slot_version = self.slot_state.slot_version.wrapping_add(1);
                let root = self.root_idx(el);
                self.slot_state.invalidate_root_slots(root);
                self.check_slots_in_root(root);
            }
            _ => {}
        }
    }

    pub fn has_signaled_slots(&self) -> bool {
        !self.slot_state.signaled.is_empty()
    }

    /// The slots to fire `slotchange` at, in order; cleared.
    pub fn take_signaled_slots(&mut self) -> Vec<NodeId> {
        let slots = std::mem::take(&mut self.slot_state.signaled);
        slots.into_iter().filter(|&s| self.n(s).is_element()).map(|s| self.id_of(s)).collect()
    }
}
