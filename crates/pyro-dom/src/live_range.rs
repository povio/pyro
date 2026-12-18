//! Live range boundary points (DOM §5.5). A `Dom` keeps a weak list of the
//! ranges over its nodes and adjusts them as the tree and character data
//! change. With no Range around, each mutation path pays a single
//! `Vec::is_empty` check; dead entries are swept by the next adjustment.

use std::cell::Cell;
use std::rc::{Rc, Weak};

use crate::dom::Dom;
use crate::error::DomResult;
use crate::node::{NodeId, NIL};

/// A boundary point: node and offset.
pub type Point = (NodeId, u32);

/// The two boundary points of one Range. Each holds an external reference on
/// its node; the owner releases the final two when it drops the range.
pub struct LiveRange {
    shadow_including: Cell<bool>,
    start: Cell<Point>,
    end: Cell<Point>,
}

impl LiveRange {
    /// Composed selection endpoints follow a removed shadow host to its
    /// former position. Ordinary DOM ranges stay within their own tree.
    pub fn track_shadow_host_removal(&self) {
        self.shadow_including.set(true);
    }

    pub fn start(&self) -> Point {
        self.start.get()
    }
    pub fn end(&self) -> Point {
        self.end.get()
    }
}

impl Dom {
    /// A new range collapsed at `(node, 0)`, tracked until its last `Rc` drops.
    pub fn new_live_range(&mut self, node: NodeId) -> DomResult<Rc<LiveRange>> {
        self.add_ref(node)?;
        self.add_ref(node)?;
        let range = Rc::new(LiveRange { shadow_including: Cell::new(false), start: Cell::new((node, 0)), end: Cell::new((node, 0)) });
        self.live_ranges.push(Rc::downgrade(&range));
        Ok(range)
    }

    /// Sets both boundary points of `range`.
    pub fn set_live_range(&mut self, range: &LiveRange, start: Point, end: Point) -> DomResult<()> {
        self.set_cell(&range.start, start)?;
        self.set_cell(&range.end, end)?;
        if self.selection_hint.as_ref().is_some_and(|w| std::ptr::eq(w.as_ptr(), range)) {
            self.selection_changed();
        }
        Ok(())
    }

    /// pyro: `range` is the document selection's live range (`None`: no selection). Whether
    /// anything it selects is relevant to the user changes what `content-visibility: auto`
    /// elements skip (CSS Contain 2 § 4.1), so the layout engine is told (`selection_nodes`).
    pub fn set_selection_hint(&mut self, range: Option<&Rc<LiveRange>>) {
        self.selection_hint = range.map(Rc::downgrade);
        self.selection_changed();
    }

    /// Journals a selection change for the layout engine when it asked (an element that follows
    /// the selection exists): its next sync takes the new selection. Nothing otherwise.
    fn selection_changed(&mut self) {
        if self.selection_tracked.get() {
            self.bump();
            self.note(crate::dom::Change::Pseudo);
        }
    }

    /// pyro: the layout engine tracks an element that follows the selection
    /// (`content-visibility: auto`): selection changes are journaled (`Dom::set_selection_hint`).
    pub fn set_selection_tracked(&self, on: bool) {
        self.selection_tracked.set(on);
    }

    /// pyro: replaces the synced `:target-current` / `:target-before` / `:target-after` states of
    /// `scroll-target-group: auto` links in `doc` from the layout engine, leaving other documents on
    /// this shared `Dom` untouched.
    pub fn set_scroll_target_states(&self, doc: NodeId, states: impl IntoIterator<Item = (NodeId, u8)>) {
        let mut map = self.scroll_target_states.borrow_mut();
        map.retain(|&id, _| self.node_document(id).ok().is_some_and(|d| d != doc));
        map.extend(states);
    }

    /// pyro: synced `:target-current` (bit 0), `:target-before` (bit 1), `:target-after` (bit 2)
    /// bitmask for `id`.
    pub fn scroll_target_state(&self, id: NodeId) -> u8 {
        self.scroll_target_states.borrow().get(&id).copied().unwrap_or(0)
    }

    /// pyro: the first and last node of the document selection, in tree order, for `content-
    /// visibility: auto` relevance: the nodes the range's boundary points name (an element's
    /// boundary is the child it is before, or after for the end). `None` for no selection, a
    /// collapsed one (nothing is selected) or one in nodes not connected.
    pub fn selection_nodes(&self) -> Option<(NodeId, NodeId)> {
        let range = self.selection_hint.as_ref()?.upgrade()?;
        let (start, end) = (range.start(), range.end());
        if start == end || !self.is_connected(start.0).unwrap_or(false) || !self.is_connected(end.0).unwrap_or(false) {
            return None;
        }
        let is_element = |node: NodeId| self.check(node).is_ok_and(|i| self.n(i).element().is_some());
        let first = if is_element(start.0) { self.child_at(start.0, start.1).ok().flatten().unwrap_or(start.0) } else { start.0 };
        let last = match end.1.checked_sub(1) {
            Some(before) if is_element(end.0) => self.child_at(end.0, before).ok().flatten().unwrap_or(end.0),
            _ => end.0,
        };
        Some((first, last))
    }

    fn set_cell(&mut self, cell: &Cell<Point>, to: Point) -> DomResult<()> {
        let from = cell.get();
        if from.0 != to.0 {
            self.add_ref(to.0)?;
            self.release(from.0);
        }
        cell.set(to);
        Ok(())
    }

    /// Runs `f` over every boundary point of every live range; a `Some` moves
    /// the point. Sweeps ranges that have been dropped.
    fn adjust_ranges(&mut self, mut f: impl FnMut(&Dom, Point, bool) -> Option<Point>) {
        let mut list: Vec<Weak<LiveRange>> = std::mem::take(&mut self.live_ranges);
        list.retain(|weak| {
            let Some(range) = weak.upgrade() else { return false };
            for cell in [&range.start, &range.end] {
                if let Some(to) = f(self, cell.get(), range.shadow_including.get()) {
                    // Both nodes are alive: one is referenced, the other in the tree.
                    let _ = self.set_cell(cell, to);
                }
            }
            true
        });
        // Nothing above can register a range, so the taken slot is still empty.
        self.live_ranges = list;
    }

    fn index_idx(&self, idx: u32) -> u32 {
        let mut k = 0;
        let mut c = self.n(idx).prev;
        while c != NIL {
            k += 1;
            c = self.n(c).prev;
        }
        k
    }

    /// Insert steps: `count` nodes are about to go into `parent` before `child`.
    #[cold]
    pub(crate) fn ranges_before_insert(&mut self, parent: u32, child: u32, count: u32) {
        let mut cached_index: Option<u32> = None;
        let parent = self.id_of(parent);
        self.adjust_ranges(|dom, (n, o), _| {
            if n != parent {
                return None;
            }
            let index = *cached_index.get_or_insert_with(|| dom.index_idx(child));
            (o > index).then_some((n, o + count))
        });
    }

    /// Remove steps: `node`, still linked, is about to leave its parent.
    #[cold]
    pub(crate) fn ranges_before_remove(&mut self, node: u32) {
        let mut cached_index: Option<u32> = None;
        let parent = self.id_of(self.n(node).parent);
        self.adjust_ranges(|dom, (n, o), shadow_including| {
            let removed = if shadow_including {
                dom.is_host_including_inclusive_ancestor(node, n.idx)
            } else {
                dom.is_inclusive_ancestor(node, n.idx)
            };
            if removed {
                let index = *cached_index.get_or_insert_with(|| dom.index_idx(node));
                return Some((parent, index));
            }
            if n != parent {
                return None;
            }
            let index = *cached_index.get_or_insert_with(|| dom.index_idx(node));
            (o > index).then(|| (n, o - 1))
        });
    }

    /// "Replace data" steps: `count` code units at `offset` became `added`.
    #[cold]
    pub(crate) fn ranges_after_replace_data(&mut self, node: u32, offset: u32, count: u32, added: u32) {
        let node = self.id_of(node);
        self.adjust_ranges(|_, (n, o), _| {
            if n != node || o <= offset {
                None
            } else if o <= offset + count {
                Some((n, offset))
            } else {
                Some((n, o + added - count))
            }
        });
    }

    /// `splitText` steps: `new`, already inserted after `node`, takes the data
    /// from `offset` on.
    #[cold]
    pub(crate) fn ranges_after_split(&mut self, node: u32, new: u32, offset: u32) {
        let parent = self.id_of(self.n(node).parent);
        let index = self.index_idx(node);
        let (node, new) = (self.id_of(node), self.id_of(new));
        self.adjust_ranges(|_, (n, o), _| {
            if n == node && o > offset {
                Some((new, o - offset))
            } else if n == parent && o == index + 1 {
                Some((n, o + 1))
            } else {
                None
            }
        });
    }

    /// `normalize` steps: the data of `sibling` now follows `base_len` code
    /// units of `base`, and `sibling` is about to be removed.
    #[cold]
    pub(crate) fn ranges_merge_text(&mut self, base: u32, sibling: u32, base_len: u32) {
        let parent = self.id_of(self.n(sibling).parent);
        let index = self.index_idx(sibling);
        let (base, sibling) = (self.id_of(base), self.id_of(sibling));
        self.adjust_ranges(|_, (n, o), _| {
            if n == sibling {
                Some((base, o + base_len))
            } else if n == parent && o == index {
                Some((base, base_len))
            } else {
                None
            }
        });
    }
}
