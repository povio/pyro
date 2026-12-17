//! Blink's `SelectorQuery` fast paths for the DOM's selector APIs. A selector
//! list made only of type, universal, id, class and attribute tests joined by
//! descendant and child combinators is compiled once, when its text is parsed,
//! into tests on what elements already store (name atoms, the parsed `id` and
//! `class` atoms). `matches`, `closest` and `querySelector(All)` run it with
//! one small context per call instead of the `selectors` machinery (a matching
//! context, selector caches and trait dispatch per element), and a query
//! whose selector names an id walks only the subtree that can match.

use std::cell::Cell;

use markup5ever::{local_name, ns, LocalName};
use selectors::attr::{AttrSelectorOperator, CaseSensitivity, ParsedCaseSensitivity};
use selectors::parser::{AnPlusB, Combinator, Component, NthType, RelativeSelectorMatchHint, SelectorImpl, SelectorList};

use crate::dom::Dom;
use crate::error::DomResult;
use crate::node::{Atom, DocumentKind, ElementData, Node, NodeId, NodeKind, QuirksMode, NIL};

// ============================================================================
// Euler-tour intervals `(enter, exit)` + 64-bit `subtree_mask` on `Walk`
// ============================================================================

/// 64-bit feature bits OR'd bottom-up into [`EulerEntry::subtree_mask`].
///
/// Any subtree whose `(entry.subtree_mask & required) == 0` is guaranteed to
/// contain zero nodes with those features and can be skipped in O(1) via
/// [`EulerWalk::skip_subtree`].
pub mod subtree_bits {
    /// Any element node.
    pub const HAS_ELEMENT: u64 = 1 << 0;
    /// A non-empty `Text` or `CData` node.
    pub const HAS_TEXT: u64 = 1 << 1;
    /// An element with an explicit `role` attribute.
    pub const HAS_ROLE_ATTR: u64 = 1 << 2;
    /// An element with a `data-testid` attribute.
    pub const HAS_TESTID: u64 = 1 << 3;
    /// An interactive element (`a`, `area`, `button`, `input`, `select`,
    /// `textarea`, `summary`, `details`, `option`, or `tabindex` / `contenteditable`).
    pub const HAS_INTERACTIVE: u64 = 1 << 4;
    /// A `<label>` element or an element with `aria-label` / `aria-labelledby`.
    pub const HAS_LABEL: u64 = 1 << 5;
    /// An element with `aria-hidden="true"`.
    pub const HAS_ARIA_HIDDEN: u64 = 1 << 6;
    /// An element hosting an attached shadow root.
    pub const HAS_SHADOW: u64 = 1 << 7;
    /// An element with a non-empty `id` attribute.
    pub const HAS_ID: u64 = 1 << 8;
    /// An element with an `href` attribute.
    pub const HAS_HREF: u64 = 1 << 9;
    /// An element with a `placeholder` attribute.
    pub const HAS_PLACEHOLDER: u64 = 1 << 10;
    /// An element with an `alt` attribute.
    pub const HAS_ALT: u64 = 1 << 11;
    /// An element with a `title` attribute.
    pub const HAS_TITLE: u64 = 1 << 12;
    /// A form-control element (`input`, `select`, `textarea`, `button`, `fieldset`, `output`, `meter`, `progress`).
    pub const HAS_FORM_CONTROL: u64 = 1 << 13;
    /// A heading element (`h1`..`h6`).
    pub const HAS_HEADING: u64 = 1 << 14;
    /// An image element (`img`, `svg`).
    pub const HAS_IMG: u64 = 1 << 15;
    /// A table structure element (`table`, `tr`, `td`, `th`, `thead`, `tbody`, `tfoot`, `caption`).
    pub const HAS_TABLE: u64 = 1 << 16;
    /// A list element (`ul`, `ol`, `menu`, `li`).
    pub const HAS_LIST: u64 = 1 << 17;
    /// Any element carrying an `aria-*` attribute.
    pub const HAS_ARIA_ATTR: u64 = 1 << 18;
    /// An HTML `<button>` element.
    pub const HAS_BUTTON: u64 = 1 << 19;
    /// An HTML `<input>` element.
    pub const HAS_INPUT: u64 = 1 << 20;
}

/// Flow control returned by [`Dom::walk_filtered`] visitors.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WalkControl {
    /// Continue into this node's children.
    Continue,
    /// Skip this node's entire subtree in O(1) and jump to its next sibling / ancestor's next sibling.
    SkipSubtree,
    /// Stop the traversal immediately.
    Stop,
}

/// Euler-tour interval and bottom-up feature summary for one DOM slot (16 bytes: 4 per cache line).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EulerEntry {
    /// DFS pre-order entry index within `EulerWalk::pre_order` (`u32::MAX` if absent).
    pub enter: u32,
    /// Exclusive DFS exit index: the node's entire subtree occupies `enter..exit` in `pre_order`.
    pub exit: u32,
    /// Bottom-up OR of [`subtree_bits`] across this node and all its descendants.
    pub subtree_mask: u64,
}

impl Default for EulerEntry {
    #[inline]
    fn default() -> Self {
        EulerEntry { enter: NIL, exit: 0, subtree_mask: 0 }
    }
}

impl EulerEntry {
    /// Whether this slot was visited in the rooted walk.
    #[inline(always)]
    pub fn is_present(self) -> bool {
        self.enter != NIL
    }

    /// O(1) strict ancestry test: `self` is a proper ancestor of `desc`.
    #[inline(always)]
    pub fn is_ancestor_of(self, desc: EulerEntry) -> bool {
        self.enter != NIL && desc.enter != NIL && self.enter < desc.enter && desc.exit <= self.exit
    }

    /// O(1) inclusive ancestry test: `self` is `desc` or an ancestor of `desc`.
    #[inline(always)]
    pub fn is_inclusive_ancestor_of(self, desc: EulerEntry) -> bool {
        self.enter != NIL && desc.enter != NIL && self.enter <= desc.enter && desc.exit <= self.exit
    }

    /// Number of nodes in this node's inclusive subtree (0 if absent).
    #[inline(always)]
    pub fn subtree_len(self) -> u32 {
        if self.enter != NIL {
            self.exit - self.enter
        } else {
            0
        }
    }
}

/// Lazily-built Euler-tour + `subtree_mask` index over a rooted DOM subtree.
///
/// Rebuilt automatically when `tree_version` changes or a different root is queried,
/// so pages that never call Euler-tour queries pay **zero** memory and **zero** mutation cost.
#[derive(Debug)]
pub struct EulerWalk {
    pub(crate) root: u32,
    pub(crate) topology_version: u64,
    entries: Vec<EulerEntry>,
    pre_order: Vec<u32>,
}

impl EulerWalk {
    /// Builds an `EulerWalk` rooted at `root` in a single iterative O(N) DFS pass.
    pub(crate) fn build(dom: &Dom, root: u32) -> EulerWalk {
        let slot_count = dom.slot_count() as usize;
        let mut entries = vec![EulerEntry::default(); slot_count];
        let mut pre_order = Vec::with_capacity(slot_count.min(256));
        let mut stack: Vec<(u32, u32)> = Vec::with_capacity(64);

        // Push root.
        let root_enter = 0u32;
        pre_order.push(root);
        entries[root as usize] = EulerEntry {
            enter: root_enter,
            exit: 0,
            subtree_mask: compute_node_mask(dom.n(root)),
        };
        stack.push((root, dom.w(root).first_child));

        while let Some((cur, next_child)) = stack.last_mut() {
            let child = *next_child;
            if child != NIL {
                // Advance parent's child cursor before descending.
                let w_child = dom.w(child);
                *next_child = w_child.next;

                let enter = pre_order.len() as u32;
                pre_order.push(child);
                entries[child as usize] = EulerEntry {
                    enter,
                    exit: 0,
                    subtree_mask: compute_node_mask(dom.n(child)),
                };
                if w_child.first_child != NIL {
                    stack.push((child, w_child.first_child));
                } else {
                    // Leaf fast path: finalize exit and propagate mask immediately without stack push/pop.
                    let exit = pre_order.len() as u32;
                    let mask = entries[child as usize].subtree_mask;
                    entries[child as usize].exit = exit;
                    entries[*cur as usize].subtree_mask |= mask;
                }
            } else {
                let done = *cur;
                stack.pop();
                entries[done as usize].exit = pre_order.len() as u32;
                let mask = entries[done as usize].subtree_mask;
                if let Some(&(parent, _)) = stack.last() {
                    entries[parent as usize].subtree_mask |= mask;
                }
            }
        }

        EulerWalk { root, topology_version: dom.topology_version(), entries, pre_order }
    }

    /// Number of nodes in the rooted walk.
    #[inline]
    pub fn len(&self) -> usize {
        self.pre_order.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pre_order.is_empty()
    }

    /// Raw slot indices in DFS pre-order.
    #[inline]
    pub fn pre_order_slots(&self) -> &[u32] {
        &self.pre_order
    }

    /// The [`EulerEntry`] for raw slot `idx`, if in bounds and present in this walk.
    #[inline(always)]
    pub fn entry_by_idx(&self, idx: u32) -> Option<EulerEntry> {
        let e = *self.entries.get(idx as usize)?;
        e.is_present().then_some(e)
    }

    /// The [`EulerEntry`] for `node`, if present in this walk.
    #[inline(always)]
    pub fn entry(&self, node: NodeId) -> Option<EulerEntry> {
        self.entry_by_idx(node.idx)
    }

    /// O(1) strict ancestry check: `anc` is a proper ancestor of `desc` in this walk.
    #[inline(always)]
    pub fn is_ancestor(&self, anc: NodeId, desc: NodeId) -> bool {
        match (self.entry_by_idx(anc.idx), self.entry_by_idx(desc.idx)) {
            (Some(a), Some(d)) => a.is_ancestor_of(d),
            _ => false,
        }
    }

    /// O(1) inclusive ancestry check: `anc` is `desc` or an ancestor of `desc` in this walk.
    #[inline(always)]
    pub fn is_inclusive_ancestor(&self, anc: NodeId, desc: NodeId) -> bool {
        match (self.entry_by_idx(anc.idx), self.entry_by_idx(desc.idx)) {
            (Some(a), Some(d)) => a.is_inclusive_ancestor_of(d),
            _ => false,
        }
    }

    /// O(1) DFS pre-order index (`enter`) of `node`, suitable for `O(k log k)` document-order sorting.
    #[inline(always)]
    pub fn walk_order(&self, node: NodeId) -> Option<u32> {
        self.entry_by_idx(node.idx).map(|e| e.enter)
    }

    /// O(1) DFS pre-order index of raw slot `idx`, or `u32::MAX` if absent.
    #[inline(always)]
    pub fn walk_order_idx(&self, idx: u32) -> u32 {
        self.entries.get(idx as usize).map_or(NIL, |e| e.enter)
    }

    /// O(1) 64-bit `subtree_mask` of `node` (0 if absent).
    #[inline(always)]
    pub fn subtree_mask(&self, node: NodeId) -> u64 {
        self.entry_by_idx(node.idx).map_or(0, |e| e.subtree_mask)
    }

    /// O(1) subtree-skipping jump: given position `pos` in `pre_order`, returns the
    /// index of the first node *after* `pre_order[pos]`'s entire subtree.
    #[inline(always)]
    pub fn skip_subtree(&self, pos: usize) -> usize {
        if let Some(&slot) = self.pre_order.get(pos) {
            self.entries[slot as usize].exit as usize
        } else {
            self.pre_order.len()
        }
    }

    /// O(1) subtree-skipping jump by raw slot index.
    #[inline(always)]
    pub fn skip_subtree_idx(&self, idx: u32) -> usize {
        self.entries.get(idx as usize).filter(|e| e.is_present()).map_or(self.pre_order.len(), |e| e.exit as usize)
    }
}

/// Computes the own-node `subtree_bits` mask for `node`.
#[inline]
pub(crate) fn compute_node_mask(node: &Node) -> u64 {
    match &node.kind {
        NodeKind::Text(s) | NodeKind::CData(s) => {
            if s.is_empty() { 0 } else { subtree_bits::HAS_TEXT }
        }
        NodeKind::Element(e) => {
            let mut m = subtree_bits::HAS_ELEMENT;
            if e.shadow_root != NIL {
                m |= subtree_bits::HAS_SHADOW;
            }
            if e.id_atom().is_some_and(|id| !id.is_empty()) {
                m |= subtree_bits::HAS_ID;
            }
            if e.is_html() {
                match e.name.local {
                    local_name!("a") | local_name!("area") | local_name!("summary") | local_name!("details") | local_name!("option") => {
                        m |= subtree_bits::HAS_INTERACTIVE;
                    }
                    local_name!("button") => {
                        m |= subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL | subtree_bits::HAS_BUTTON;
                    }
                    local_name!("input") => {
                        m |= subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL | subtree_bits::HAS_INPUT;
                    }
                    local_name!("select") | local_name!("textarea") => {
                        m |= subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL;
                    }
                    local_name!("fieldset") | local_name!("output") | local_name!("meter") | local_name!("progress") => {
                        m |= subtree_bits::HAS_FORM_CONTROL;
                    }
                    local_name!("label") => {
                        m |= subtree_bits::HAS_LABEL;
                    }
                    local_name!("h1") | local_name!("h2") | local_name!("h3") | local_name!("h4") | local_name!("h5") | local_name!("h6") => {
                        m |= subtree_bits::HAS_HEADING;
                    }
                    local_name!("img") => {
                        m |= subtree_bits::HAS_IMG;
                    }
                    local_name!("table")
                    | local_name!("tr")
                    | local_name!("td")
                    | local_name!("th")
                    | local_name!("thead")
                    | local_name!("tbody")
                    | local_name!("tfoot")
                    | local_name!("caption") => {
                        m |= subtree_bits::HAS_TABLE;
                    }
                    local_name!("ul") | local_name!("ol") | local_name!("menu") | local_name!("li") => {
                        m |= subtree_bits::HAS_LIST;
                    }
                    _ => {}
                }
            } else if e.name.ns == ns!(svg) && e.name.local == local_name!("svg") {
                m |= subtree_bits::HAS_IMG;
            }
            for a in &e.attrs {
                if a.name.ns != ns!() {
                    continue;
                }
                let local = &*a.name.local;
                match local {
                    "role" => m |= subtree_bits::HAS_ROLE_ATTR,
                    "data-testid" => m |= subtree_bits::HAS_TESTID,
                    "href" => m |= subtree_bits::HAS_HREF,
                    "placeholder" => m |= subtree_bits::HAS_PLACEHOLDER,
                    "alt" => m |= subtree_bits::HAS_ALT,
                    "title" => m |= subtree_bits::HAS_TITLE,
                    "tabindex" | "contenteditable" => m |= subtree_bits::HAS_INTERACTIVE,
                    "aria-label" | "aria-labelledby" => m |= subtree_bits::HAS_LABEL | subtree_bits::HAS_ARIA_ATTR,
                    "aria-hidden" => {
                        m |= subtree_bits::HAS_ARIA_ATTR;
                        if a.value.eq_ignore_ascii_case("true") {
                            m |= subtree_bits::HAS_ARIA_HIDDEN;
                        }
                    }
                    _ if local.starts_with("aria-") => m |= subtree_bits::HAS_ARIA_ATTR,
                    _ => {}
                }
            }
            m
        }
        _ => 0,
    }
}

impl Dom {
    /// Incrementally updates cached `EulerWalk::subtree_mask` after an attribute edit on `i`.
    /// Zero cost when no `EulerWalk` is cached.
    #[inline]
    pub(crate) fn euler_after_attr(&mut self, i: u32) {
        let Some(mut euler) = self.euler_cache.get_mut().take() else {
            return;
        };
        if euler.topology_version != self.topology_version() {
            // Stale walk from an earlier tree structure: drop it instead of
            // walking live parent pointers against an outdated entries table.
            self.has_euler_cache.set(false);
            return;
        }
        if euler.entries.get(i as usize).is_some_and(|e| e.is_present()) {
            let own = compute_node_mask(self.n(i));
            let root = euler.root;
            let mut cur = i;
            while cur != NIL {
                let Some(entry) = euler.entries.get_mut(cur as usize) else {
                    break;
                };
                if (entry.subtree_mask & own) == own {
                    break;
                }
                entry.subtree_mask |= own;
                if cur == root {
                    break;
                }
                cur = self.w(cur).parent;
            }
        }
        *self.euler_cache.get_mut() = Some(euler);
    }

    /// Incrementally updates cached `EulerWalk::subtree_mask` after a character-data edit on `i`.
    #[inline]
    pub(crate) fn euler_after_text(&mut self, i: u32, non_empty: bool) {
        if !non_empty {
            return;
        }
        let Some(mut euler) = self.euler_cache.get_mut().take() else {
            return;
        };
        if euler.topology_version != self.topology_version() {
            return;
        }
        if euler.entries.get(i as usize).is_some_and(|e| e.is_present()) {
            let root = euler.root;
            let mut cur = i;
            while cur != NIL {
                let Some(entry) = euler.entries.get_mut(cur as usize) else {
                    break;
                };
                if (entry.subtree_mask & subtree_bits::HAS_TEXT) != 0 {
                    break;
                }
                entry.subtree_mask |= subtree_bits::HAS_TEXT;
                if cur == root {
                    break;
                }
                cur = self.w(cur).parent;
            }
        }
        *self.euler_cache.get_mut() = Some(euler);
    }

    /// Returns a borrowed reference to the cached [`EulerWalk`] rooted at `root`,
    /// building it lazily in O(N) if absent or stale (`topology_version` changed).
    pub fn euler_walk(&self, root: NodeId) -> DomResult<std::cell::Ref<'_, EulerWalk>> {
        let r = self.check(root)?;
        let tv = self.topology_version();
        let needs_build = {
            let guard = self.euler_cache.borrow();
            !matches!(&*guard, Some(w) if w.root == r && w.topology_version == tv)
        };
        if needs_build {
            let built = EulerWalk::build(self, r);
            *self.euler_cache.borrow_mut() = Some(built);
            self.has_euler_cache.set(true);
        }
        Ok(std::cell::Ref::map(self.euler_cache.borrow(), |opt| opt.as_ref().unwrap()))
    }

    /// O(1) strict ancestry check within `root`'s Euler-tour walk:
    /// `anc.enter < desc.enter && desc.exit <= anc.exit`.
    pub fn is_ancestor_in_walk(&self, root: NodeId, anc: NodeId, desc: NodeId) -> DomResult<bool> {
        let _ = self.check(anc)?;
        let _ = self.check(desc)?;
        let walk = self.euler_walk(root)?;
        Ok(walk.is_ancestor(anc, desc))
    }

    /// O(1) inclusive ancestry check within `root`'s Euler-tour walk:
    /// `anc.enter <= desc.enter && desc.exit <= anc.exit`.
    pub fn is_inclusive_ancestor_in_walk(&self, root: NodeId, anc: NodeId, desc: NodeId) -> DomResult<bool> {
        let _ = self.check(anc)?;
        let _ = self.check(desc)?;
        let walk = self.euler_walk(root)?;
        Ok(walk.is_inclusive_ancestor(anc, desc))
    }

    /// O(1) DFS pre-order index (`enter`) of `node` within `root` (for `O(k log k)` document-order sorting).
    pub fn walk_order(&self, root: NodeId, node: NodeId) -> DomResult<Option<u32>> {
        let _ = self.check(node)?;
        let walk = self.euler_walk(root)?;
        Ok(walk.walk_order(node))
    }

    /// O(1) 64-bit `subtree_mask` of `node` within `root`.
    pub fn subtree_mask(&self, root: NodeId, node: NodeId) -> DomResult<u64> {
        let _ = self.check(node)?;
        let walk = self.euler_walk(root)?;
        Ok(walk.subtree_mask(node))
    }

    /// Sorts `nodes` into DFS document order within `root` in `O(k log k)` using Euler-tour `enter` ranks.
    pub fn sort_in_walk_order(&self, root: NodeId, nodes: &mut [NodeId]) -> DomResult<()> {
        if nodes.len() <= 1 {
            return Ok(());
        }
        let walk = self.euler_walk(root)?;
        nodes.sort_unstable_by_key(|&n| walk.walk_order_idx(n.idx));
        Ok(())
    }

    /// Subtree-skipping DFS traversal over `root`'s descendants (excluding `root` itself).
    ///
    /// Any subtree whose `(subtree_mask & required_mask) == 0` is skipped in O(1) without
    /// visiting its children or calling `visit`. Returning [`WalkControl::SkipSubtree`]
    /// from `visit` also jumps over the current node's subtree in O(1).
    pub fn walk_filtered(
        &self,
        root: NodeId,
        required_mask: u64,
        mut visit: impl FnMut(NodeId, u64) -> WalkControl,
    ) -> DomResult<()> {
        let walk = self.euler_walk(root)?;
        let pre = walk.pre_order_slots();
        let len = pre.len();
        if len <= 1 {
            return Ok(());
        }
        // Check root's own subtree_mask first: if nothing below matches, bail in O(1).
        if required_mask != 0 && (walk.entries[pre[0] as usize].subtree_mask & required_mask) == 0 {
            return Ok(());
        }
        let mut pos = 1usize;
        while pos < len {
            let slot = pre[pos];
            let entry = walk.entries[slot as usize];
            if required_mask != 0 && (entry.subtree_mask & required_mask) == 0 {
                pos = entry.exit as usize;
                continue;
            }
            match visit(self.id_of(slot), entry.subtree_mask) {
                WalkControl::Continue => pos += 1,
                WalkControl::SkipSubtree => pos = entry.exit as usize,
                WalkControl::Stop => break,
            }
        }
        Ok(())
    }
}

/// A selector implementation whose parsed selectors this module compiles:
/// pyro-dom's and Stylo's, which store the same atoms.
pub(crate) trait Source: SelectorImpl {
    fn ident(i: &Self::Identifier) -> &Atom;
    fn local(n: &Self::LocalName) -> &LocalName;
    fn value(v: &Self::AttrValue) -> &str;
    fn fast_pseudo(pc: &Self::NonTSPseudoClass) -> Option<crate::select::PseudoClass>;
}

impl Source for crate::select::Impl {
    fn ident(i: &Self::Identifier) -> &Atom {
        &i.0
    }
    fn local(n: &Self::LocalName) -> &LocalName {
        &n.0
    }
    fn value(v: &Self::AttrValue) -> &str {
        &v.0
    }
    fn fast_pseudo(pc: &Self::NonTSPseudoClass) -> Option<crate::select::PseudoClass> {
        use crate::select::PseudoClass as P;
        match pc {
            P::Checked | P::Disabled | P::Enabled | P::Required | P::Focus => Some(pc.clone()),
            _ => None,
        }
    }
}

impl Source for style::selector_parser::SelectorImpl {
    fn ident(i: &Self::Identifier) -> &Atom {
        &i.0
    }
    fn local(n: &Self::LocalName) -> &LocalName {
        &n.0
    }
    fn value(v: &Self::AttrValue) -> &str {
        v.as_ref()
    }
    fn fast_pseudo(pc: &Self::NonTSPseudoClass) -> Option<crate::select::PseudoClass> {
        use crate::select::PseudoClass as P;
        use style::selector_parser::NonTSPseudoClass as N;
        match pc {
            N::Checked => Some(P::Checked),
            N::Disabled => Some(P::Disabled),
            N::Enabled => Some(P::Enabled),
            N::Required => Some(P::Required),
            N::Focus => Some(P::Focus),
            _ => None,
        }
    }
}

/// A type selector's or attribute selector's name: as written and in ASCII
/// lowercase (what HTML elements in HTML documents are compared with).
struct Name {
    name: LocalName,
    lower: LocalName,
    mixed_case: bool,
}

impl Name {
    fn new(name: &LocalName, lower: &LocalName) -> Name {
        Name { name: name.clone(), lower: lower.clone(), mixed_case: name != lower }
    }
    /// The name an element is compared with (`selectors::matching::select_name`);
    /// `html`: it is an HTML element in an HTML document.
    #[inline]
    fn pick(&self, html: impl FnOnce() -> bool) -> &LocalName {
        if !self.mixed_case || html() {
            &self.lower
        } else {
            &self.name
        }
    }
}

enum AttrTest {
    /// `[name]`.
    Exists(Name),
    /// `[name op value]`; `name` is lowercase (the only form `selectors`
    /// parses as `AttributeInNoNamespace`).
    Value { name: LocalName, op: AttrSelectorOperator, value: Box<str>, case: ParsedCaseSensitivity },
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum FastComb {
    #[default]
    Descendant,
    Child,
    NextSibling,
    LaterSibling,
}

enum FastPseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    NthChild(AnPlusB),
    NthLastChild(AnPlusB),
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthOfType(AnPlusB),
    NthLastOfType(AnPlusB),
    NthChildOf(AnPlusB, Box<[Complex]>),
    NthLastChildOf(AnPlusB, Box<[Complex]>),
    Empty,
    Root,
    Scope,
    State(crate::select::PseudoClass),
    Not(Box<[Compound]>),
    NotComplex(Box<[Complex]>),
    Is(Box<[Compound]>),
    IsComplex(Box<[Complex]>),
    HasDescendant(Box<[Compound]>, u64),
    HasChild(Box<[Compound]>, u64),
}

/// The simple selectors of one compound selector, all of which must hold.
#[derive(Default)]
struct Compound {
    local: Option<Name>,
    id: Option<Atom>,
    classes: Box<[Atom]>,
    attrs: Box<[AttrTest]>,
    pseudos: Box<[FastPseudo]>,
    /// The combinator to the compound on the left.
    comb: FastComb,
    /// What the type, class and attribute tests need of an element's summary
    /// (`crate::dom::summary`): the name's hash (a name compared as written
    /// in some elements and lowercased in others has none), the bits of
    /// its classes, and the bits of its plain attribute names.
    sum_name: Option<u32>,
    sum_classes: u32,
    sum_attrs: u32,
}

impl Compound {
    fn seal(&mut self) {
        self.sum_name = self.local.as_ref().filter(|n| !n.mixed_case).map(|n| crate::dom::name_hash(&n.lower));
        self.sum_classes = self.classes.iter().fold(0, |m, c| m | crate::dom::class_bit(c));
        self.sum_attrs = self.attrs.iter().fold(0, |m, a| match a {
            AttrTest::Exists(n) => m | crate::dom::attr_bit(&n.lower),
            AttrTest::Value { name, .. } => m | crate::dom::attr_bit(name),
        });
    }
}

/// One complex selector: its compounds from the subject leftwards.
struct Complex {
    compounds: Box<[Compound]>,
}

/// Computes fused `(mask, expected)` for a single `(w.sum & mask) == expected` check
/// that simultaneously tests `w.sum != 0` (element), optional `sum_name`, and Bloom bits.
#[inline(always)]
pub(crate) const fn sum_mask_expected(sum_name: u32, sum_bits: u32) -> (u32, u32) {
    if sum_name != 0 {
        (crate::dom::SUM_NAME | sum_bits, sum_name | sum_bits)
    } else {
        (crate::dom::SUM_ELEMENT | sum_bits, crate::dom::SUM_ELEMENT | sum_bits)
    }
}

/// Returns true if a subtree with `mask` is guaranteed to contain zero matching elements.
#[inline(always)]
pub(crate) const fn subtree_pruned(mask: u64, req_all: u64, req_any: u64) -> bool {
    (mask & req_all) != req_all || (req_any != 0 && (mask & req_any) == 0)
}

/// Cheap pseudo-class check that can reject candidates in `SingleGeneral` before
/// touching `ElementData` (and for `Empty`/`LastChild`, before even touching `Node`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuickPseudo {
    None,
    Empty,
    LastChild,
    FirstChild,
}

/// Specialized fast dispatch for single-selector `FastList`s (the 99% `querySelectorAll` case),
/// avoiding slice loops, `Option` checks, and `quirks` branches inside the per-node walk loop.
enum SingleFast {
    None,
    /// Single selector, single compound, pure non-mixed-case tag (e.g. `div`, `li`).
    TagOnly { sum_name: u32, local: LocalName },
    /// Single selector, single compound, pure single class (e.g. `.item`).
    ClassOnly { mask: u32, class: Atom },
    /// Single selector, single compound, non-mixed-case tag + single class (e.g. `div.item`).
    TagAndClass { mask: u32, expected: u32, local: LocalName, class: Atom },
    /// Single selector, single compound, optional non-mixed-case tag + single case-sensitive `[attr="val"]`.
    TagAndAttrEq {
        mask: u32,
        expected: u32,
        local: Option<LocalName>,
        attr_name: LocalName,
        attr_val: Box<str>,
    },
    /// Single selector, two compounds joined by a child combinator (`A > B`).
    ChildTwo {
        subj_mask: u32,
        subj_exp: u32,
        parent_mask: u32,
        parent_exp: u32,
    },
    /// Single selector, two compounds joined by a descendant combinator (`A B`),
    /// e.g. `.item[data-k="3"] span`: matched top-down without per-subject ancestor walks.
    DescendantTwo {
        subj_mask: u32,
        subj_exp: u32,
        anc_mask: u32,
        anc_exp: u32,
    },
    /// Any other single selector: subject summary hoisted into registers.
    SingleGeneral { mask: u32, expected: u32, quick: QuickPseudo },
    /// Subject matches one of up to 4 non-mixed-case tag hashes (e.g. `:is(button, a)` or `button, a`).
    MultiName { names: [u32; 4], len: u8 },
    /// 2..=4 selectors where each has a fused `(mask, expected)` filter
    /// (e.g. `button, a[href], [role="button"]`), tested in flat registers without
    /// touching `Compound` or `ElementData` on non-matching elements.
    MultiFilter { filters: [(u32, u32); 4], len: u8 },
}

/// Subject pre-filter for selectors that fall back to Stylo (`:has()`, etc.).
#[derive(Clone, Copy)]
pub(crate) struct FallbackFilter {
    pub(crate) sum_name: u32,
    pub(crate) sum_classes: u32,
    pub(crate) sum_attrs: u32,
    pub(crate) required_all: u64,
    pub(crate) required_any: u64,
}

/// A compiled selector list (see the module documentation).
pub struct FastList {
    selectors: Box<[Complex]>,
    /// Some test depends on the document: an id or class (case-insensitive
    /// in quirks mode), a mixed-case name or a value compared as HTML says.
    needs_doc: bool,
    /// One selector with an id: the subtree a query walks follows from the
    /// element with it (`subject`: the subject compound has it).
    anchor: Option<(Atom, bool)>,
    /// Single selector with an exact `[data-testid="..."]` on the subject:
    /// uses `SemanticIndex` in O(1) when already warm.
    testid_anchor: Option<(Box<str>, bool)>,
    /// Specialized fast path for single-selector lists in non-quirks mode.
    single_fast: SingleFast,
    /// Conjunctive `subtree_bits::*`: EVERY bit set here must be present in `subtree_mask`.
    required_all: u64,
    /// Disjunctive `subtree_bits::*` (when non-zero): AT LEAST ONE bit must be present.
    required_any: u64,
}

/// Picks the single most selective `subtree_bits::*` bit set in `mask`.
fn rarest_subtree_bit(mask: u64) -> u64 {
    const PRIORITY: [u64; 17] = [
        subtree_bits::HAS_TESTID,
        subtree_bits::HAS_PLACEHOLDER,
        subtree_bits::HAS_ALT,
        subtree_bits::HAS_TITLE,
        subtree_bits::HAS_ROLE_ATTR,
        subtree_bits::HAS_BUTTON,
        subtree_bits::HAS_INPUT,
        subtree_bits::HAS_HREF,
        subtree_bits::HAS_FORM_CONTROL,
        subtree_bits::HAS_HEADING,
        subtree_bits::HAS_IMG,
        subtree_bits::HAS_LABEL,
        subtree_bits::HAS_ARIA_ATTR,
        subtree_bits::HAS_ID,
        subtree_bits::HAS_INTERACTIVE,
        subtree_bits::HAS_TABLE,
        subtree_bits::HAS_LIST,
    ];
    for bit in PRIORITY {
        if (mask & bit) != 0 {
            return bit;
        }
    }
    0
}

fn compound_required_mask(c: &Compound) -> u64 {
    let mut m = subtree_bits::HAS_ELEMENT;
    if c.id.is_some() {
        m |= subtree_bits::HAS_ID;
    }
    if let Some(local) = &c.local {
        if !local.mixed_case {
            match &*local.lower {
                "a" | "area" | "summary" | "details" | "option" => m |= subtree_bits::HAS_INTERACTIVE,
                "button" => {
                    m |= subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL | subtree_bits::HAS_BUTTON;
                }
                "input" => {
                    m |= subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL | subtree_bits::HAS_INPUT;
                }
                "select" | "textarea" => {
                    m |= subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL;
                }
                "fieldset" | "output" | "meter" | "progress" => m |= subtree_bits::HAS_FORM_CONTROL,
                "label" => m |= subtree_bits::HAS_LABEL,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => m |= subtree_bits::HAS_HEADING,
                "img" | "svg" => m |= subtree_bits::HAS_IMG,
                "table" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "caption" => {
                    m |= subtree_bits::HAS_TABLE;
                }
                "ul" | "ol" | "menu" | "li" => m |= subtree_bits::HAS_LIST,
                _ => {}
            }
        }
    }
    for a in &*c.attrs {
        let local = match a {
            AttrTest::Exists(n) if !n.mixed_case => &*n.lower,
            AttrTest::Value { name, .. } => &**name,
            _ => continue,
        };
        match local {
            "role" => m |= subtree_bits::HAS_ROLE_ATTR,
            "data-testid" => m |= subtree_bits::HAS_TESTID,
            "href" => m |= subtree_bits::HAS_HREF,
            "placeholder" => m |= subtree_bits::HAS_PLACEHOLDER,
            "alt" => m |= subtree_bits::HAS_ALT,
            "title" => m |= subtree_bits::HAS_TITLE,
            "tabindex" | "contenteditable" => m |= subtree_bits::HAS_INTERACTIVE,
            "aria-label" | "aria-labelledby" => m |= subtree_bits::HAS_LABEL | subtree_bits::HAS_ARIA_ATTR,
            _ if local.starts_with("aria-") => m |= subtree_bits::HAS_ARIA_ATTR,
            _ => {}
        }
    }
    for p in &*c.pseudos {
        match p {
            FastPseudo::HasDescendant(_, has_req) | FastPseudo::HasChild(_, has_req) => {
                m |= *has_req;
            }
            FastPseudo::Is(list) if !list.is_empty() => {
                let mut inter = u64::MAX;
                for b in list {
                    inter &= compound_required_mask(b);
                }
                m |= inter;
            }
            _ => {}
        }
    }
    m
}

fn compile_component<I: Source>(
    c: &Component<I>,
    cur: &mut Compound,
    classes: &mut Vec<Atom>,
    attrs: &mut Vec<AttrTest>,
    pseudos: &mut Vec<FastPseudo>,
    needs_doc: &mut bool,
) -> bool {
    match c {
        Component::LocalName(n) => {
            let name = Name::new(I::local(&n.name), I::local(&n.lower_name));
            *needs_doc |= name.mixed_case;
            if cur.local.replace(name).is_some() {
                return false;
            }
        }
        Component::ExplicitUniversalType => {}
        Component::ID(id) => {
            *needs_doc = true;
            if cur.id.replace(I::ident(id).clone()).is_some() {
                return false;
            }
        }
        Component::Class(class) => {
            *needs_doc = true;
            classes.push(I::ident(class).clone());
        }
        Component::AttributeInNoNamespaceExists { local_name, local_name_lower } => {
            let name = Name::new(I::local(local_name), I::local(local_name_lower));
            *needs_doc |= name.mixed_case;
            attrs.push(AttrTest::Exists(name));
        }
        Component::AttributeInNoNamespace { local_name, operator, value, case_sensitivity } => {
            *needs_doc |=
                *case_sensitivity == ParsedCaseSensitivity::AsciiCaseInsensitiveIfInHtmlElementInHtmlDocument;
            attrs.push(AttrTest::Value {
                name: I::local(local_name).clone(),
                op: *operator,
                value: I::value(value).into(),
                case: *case_sensitivity,
            });
        }
        Component::Nth(d) => match d.ty {
            NthType::Child => {
                if !d.is_function {
                    pseudos.push(FastPseudo::FirstChild);
                } else {
                    pseudos.push(FastPseudo::NthChild(d.an_plus_b));
                }
            }
            NthType::LastChild => {
                if !d.is_function {
                    pseudos.push(FastPseudo::LastChild);
                } else {
                    pseudos.push(FastPseudo::NthLastChild(d.an_plus_b));
                }
            }
            NthType::OnlyChild => pseudos.push(FastPseudo::OnlyChild),
            NthType::OfType => {
                if !d.is_function {
                    pseudos.push(FastPseudo::FirstOfType);
                } else {
                    pseudos.push(FastPseudo::NthOfType(d.an_plus_b));
                }
            }
            NthType::LastOfType => {
                if !d.is_function {
                    pseudos.push(FastPseudo::LastOfType);
                } else {
                    pseudos.push(FastPseudo::NthLastOfType(d.an_plus_b));
                }
            }
            NthType::OnlyOfType => pseudos.push(FastPseudo::OnlyOfType),
        },
        Component::Empty => pseudos.push(FastPseudo::Empty),
        Component::Root => pseudos.push(FastPseudo::Root),
        Component::Scope => pseudos.push(FastPseudo::Scope),
        Component::NthOf(d) => {
            let Some(compiled) = compile_complex_slice(d.selectors(), needs_doc) else {
                return false;
            };
            match d.nth_data().ty {
                NthType::Child => pseudos.push(FastPseudo::NthChildOf(d.nth_data().an_plus_b, compiled)),
                NthType::LastChild => pseudos.push(FastPseudo::NthLastChildOf(d.nth_data().an_plus_b, compiled)),
                _ => return false,
            }
        }
        Component::NonTSPseudoClass(pc) => {
            let Some(fp) = I::fast_pseudo(pc) else {
                return false;
            };
            *needs_doc = true;
            pseudos.push(FastPseudo::State(fp));
        }
        Component::Negation(list) => {
            if let Some(compiled) = compile_compound_list(list, needs_doc) {
                pseudos.push(FastPseudo::Not(compiled));
            } else if let Some(compiled) = compile_complex_slice(list.slice(), needs_doc) {
                pseudos.push(FastPseudo::NotComplex(compiled));
            } else {
                return false;
            }
        }
        Component::Is(list) | Component::Where(list) => {
            if let Some(compiled) = compile_compound_list(list, needs_doc) {
                pseudos.push(FastPseudo::Is(compiled));
            } else if let Some(compiled) = compile_complex_slice(list.slice(), needs_doc) {
                pseudos.push(FastPseudo::IsComplex(compiled));
            } else {
                return false;
            }
        }
        Component::Has(rel_list) => {
            let mut is_child: Option<bool> = None;
            let mut out = Vec::with_capacity(rel_list.len());
            for rel in rel_list.iter() {
                let want_child = match rel.match_hint {
                    RelativeSelectorMatchHint::InSubtree => false,
                    RelativeSelectorMatchHint::InChild => true,
                    _ => return false,
                };
                if is_child.is_some_and(|prev| prev != want_child) {
                    return false;
                }
                is_child = Some(want_child);
                let mut cur = Compound::default();
                let (mut classes, mut attrs, mut inner_pseudos) = (Vec::new(), Vec::new(), Vec::new());
                let mut iter = rel.selector.iter_raw_match_order();
                let mut saw_anchor = false;
                while let Some(part) = iter.next() {
                    match part {
                        Component::Combinator(comb) => {
                            let ok_comb = (!want_child && *comb == Combinator::Descendant)
                                || (want_child && *comb == Combinator::Child);
                            if !ok_comb {
                                return false;
                            }
                            if matches!(iter.next(), Some(Component::RelativeSelectorAnchor)) && iter.next().is_none() {
                                saw_anchor = true;
                                break;
                            }
                            return false;
                        }
                        _ => {
                            if !compile_component(
                                part,
                                &mut cur,
                                &mut classes,
                                &mut attrs,
                                &mut inner_pseudos,
                                needs_doc,
                            ) {
                                return false;
                            }
                        }
                    }
                }
                if !saw_anchor {
                    return false;
                }
                cur.classes = classes.into();
                cur.attrs = attrs.into();
                cur.pseudos = inner_pseudos.into();
                cur.seal();
                out.push(cur);
            }
            if out.is_empty() {
                return false;
            }
            let mut req_mask = u64::MAX;
            for c in &out {
                req_mask &= compound_required_mask(c);
            }
            req_mask &= !subtree_bits::HAS_ELEMENT;
            if is_child == Some(true) {
                pseudos.push(FastPseudo::HasChild(out.into(), req_mask));
            } else {
                pseudos.push(FastPseudo::HasDescendant(out.into(), req_mask));
            }
        }
        _ => return false,
    }
    true
}

fn compile_compound_list<I: Source>(list: &SelectorList<I>, needs_doc: &mut bool) -> Option<Box<[Compound]>> {
    let mut out = Vec::with_capacity(list.len());
    for sel in list.slice() {
        let mut cur = Compound::default();
        let (mut classes, mut attrs, mut pseudos) = (Vec::new(), Vec::new(), Vec::new());
        for c in sel.iter_raw_match_order() {
            if matches!(c, Component::Combinator(_)) {
                return None;
            }
            if !compile_component(c, &mut cur, &mut classes, &mut attrs, &mut pseudos, needs_doc) {
                return None;
            }
        }
        cur.classes = classes.into();
        cur.attrs = attrs.into();
        cur.pseudos = pseudos.into();
        cur.seal();
        out.push(cur);
    }
    Some(out.into())
}

fn compile_complex_slice<I: Source>(
    slice: &[selectors::parser::Selector<I>],
    needs_doc: &mut bool,
) -> Option<Box<[Complex]>> {
    let mut out = Vec::with_capacity(slice.len());
    for sel in slice {
        let mut compounds = Vec::new();
        let mut cur = Compound::default();
        let (mut classes, mut attrs, mut pseudos) = (Vec::new(), Vec::new(), Vec::new());
        for c in sel.iter_raw_match_order() {
            match c {
                Component::Combinator(comb) => {
                    cur.comb = match comb {
                        Combinator::Descendant => FastComb::Descendant,
                        Combinator::Child => FastComb::Child,
                        Combinator::NextSibling => FastComb::NextSibling,
                        Combinator::LaterSibling => FastComb::LaterSibling,
                        _ => return None,
                    };
                    cur.classes = std::mem::take(&mut classes).into();
                    cur.attrs = std::mem::take(&mut attrs).into();
                    cur.pseudos = std::mem::take(&mut pseudos).into();
                    cur.seal();
                    compounds.push(std::mem::take(&mut cur));
                }
                _ => {
                    if !compile_component(c, &mut cur, &mut classes, &mut attrs, &mut pseudos, needs_doc) {
                        return None;
                    }
                }
            }
        }
        cur.classes = classes.into();
        cur.attrs = attrs.into();
        cur.pseudos = pseudos.into();
        cur.seal();
        compounds.push(cur);
        out.push(Complex { compounds: compounds.into() });
    }
    Some(out.into())
}

/// Computes a subject pre-filter for selectors that fall back to Stylo.
pub(crate) fn fallback_filter<I: Source>(list: &SelectorList<I>) -> Option<FallbackFilter> {
    let slice = list.slice();
    if slice.is_empty() {
        return None;
    }
    let mut common_name: Option<u32> = None;
    let mut first_name = true;
    let mut common_classes = u32::MAX;
    let mut common_attrs = u32::MAX;
    let mut common_mask = u64::MAX;

    for sel in slice {
        let mut cur = Compound::default();
        let (mut classes, mut attrs) = (Vec::new(), Vec::new());
        for c in sel.iter_raw_match_order() {
            match c {
                Component::Combinator(_) => break,
                Component::LocalName(n) => {
                    let name = Name::new(I::local(&n.name), I::local(&n.lower_name));
                    let _ = cur.local.replace(name);
                }
                Component::ID(id) => {
                    let _ = cur.id.replace(I::ident(id).clone());
                }
                Component::Class(class) => {
                    classes.push(I::ident(class).clone());
                }
                Component::AttributeInNoNamespaceExists { local_name, local_name_lower } => {
                    attrs.push(AttrTest::Exists(Name::new(I::local(local_name), I::local(local_name_lower))));
                }
                Component::AttributeInNoNamespace { local_name, operator, value, case_sensitivity } => {
                    attrs.push(AttrTest::Value {
                        name: I::local(local_name).clone(),
                        op: *operator,
                        value: I::value(value).into(),
                        case: *case_sensitivity,
                    });
                }
                _ => {}
            }
        }
        cur.classes = classes.into();
        cur.attrs = attrs.into();
        cur.seal();

        let sn = cur.sum_name.unwrap_or(0);
        if first_name {
            common_name = Some(sn);
            first_name = false;
        } else if common_name != Some(sn) {
            common_name = Some(0);
        }
        common_classes &= cur.sum_classes;
        common_attrs &= cur.sum_attrs;
        common_mask &= compound_required_mask(&cur);
    }

    let sum_name = common_name.unwrap_or(0);
    let required_all = common_mask & !subtree_bits::HAS_ELEMENT;
    if sum_name == 0 && common_classes == 0 && common_attrs == 0 && required_all == 0 {
        None
    } else {
        Some(FallbackFilter {
            sum_name,
            sum_classes: common_classes,
            sum_attrs: common_attrs,
            required_all,
            required_any: 0,
        })
    }
}

/// Compiles `list` when every selector in it is of the supported form.
pub(crate) fn compile<I: Source>(list: &SelectorList<I>) -> Option<FastList> {
    let mut selectors = Vec::with_capacity(list.len());
    let mut needs_doc = false;
    for sel in list.slice() {
        let mut compounds = Vec::new();
        let mut cur = Compound::default();
        let (mut classes, mut attrs, mut pseudos) = (Vec::new(), Vec::new(), Vec::new());
        for c in sel.iter_raw_match_order() {
            match c {
                Component::Combinator(comb) => {
                    cur.comb = match comb {
                        Combinator::Descendant => FastComb::Descendant,
                        Combinator::Child => FastComb::Child,
                        Combinator::NextSibling => FastComb::NextSibling,
                        Combinator::LaterSibling => FastComb::LaterSibling,
                        _ => return None,
                    };
                    cur.classes = std::mem::take(&mut classes).into();
                    cur.attrs = std::mem::take(&mut attrs).into();
                    cur.pseudos = std::mem::take(&mut pseudos).into();
                    cur.seal();
                    compounds.push(std::mem::take(&mut cur));
                }
                _ => {
                    if !compile_component(c, &mut cur, &mut classes, &mut attrs, &mut pseudos, &mut needs_doc) {
                        return None;
                    }
                }
            }
        }
        cur.classes = classes.into();
        cur.attrs = attrs.into();
        cur.pseudos = pseudos.into();
        cur.seal();
        compounds.push(cur);
        selectors.push(Complex { compounds: compounds.into() });
    }
    let anchor = match &selectors[..] {
        [one] => one.compounds.iter().enumerate().find_map(|(k, c)| {
            // An `#id` anchor walks descendants of `#id`, which never contains
            // siblings of `#id` when a `+` or `~` combinator sits to its right.
            let only_descendant_combs = one.compounds[..k]
                .iter()
                .all(|right| matches!(right.comb, FastComb::Descendant | FastComb::Child));
            only_descendant_combs.then(|| Some((c.id.clone()?, k == 0))).flatten()
        }),
        _ => None,
    };
    let testid_anchor = if anchor.is_none() {
        match &selectors[..] {
            [one] => one.compounds.first().and_then(|subj| {
                subj.attrs.iter().find_map(|a| match a {
                    AttrTest::Value {
                        name,
                        op: AttrSelectorOperator::Equal,
                        value,
                        case: ParsedCaseSensitivity::CaseSensitive,
                    } if &**name == "data-testid" => Some((value.clone(), true)),
                    _ => None,
                })
            }),
            _ => None,
        }
    } else {
        None
    };
    let quick_of = |subj: &Compound| -> QuickPseudo {
        if subj.pseudos.iter().any(|p| matches!(p, FastPseudo::Empty)) {
            QuickPseudo::Empty
        } else if subj.pseudos.iter().any(|p| matches!(p, FastPseudo::LastChild)) {
            QuickPseudo::LastChild
        } else if subj.pseudos.iter().any(|p| matches!(p, FastPseudo::FirstChild)) {
            QuickPseudo::FirstChild
        } else {
            QuickPseudo::None
        }
    };
    let single_fast = match &selectors[..] {
        [one] => match &one.compounds[..] {
            [subj] if subj.id.is_none() && subj.attrs.is_empty() && subj.pseudos.is_empty() => {
                match (&subj.local, &*subj.classes) {
                    (Some(n), []) if !n.mixed_case => {
                        SingleFast::TagOnly { sum_name: subj.sum_name.unwrap_or(0), local: n.lower.clone() }
                    }
                    (None, [cls]) => SingleFast::ClassOnly {
                        mask: crate::dom::SUM_ELEMENT | subj.sum_classes,
                        class: cls.clone(),
                    },
                    (Some(n), [cls]) if !n.mixed_case => {
                        let (mask, expected) = sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_classes);
                        SingleFast::TagAndClass { mask, expected, local: n.lower.clone(), class: cls.clone() }
                    }
                    _ => {
                        let (mask, expected) =
                            sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_classes | subj.sum_attrs);
                        SingleFast::SingleGeneral { mask, expected, quick: QuickPseudo::None }
                    }
                }
            }
            [subj] if subj.id.is_none() && subj.classes.is_empty() && subj.pseudos.is_empty() && subj.attrs.len() == 1 => {
                match (&subj.local, &subj.attrs[0]) {
                    (
                        local,
                        AttrTest::Value {
                            name,
                            op: AttrSelectorOperator::Equal,
                            value,
                            case: ParsedCaseSensitivity::CaseSensitive | ParsedCaseSensitivity::ExplicitCaseSensitive,
                        },
                    ) if local.as_ref().is_none_or(|n| !n.mixed_case) => {
                        let (mask, expected) = sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_attrs);
                        SingleFast::TagAndAttrEq {
                            mask,
                            expected,
                            local: local.as_ref().map(|n| n.lower.clone()),
                            attr_name: name.clone(),
                            attr_val: value.clone(),
                        }
                    }
                    _ => {
                        let (mask, expected) =
                            sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_classes | subj.sum_attrs);
                        SingleFast::SingleGeneral { mask, expected, quick: QuickPseudo::None }
                    }
                }
            }
            [subj, parent] if subj.comb == FastComb::Child => {
                let (subj_mask, subj_exp) =
                    sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_classes | subj.sum_attrs);
                let (parent_mask, parent_exp) =
                    sum_mask_expected(parent.sum_name.unwrap_or(0), parent.sum_classes | parent.sum_attrs);
                SingleFast::ChildTwo { subj_mask, subj_exp, parent_mask, parent_exp }
            }
            [subj, anc] if subj.comb == FastComb::Descendant => {
                let (subj_mask, subj_exp) =
                    sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_classes | subj.sum_attrs);
                let (anc_mask, anc_exp) =
                    sum_mask_expected(anc.sum_name.unwrap_or(0), anc.sum_classes | anc.sum_attrs);
                SingleFast::DescendantTwo { subj_mask, subj_exp, anc_mask, anc_exp }
            }
            [subj, ..] => {
                if subj.sum_name.is_none() && subj.sum_classes == 0 && subj.sum_attrs == 0 {
                    if let Some(FastPseudo::Is(list)) = subj.pseudos.iter().find(|p| matches!(p, FastPseudo::Is(_))) {
                        if !list.is_empty() && list.len() <= 4 && list.iter().all(|c| c.sum_name.is_some()) {
                            let mut names = [0u32; 4];
                            for (i, c) in list.iter().enumerate() {
                                names[i] = c.sum_name.unwrap();
                            }
                            SingleFast::MultiName { names, len: list.len() as u8 }
                        } else {
                            let (mask, expected) = sum_mask_expected(0, 0);
                            SingleFast::SingleGeneral { mask, expected, quick: quick_of(subj) }
                        }
                    } else {
                        let (mask, expected) = sum_mask_expected(0, 0);
                        SingleFast::SingleGeneral { mask, expected, quick: quick_of(subj) }
                    }
                } else {
                    let (mask, expected) =
                        sum_mask_expected(subj.sum_name.unwrap_or(0), subj.sum_classes | subj.sum_attrs);
                    SingleFast::SingleGeneral { mask, expected, quick: quick_of(subj) }
                }
            }
            [] => SingleFast::None,
        },
        list if list.len() >= 2 && list.len() <= 4 => {
            if list.iter().all(|s| {
                s.compounds
                    .first()
                    .is_some_and(|c| c.sum_name.is_some() && c.sum_classes == 0 && c.sum_attrs == 0)
            }) {
                let mut names = [0u32; 4];
                for (i, s) in list.iter().enumerate() {
                    names[i] = s.compounds[0].sum_name.unwrap();
                }
                SingleFast::MultiName { names, len: list.len() as u8 }
            } else if list.iter().all(|s| {
                s.compounds
                    .first()
                    .is_some_and(|c| c.sum_name.is_some() || c.sum_classes != 0 || c.sum_attrs != 0)
            }) {
                let mut filters = [(0u32, 0u32); 4];
                for (i, s) in list.iter().enumerate() {
                    let c = &s.compounds[0];
                    filters[i] = sum_mask_expected(c.sum_name.unwrap_or(0), c.sum_classes | c.sum_attrs);
                }
                SingleFast::MultiFilter { filters, len: list.len() as u8 }
            } else {
                SingleFast::None
            }
        }
        _ => SingleFast::None,
    };
    let (required_all, required_any) = match &selectors[..] {
        [] => (0, 0),
        [one] => {
            let Some(subj) = one.compounds.first() else {
                return Some(FastList {
                    selectors: selectors.into(),
                    needs_doc,
                    anchor,
                    testid_anchor,
                    single_fast,
                    required_all: 0,
                    required_any: 0,
                });
            };
            let req_all = compound_required_mask(subj) & !subtree_bits::HAS_ELEMENT;
            let mut req_any = 0u64;
            if let Some(FastPseudo::Is(list)) = subj.pseudos.iter().find(|p| matches!(p, FastPseudo::Is(_))) {
                if !list.is_empty() {
                    let mut union_m = 0u64;
                    let mut ok = true;
                    for b in list {
                        let bit = rarest_subtree_bit(compound_required_mask(b));
                        if bit == 0 {
                            ok = false;
                            break;
                        }
                        union_m |= bit;
                    }
                    if ok && (union_m & req_all) != union_m {
                        req_any = union_m;
                    }
                }
            }
            (req_all, req_any)
        }
        many => {
            let mut inter = u64::MAX;
            let mut union_m = 0u64;
            let mut ok = true;
            for sel in many {
                let cm = sel
                    .compounds
                    .first()
                    .map_or(0, |subj| compound_required_mask(subj) & !subtree_bits::HAS_ELEMENT);
                inter &= cm;
                let bit = rarest_subtree_bit(cm);
                if bit == 0 {
                    ok = false;
                } else {
                    union_m |= bit;
                }
            }
            let req_any = if ok && (union_m & inter) != union_m { union_m } else { 0 };
            (inter, req_any)
        }
    };
    Some(FastList {
        selectors: selectors.into(),
        needs_doc,
        anchor,
        testid_anchor,
        single_fast,
        required_all,
        required_any,
    })
}

/// What one call's tests need from the document, read once.
pub(crate) struct Cx<'a> {
    dom: &'a Dom,
    /// Ids and classes compare ASCII case-insensitively.
    quirks: bool,
    /// An HTML document: its HTML elements compare names in lowercase.
    html_doc: bool,
    /// `:scope` element (`NIL` when scoping root is not an element, in which case `:scope` matches `:root`).
    scope: u32,
    /// Optional borrowed warm `EulerWalk` (avoids per-node `RefCell::borrow()` in `:empty` / `:has`).
    euler: Option<&'a EulerWalk>,
    /// O(1) amortized `:nth-child` cursor: `(parent_slot, last_child_slot, last_1based_pos)`.
    nth_cache: Cell<(u32, u32, i32)>,
    /// O(1) amortized `:nth-last-child` cursor: `(parent_slot, last_child_slot, last_1based_pos)`.
    nth_last_cache: Cell<(u32, u32, i32)>,
    /// O(1) amortized `:nth-of-type` cursor: `(parent_slot, last_child_slot, last_1based_pos)`.
    nth_type_cache: Cell<(u32, u32, i32)>,
    /// O(1) amortized `:nth-last-of-type` cursor: `(parent_slot, last_child_slot, last_1based_pos)`.
    nth_last_type_cache: Cell<(u32, u32, i32)>,
    /// O(1) amortized `~` (`LaterSibling`) miss barrier: `(parent_slot, compound_ptr, last_known_miss_sib)`.
    later_sib_miss: Cell<(u32, usize, u32)>,
}

/// How a compound failed to match from an element (`selectors`'
/// `SelectorMatchingResult` for descendant and child combinators).
#[derive(PartialEq)]
enum Res {
    Matched,
    /// Try the next ancestor for the closest descendant combinator.
    Restart,
    /// No ancestor can match: stop.
    Global,
}

impl<'a> Cx<'a> {
    /// The context for `list` on nodes of the document `doc`.
    #[inline]
    pub(crate) fn new(dom: &'a Dom, list: &FastList, doc: u32, scope: u32) -> Cx<'a> {
        let nth_cache = Cell::new((NIL, NIL, 0));
        let nth_last_cache = Cell::new((NIL, NIL, 0));
        let nth_type_cache = Cell::new((NIL, NIL, 0));
        let nth_last_type_cache = Cell::new((NIL, NIL, 0));
        let later_sib_miss = Cell::new((NIL, 0, NIL));
        if !list.needs_doc {
            return Cx {
                dom,
                quirks: false,
                html_doc: false,
                scope,
                euler: None,
                nth_cache,
                nth_last_cache,
                nth_type_cache,
                nth_last_type_cache,
                later_sib_miss,
            };
        }
        match &dom.n(doc).kind {
            NodeKind::Document(d) => Cx {
                dom,
                quirks: d.quirks == QuirksMode::Quirks,
                html_doc: d.kind == DocumentKind::Html,
                scope,
                euler: None,
                nth_cache,
                nth_last_cache,
                nth_type_cache,
                nth_last_type_cache,
                later_sib_miss,
            },
            _ => Cx {
                dom,
                quirks: false,
                html_doc: false,
                scope,
                euler: None,
                nth_cache,
                nth_last_cache,
                nth_type_cache,
                nth_last_type_cache,
                later_sib_miss,
            },
        }
    }

    #[inline]
    fn with_euler(&self, euler: &'a EulerWalk) -> Cx<'a> {
        Cx {
            dom: self.dom,
            quirks: self.quirks,
            html_doc: self.html_doc,
            scope: self.scope,
            euler: Some(euler),
            nth_cache: Cell::new((NIL, NIL, 0)),
            nth_last_cache: Cell::new((NIL, NIL, 0)),
            nth_type_cache: Cell::new((NIL, NIL, 0)),
            nth_last_type_cache: Cell::new((NIL, NIL, 0)),
            later_sib_miss: Cell::new((NIL, 0, NIL)),
        }
    }

    /// Whether element node `n` (slot `idx`, its data `e`) matches a selector of `list`.
    #[inline]
    pub(crate) fn matches(&self, list: &FastList, idx: u32, n: &Node, e: &ElementData) -> bool {
        list.selectors.iter().any(|sel| self.complex(sel, idx, n, e))
    }

    /// Whether the summary `sum` of an element proves that no selector of
    /// `list` matches it.
    #[inline]
    pub(crate) fn rejects_all(&self, list: &FastList, sum: u32) -> bool {
        list.selectors.iter().all(|sel| sel.compounds.first().is_none_or(|subject| self.rejects(subject, sum)))
    }

    /// Whether the summary `sum` of an element proves that `c` fails on it.
    #[inline(always)]
    fn rejects(&self, c: &Compound, sum: u32) -> bool {
        if let Some(h) = c.sum_name {
            if sum & crate::dom::SUM_NAME != h {
                return true;
            }
        }
        if sum & c.sum_attrs != c.sum_attrs {
            return true;
        }
        // Quirks mode compares classes ASCII case-insensitively.
        !self.quirks && sum & c.sum_classes != c.sum_classes
    }

    #[inline]
    fn complex(&self, sel: &Complex, idx: u32, n: &Node, e: &ElementData) -> bool {
        let Some((subject, rest)) = sel.compounds.split_first() else { return false };
        self.compound(subject, idx, e) && (rest.is_empty() || self.relate(subject.comb, rest, n) == Res::Matched)
    }

    fn relate(&self, comb: FastComb, rest: &[Compound], node: &Node) -> Res {
        let (c, more) = rest.split_first().expect("a compound");
        match comb {
            FastComb::Child | FastComb::Descendant => {
                let child = comb == FastComb::Child;
                let mut parent = node.parent;
                loop {
                    if parent == NIL {
                        return Res::Global;
                    }
                    let w = self.dom.w(parent);
                    if w.sum == 0 {
                        // No element: a document or shadow root (or fragment).
                        return Res::Global;
                    }
                    if !self.rejects(c, w.sum) {
                        let pnode = self.dom.n(parent);
                        let NodeKind::Element(e) = &pnode.kind else { return Res::Global };
                        if self.compound(c, parent, e) {
                            let r = if more.is_empty() {
                                Res::Matched
                            } else {
                                self.relate(c.comb, more, pnode)
                            };
                            if r != Res::Restart {
                                return r;
                            }
                        }
                    }
                    if child {
                        return Res::Restart;
                    }
                    parent = w.parent;
                }
            }
            FastComb::NextSibling => {
                let mut sib = node.prev;
                while sib != NIL {
                    let w = self.dom.w(sib);
                    if w.sum != 0 {
                        if !self.rejects(c, w.sum) {
                            let snode = self.dom.n(sib);
                            if let NodeKind::Element(e) = &snode.kind {
                                if self.compound(c, sib, e) {
                                    return if more.is_empty() {
                                        Res::Matched
                                    } else {
                                        self.relate(c.comb, more, snode)
                                    };
                                }
                            }
                        }
                        return Res::Restart;
                    }
                    sib = self.dom.n(sib).prev;
                }
                Res::Restart
            }
            FastComb::LaterSibling => {
                let parent = node.parent;
                let c_ptr = c as *const Compound as usize;
                let (mp, mc, miss_barrier) = self.later_sib_miss.get();
                let barrier = if mp == parent && mc == c_ptr { miss_barrier } else { NIL };
                let first_sib = node.prev;
                let mut sib = first_sib;
                while sib != NIL {
                    if sib == barrier {
                        if first_sib != NIL {
                            self.later_sib_miss.set((parent, c_ptr, first_sib));
                        }
                        return Res::Restart;
                    }
                    let w = self.dom.w(sib);
                    if w.sum != 0 && !self.rejects(c, w.sum) {
                        let snode = self.dom.n(sib);
                        if let NodeKind::Element(e) = &snode.kind {
                            if self.compound(c, sib, e) {
                                let r = if more.is_empty() {
                                    Res::Matched
                                } else {
                                    self.relate(c.comb, more, snode)
                                };
                                if r != Res::Restart {
                                    return r;
                                }
                            }
                        }
                    }
                    sib = self.dom.n(sib).prev;
                }
                if first_sib != NIL {
                    self.later_sib_miss.set((parent, c_ptr, first_sib));
                }
                Res::Restart
            }
        }
    }

    #[inline]
    fn has_prev_element_sibling(&self, idx: u32) -> bool {
        let walk = self.dom.walk_slice();
        let mut cur = self.dom.n(idx).prev;
        while cur != NIL {
            if walk[cur as usize].sum != 0 {
                return true;
            }
            cur = self.dom.n(cur).prev;
        }
        false
    }

    #[inline]
    fn has_next_element_sibling(&self, idx: u32) -> bool {
        let walk = self.dom.walk_slice();
        let mut cur = walk[idx as usize].next;
        while cur != NIL {
            if walk[cur as usize].sum != 0 {
                return true;
            }
            cur = walk[cur as usize].next;
        }
        false
    }

    #[inline]
    fn nth_child_index(&self, idx: u32) -> i32 {
        let walk = self.dom.walk_slice();
        let parent = walk[idx as usize].parent;
        let (cached_parent, cached_slot, cached_pos) = self.nth_cache.get();
        if idx == cached_slot && parent == cached_parent {
            return cached_pos;
        }
        let mut pos = 1i32;
        let mut cur = self.dom.n(idx).prev;
        while cur != NIL {
            if cur == cached_slot && parent == cached_parent {
                pos += cached_pos;
                break;
            }
            if walk[cur as usize].sum != 0 {
                pos += 1;
            }
            cur = self.dom.n(cur).prev;
        }
        self.nth_cache.set((parent, idx, pos));
        pos
    }

    #[inline]
    fn nth_last_child_index(&self, idx: u32) -> i32 {
        let walk = self.dom.walk_slice();
        let parent = walk[idx as usize].parent;
        let (cached_parent, cached_slot, cached_pos) = self.nth_last_cache.get();
        if parent == cached_parent && cached_slot != NIL {
            if idx == cached_slot {
                return cached_pos;
            }
            // Forward tree-order fast path: walk prev to cached_slot (usually 1 step).
            let mut delta = 1i32;
            let mut cur = self.dom.n(idx).prev;
            while cur != NIL {
                if cur == cached_slot {
                    let pos = cached_pos - delta;
                    self.nth_last_cache.set((parent, idx, pos));
                    return pos;
                }
                if walk[cur as usize].sum != 0 {
                    delta += 1;
                }
                cur = self.dom.n(cur).prev;
            }
        }
        let mut pos = 1i32;
        let mut cur = walk[idx as usize].next;
        while cur != NIL {
            if walk[cur as usize].sum != 0 {
                pos += 1;
            }
            cur = walk[cur as usize].next;
        }
        self.nth_last_cache.set((parent, idx, pos));
        pos
    }

    #[inline]
    fn is_empty_element(&self, idx: u32) -> bool {
        if let Some(euler) = self.euler {
            if let Some(e) = euler.entry_by_idx(idx) {
                if e.exit == e.enter + 1 {
                    return true;
                }
                if (e.subtree_mask & subtree_bits::HAS_TEXT) != 0 {
                    return false;
                }
            }
        }
        let walk = self.dom.walk_slice();
        let mut c = walk[idx as usize].first_child;
        while c != NIL {
            if walk[c as usize].sum != 0 {
                return false;
            }
            match &self.dom.n(c).kind {
                NodeKind::Text(s) | NodeKind::CData(s) if !s.is_empty() => return false,
                _ => {}
            }
            c = walk[c as usize].next;
        }
        true
    }

    #[inline]
    fn is_root_element(&self, idx: u32) -> bool {
        let p = self.dom.walk_slice()[idx as usize].parent;
        p != NIL && matches!(self.dom.n(p).kind, NodeKind::Document(_))
    }

    #[inline]
    fn matches_complex_list(&self, list: &[Complex], idx: u32) -> bool {
        let n = self.dom.n(idx);
        let NodeKind::Element(e) = &n.kind else { return false };
        list.iter().any(|sel| self.complex(sel, idx, n, e))
    }

    #[inline]
    fn nth_child_of_matches(&self, ab: AnPlusB, list: &[Complex], idx: u32, e: &ElementData) -> bool {
        let n = self.dom.n(idx);
        if !list.iter().any(|sel| self.complex(sel, idx, n, e)) {
            return false;
        }
        let walk = self.dom.walk_slice();
        let mut pos = 1i32;
        let mut cur = n.prev;
        while cur != NIL {
            if walk[cur as usize].sum != 0 && self.matches_complex_list(list, cur) {
                pos += 1;
            }
            cur = self.dom.n(cur).prev;
        }
        ab.matches_index(pos)
    }

    #[inline]
    fn nth_last_child_of_matches(&self, ab: AnPlusB, list: &[Complex], idx: u32, e: &ElementData) -> bool {
        let n = self.dom.n(idx);
        if !list.iter().any(|sel| self.complex(sel, idx, n, e)) {
            return false;
        }
        let walk = self.dom.walk_slice();
        let mut pos = 1i32;
        let mut cur = walk[idx as usize].next;
        while cur != NIL {
            if walk[cur as usize].sum != 0 && self.matches_complex_list(list, cur) {
                pos += 1;
            }
            cur = walk[cur as usize].next;
        }
        ab.matches_index(pos)
    }

    #[inline]
    fn has_prev_of_type(&self, idx: u32, e: &ElementData) -> bool {
        let walk = self.dom.walk_slice();
        let mut cur = self.dom.n(idx).prev;
        while cur != NIL {
            if walk[cur as usize].sum != 0 {
                if let Some(ce) = self.dom.n(cur).element() {
                    if ce.name.local == e.name.local && ce.name.ns == e.name.ns {
                        return true;
                    }
                }
            }
            cur = self.dom.n(cur).prev;
        }
        false
    }

    #[inline]
    fn has_next_of_type(&self, idx: u32, e: &ElementData) -> bool {
        let walk = self.dom.walk_slice();
        let mut cur = walk[idx as usize].next;
        while cur != NIL {
            if walk[cur as usize].sum != 0 {
                if let Some(ce) = self.dom.n(cur).element() {
                    if ce.name.local == e.name.local && ce.name.ns == e.name.ns {
                        return true;
                    }
                }
            }
            cur = walk[cur as usize].next;
        }
        false
    }

    #[inline]
    fn nth_of_type_index(&self, idx: u32, e: &ElementData) -> i32 {
        let walk = self.dom.walk_slice();
        let parent = walk[idx as usize].parent;
        let (cached_parent, cached_slot, cached_pos) = self.nth_type_cache.get();
        let cache_same_type = parent == cached_parent
            && cached_slot != NIL
            && self
                .dom
                .n(cached_slot)
                .element()
                .is_some_and(|ce| ce.name.local == e.name.local && ce.name.ns == e.name.ns);
        if cache_same_type && idx == cached_slot {
            return cached_pos;
        }
        let mut pos = 1i32;
        let mut cur = self.dom.n(idx).prev;
        while cur != NIL {
            if cache_same_type && cur == cached_slot {
                pos += cached_pos;
                break;
            }
            if walk[cur as usize].sum != 0 {
                if let Some(ce) = self.dom.n(cur).element() {
                    if ce.name.local == e.name.local && ce.name.ns == e.name.ns {
                        pos += 1;
                    }
                }
            }
            cur = self.dom.n(cur).prev;
        }
        self.nth_type_cache.set((parent, idx, pos));
        pos
    }

    #[inline]
    fn nth_last_of_type_index(&self, idx: u32, e: &ElementData) -> i32 {
        let walk = self.dom.walk_slice();
        let parent = walk[idx as usize].parent;
        let (cached_parent, cached_slot, cached_pos) = self.nth_last_type_cache.get();
        if parent == cached_parent
            && cached_slot != NIL
            && self
                .dom
                .n(cached_slot)
                .element()
                .is_some_and(|ce| ce.name.local == e.name.local && ce.name.ns == e.name.ns)
        {
            if idx == cached_slot {
                return cached_pos;
            }
            let mut delta = 1i32;
            let mut cur = self.dom.n(idx).prev;
            while cur != NIL {
                if cur == cached_slot {
                    let pos = cached_pos - delta;
                    self.nth_last_type_cache.set((parent, idx, pos));
                    return pos;
                }
                if walk[cur as usize].sum != 0 {
                    if let Some(ce) = self.dom.n(cur).element() {
                        if ce.name.local == e.name.local && ce.name.ns == e.name.ns {
                            delta += 1;
                        }
                    }
                }
                cur = self.dom.n(cur).prev;
            }
        }
        let mut pos = 1i32;
        let mut cur = walk[idx as usize].next;
        while cur != NIL {
            if walk[cur as usize].sum != 0 {
                if let Some(ce) = self.dom.n(cur).element() {
                    if ce.name.local == e.name.local && ce.name.ns == e.name.ns {
                        pos += 1;
                    }
                }
            }
            cur = walk[cur as usize].next;
        }
        self.nth_last_type_cache.set((parent, idx, pos));
        pos
    }

    #[inline]
    fn has_descendant(&self, idx: u32, list: &[Compound], req_mask: u64) -> bool {
        if req_mask != 0 {
            if let Some(euler) = self.euler {
                if let Some(entry) = euler.entry_by_idx(idx) {
                    if (entry.subtree_mask & req_mask) != req_mask {
                        return false;
                    }
                }
            } else {
                let tv = self.dom.topology_version();
                let euler_guard = self.dom.euler_cache.borrow();
                if let Some(euler) = euler_guard.as_ref() {
                    if euler.topology_version == tv {
                        if let Some(entry) = euler.entry_by_idx(idx) {
                            if (entry.subtree_mask & req_mask) != req_mask {
                                return false;
                            }
                        }
                    }
                }
            }
        }
        let walk = self.dom.walk_slice();
        let mut cur = walk[idx as usize].first_child;
        while cur != NIL {
            let w = walk[cur as usize];
            if w.sum != 0 && list.iter().any(|c| !self.rejects(c, w.sum)) {
                if let Some(ce) = self.dom.n(cur).element() {
                    if list.iter().any(|c| !self.rejects(c, w.sum) && self.compound(c, cur, ce)) {
                        return true;
                    }
                }
            }
            cur = next_in_walk(walk, cur, w, idx);
        }
        false
    }

    #[inline]
    fn has_child(&self, idx: u32, list: &[Compound]) -> bool {
        let walk = self.dom.walk_slice();
        let mut cur = walk[idx as usize].first_child;
        while cur != NIL {
            let w = walk[cur as usize];
            if w.sum != 0 && list.iter().any(|c| !self.rejects(c, w.sum)) {
                if let Some(ce) = self.dom.n(cur).element() {
                    if list.iter().any(|c| !self.rejects(c, w.sum) && self.compound(c, cur, ce)) {
                        return true;
                    }
                }
            }
            cur = w.next;
        }
        false
    }

    #[inline(never)]
    fn pseudo(&self, p: &FastPseudo, idx: u32, e: &ElementData) -> bool {
        match p {
            FastPseudo::FirstChild => !self.has_prev_element_sibling(idx),
            FastPseudo::LastChild => !self.has_next_element_sibling(idx),
            FastPseudo::OnlyChild => !self.has_prev_element_sibling(idx) && !self.has_next_element_sibling(idx),
            FastPseudo::NthChild(ab) => ab.matches_index(self.nth_child_index(idx)),
            FastPseudo::NthLastChild(ab) => ab.matches_index(self.nth_last_child_index(idx)),
            FastPseudo::FirstOfType => !self.has_prev_of_type(idx, e),
            FastPseudo::LastOfType => !self.has_next_of_type(idx, e),
            FastPseudo::OnlyOfType => !self.has_prev_of_type(idx, e) && !self.has_next_of_type(idx, e),
            FastPseudo::NthOfType(ab) => ab.matches_index(self.nth_of_type_index(idx, e)),
            FastPseudo::NthLastOfType(ab) => ab.matches_index(self.nth_last_of_type_index(idx, e)),
            FastPseudo::NthChildOf(ab, list) => self.nth_child_of_matches(*ab, list, idx, e),
            FastPseudo::NthLastChildOf(ab, list) => self.nth_last_child_of_matches(*ab, list, idx, e),
            FastPseudo::Empty => self.is_empty_element(idx),
            FastPseudo::Root => self.is_root_element(idx),
            FastPseudo::Scope => {
                if self.scope != NIL {
                    idx == self.scope
                } else {
                    self.is_root_element(idx)
                }
            }
            FastPseudo::State(pc) => self.dom.matches_state(idx, pc),
            FastPseudo::Not(list) => !list.iter().any(|ic| self.compound(ic, idx, e)),
            FastPseudo::NotComplex(list) => !list.iter().any(|sel| self.complex(sel, idx, self.dom.n(idx), e)),
            FastPseudo::Is(list) => list.iter().any(|ic| self.compound(ic, idx, e)),
            FastPseudo::IsComplex(list) => list.iter().any(|sel| self.complex(sel, idx, self.dom.n(idx), e)),
            FastPseudo::HasDescendant(list, req_mask) => self.has_descendant(idx, list, *req_mask),
            FastPseudo::HasChild(list, _) => self.has_child(idx, list),
        }
    }

    /// The tests of `c` on `e` (at slot `idx`): inline, so a universal compound reads
    /// nothing of the element and a type test is one atom compare.
    #[inline(always)]
    fn compound(&self, c: &Compound, idx: u32, e: &ElementData) -> bool {
        let html = || self.html_doc && e.is_html();
        if let Some(n) = &c.local {
            let want = n.pick(html);
            if e.name.local != *want
                && !(self.html_doc && e.name.ns == ns!(svg) && e.name.local.eq_ignore_ascii_case(want))
            {
                return false;
            }
        }
        if let Some(id) = &c.id {
            match e.id_atom() {
                Some(own) if own == id || (self.quirks && own.eq_ignore_ascii_case(id)) => {}
                _ => return false,
            }
        }
        if !c.classes.is_empty() {
            let own = e.classes();
            for class in &*c.classes {
                if !own.contains(class) && !(self.quirks && own.iter().any(|o| o.eq_ignore_ascii_case(class))) {
                    return false;
                }
            }
        }
        if !c.attrs.is_empty() && !self.attrs(c, e) {
            return false;
        }
        c.pseudos.is_empty() || self.pseudos(c, idx, e)
    }

    #[inline(never)]
    fn pseudos(&self, c: &Compound, idx: u32, e: &ElementData) -> bool {
        c.pseudos.iter().all(|p| self.pseudo(p, idx, e))
    }

    #[inline]
    fn attrs(&self, c: &Compound, e: &ElementData) -> bool {
        c.attrs.iter().all(|t| attr_matches(t, e, || self.html_doc && e.is_html()))
    }
}

#[inline]
fn attr_matches(t: &AttrTest, e: &ElementData, html: impl Fn() -> bool) -> bool {
    match t {
        AttrTest::Exists(n) => {
            let want = n.pick(html);
            e.attrs.iter().any(|a| a.name.local == *want && a.name.ns == ns!())
        }
        AttrTest::Value { name, op, value, case } => {
            if matches!(op, AttrSelectorOperator::Equal)
                && matches!(
                    case,
                    ParsedCaseSensitivity::CaseSensitive | ParsedCaseSensitivity::ExplicitCaseSensitive
                )
            {
                let want = &**value;
                return e.attrs.iter().any(|a| a.name.local == *name && a.name.ns == ns!() && &*a.value == want);
            }
            let case = match case {
                ParsedCaseSensitivity::CaseSensitive | ParsedCaseSensitivity::ExplicitCaseSensitive => {
                    CaseSensitivity::CaseSensitive
                }
                ParsedCaseSensitivity::AsciiCaseInsensitive => CaseSensitivity::AsciiCaseInsensitive,
                ParsedCaseSensitivity::AsciiCaseInsensitiveIfInHtmlElementInHtmlDocument if html() => {
                    CaseSensitivity::AsciiCaseInsensitive
                }
                ParsedCaseSensitivity::AsciiCaseInsensitiveIfInHtmlElementInHtmlDocument => {
                    CaseSensitivity::CaseSensitive
                }
            };
            e.attrs.iter().any(|a| a.name.local == *name && a.name.ns == ns!() && op.eval_str(&a.value, value, case))
        }
    }
}

impl Dom {
    /// `Element.matches` for a compiled list on node `n`; `None` when it is
    /// no element.
    pub(crate) fn fast_matches(&self, el: u32, n: &Node, list: &FastList) -> Option<bool> {
        let NodeKind::Element(e) = &n.kind else { return None };
        Some(Cx::new(self, list, n.owner_doc, el).matches(list, el, n, e))
    }

    /// `Element.closest` for a compiled list on node `el` (`n`).
    pub(crate) fn fast_closest(&self, el: u32, n: &Node, list: &FastList) -> Option<u32> {
        let cx = Cx::new(self, list, n.owner_doc, el);
        let mut cur = el;
        let mut node = n;
        while let NodeKind::Element(e) = &node.kind {
            if cx.matches(list, cur, node, e) {
                return Some(cur);
            }
            cur = node.parent;
            if cur == NIL {
                break;
            }
            node = self.n(cur);
        }
        None
    }

    /// Calls `found` for each element below `r` matching `list`, in tree
    /// order, while it returns true (`first_only`: it returns false on the
    /// first, as `querySelector`'s does).
    pub(crate) fn fast_select(&self, r: u32, list: &FastList, first_only: bool, mut found: impl FnMut(u32) -> bool) {
        let r_node = self.n(r);
        let scope = if r_node.is_element() { r } else { NIL };
        let cx = Cx::new(self, list, r_node.owner_doc, scope);
        let mut start = r;
        if let (Some((id, subject)), false) = (&list.anchor, cx.quirks) {
            // The tree scope's id index: where the elements with the id are.
            // (Several elements with it, or a tree without an index: walk.)
            match self.indexed_by_id_count(self.root_idx(r), id) {
                None => {}
                Some((_, 0)) => return,
                Some((e, count)) if *subject && (count == 1 || first_only) => {
                    // The one element that can match; or, of several with the
                    // id, the first in the scope: every match has the id, so
                    // that one is the first match when it is below `r` and
                    // matches (otherwise walk).
                    if e != r && self.is_inclusive_ancestor(r, e) {
                        let n = self.n(e);
                        if let NodeKind::Element(data) = &n.kind {
                            if cx.matches(list, e, n, data) {
                                found(e);
                                return;
                            }
                        }
                    }
                    if count == 1 {
                        return;
                    }
                }
                Some((e, 1)) => {
                    // Every match is below the one element with the id.
                    if self.is_inclusive_ancestor(r, e) {
                        start = e;
                    } else if !self.is_inclusive_ancestor(e, r) {
                        return;
                    }
                }
                Some(_) => {}
            }
        }
        if let Some((ref val, true)) = list.testid_anchor {
            if self.has_semantic_index.get() {
                if let Ok(nodes) = self.nodes_with_testid_attr(self.id_of(r), "data-testid", val) {
                    for nid in nodes {
                        let e = nid.idx;
                        if e != r {
                            let n = self.n(e);
                            if let NodeKind::Element(data) = &n.kind {
                                if cx.matches(list, e, n, data) && !found(e) {
                                    break;
                                }
                            }
                        }
                    }
                    return;
                }
            }
        }
        // Direct-children-only fast path for `:scope > X` when scoped to an element:
        // only direct children of `r` can match, so this is O(deg(r)) instead of O(subtree(r)).
        if scope == r && start == r {
            if let [one] = &list.selectors[..] {
                if let [subj, parent_c] = &one.compounds[..] {
                    if subj.comb == FastComb::Child
                        && parent_c.pseudos.iter().any(|p| matches!(p, FastPseudo::Scope))
                    {
                        let Some(re) = r_node.element() else { return };
                        if !cx.compound(parent_c, r, re) {
                            return;
                        }
                        let walk = self.walk_slice();
                        let mut cur = walk[r as usize].first_child;
                        while cur != NIL {
                            let w = walk[cur as usize];
                            if w.sum != 0 && !cx.rejects(subj, w.sum) {
                                if let NodeKind::Element(e) = &self.n(cur).kind {
                                    if cx.compound(subj, cur, e) && !found(cur) {
                                        return;
                                    }
                                }
                            }
                            cur = w.next;
                        }
                        return;
                    }
                }
            }
        }
        // Lazy scope-level class/tag index for repeated queries on a tree scope root (`doc` or
        // shadow root) in non-quirks mode: O(hits) instead of O(N).
        if !cx.quirks {
            match &list.single_fast {
                SingleFast::ClassOnly { class, .. } => {
                    let cls: &str = class;
                    if self
                        .with_selector_index(start, |idx| {
                            for &cur in idx.by_class(cls) {
                                if !found(cur) {
                                    break;
                                }
                            }
                        })
                        .is_some()
                    {
                        return;
                    }
                }
                SingleFast::TagOnly { local, .. } => {
                    let local_str: &str = local;
                    let lower_owned;
                    let lower = if !local_str.bytes().any(|b| b.is_ascii_uppercase()) {
                        local_str
                    } else {
                        lower_owned = local_str.to_ascii_lowercase();
                        &lower_owned
                    };
                    if self
                        .with_selector_index(start, |idx| {
                            for &cur in idx.by_tag_lower(lower) {
                                if let NodeKind::Element(e) = &self.n(cur).kind {
                                    if (e.name.local == *local
                                        || (cx.html_doc
                                            && e.name.ns == ns!(svg)
                                            && e.name.local.eq_ignore_ascii_case(local)))
                                        && !found(cur)
                                    {
                                        break;
                                    }
                                }
                            }
                        })
                        .is_some()
                    {
                        return;
                    }
                }
                SingleFast::TagAndClass { local, class, .. } => {
                    let cls: &str = class;
                    let local_str: &str = local;
                    let lower_owned;
                    let lower = if !local_str.bytes().any(|b| b.is_ascii_uppercase()) {
                        local_str
                    } else {
                        lower_owned = local_str.to_ascii_lowercase();
                        &lower_owned
                    };
                    if self
                        .with_selector_index(start, |idx| {
                            let by_cls = idx.by_class(cls);
                            let by_tag = idx.by_tag_lower(lower);
                            if by_cls.len() <= by_tag.len() {
                                for &cur in by_cls {
                                    if let NodeKind::Element(e) = &self.n(cur).kind {
                                        if (e.name.local == *local
                                            || (cx.html_doc
                                                && e.name.ns == ns!(svg)
                                                && e.name.local.eq_ignore_ascii_case(local)))
                                            && !found(cur)
                                        {
                                            break;
                                        }
                                    }
                                }
                            } else {
                                for &cur in by_tag {
                                    if let NodeKind::Element(e) = &self.n(cur).kind {
                                        if (e.name.local == *local
                                            || (cx.html_doc
                                                && e.name.ns == ns!(svg)
                                                && e.name.local.eq_ignore_ascii_case(local)))
                                            && e.classes().contains(class)
                                            && !found(cur)
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        })
                        .is_some()
                    {
                        return;
                    }
                }
                SingleFast::TagAndAttrEq { mask, expected, local: Some(local), attr_name, attr_val } => {
                    let (mask, expected) = (*mask, *expected);
                    let want_val = &**attr_val;
                    let local_str: &str = local;
                    let lower_owned;
                    let lower = if !local_str.bytes().any(|b| b.is_ascii_uppercase()) {
                        local_str
                    } else {
                        lower_owned = local_str.to_ascii_lowercase();
                        &lower_owned
                    };
                    let walk = self.walk_slice();
                    if self
                        .with_selector_index(start, |idx| {
                            for &cur in idx.by_tag_lower(lower) {
                                if (walk[cur as usize].sum & mask) == expected {
                                    if let NodeKind::Element(e) = &self.n(cur).kind {
                                        let tag_ok = e.name.local == *local
                                            || (cx.html_doc
                                                && e.name.ns == ns!(svg)
                                                && e.name.local.eq_ignore_ascii_case(local));
                                        if tag_ok
                                            && e.attrs.iter().any(|a| {
                                                a.name.local == *attr_name && a.name.ns == ns!() && &*a.value == want_val
                                            })
                                            && !found(cur)
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        })
                        .is_some()
                    {
                        return;
                    }
                }
                SingleFast::ChildTwo { subj_mask, subj_exp, parent_mask, parent_exp } => {
                    let subj = &list.selectors[0].compounds[0];
                    let subj_class = (!cx.quirks).then(|| subj.classes.first()).flatten();
                    let subj_local = subj.local.as_ref().filter(|n| !n.mixed_case).map(|n| &n.lower);
                    if subj_class.is_some() || subj_local.is_some() {
                        let (subj_mask, subj_exp) = (*subj_mask, *subj_exp);
                        let (parent_mask, parent_exp) = (*parent_mask, *parent_exp);
                        let parent_c = &list.selectors[0].compounds[1];
                        let walk = self.walk_slice();
                        if self
                            .with_selector_index(start, |idx| {
                                let candidates: &[u32] = if let (Some(cls), Some(loc)) = (subj_class, subj_local) {
                                    let by_c = idx.by_class(cls);
                                    let by_t = idx.by_tag_lower(loc);
                                    if by_c.len() <= by_t.len() { by_c } else { by_t }
                                } else if let Some(cls) = subj_class {
                                    idx.by_class(cls)
                                } else {
                                    idx.by_tag_lower(subj_local.unwrap())
                                };
                                let mut last_parent = NIL;
                                let mut last_parent_ok = false;
                                for &cur in candidates {
                                    let w = walk[cur as usize];
                                    if (w.sum & subj_mask) != subj_exp {
                                        continue;
                                    }
                                    let p = w.parent;
                                    if p == NIL {
                                        continue;
                                    }
                                    let parent_ok = if p == last_parent {
                                        last_parent_ok
                                    } else {
                                        let pw = walk[p as usize];
                                        let ok = (pw.sum & parent_mask) == parent_exp
                                            && matches!(&self.n(p).kind, NodeKind::Element(pe) if cx.compound(parent_c, p, pe));
                                        last_parent = p;
                                        last_parent_ok = ok;
                                        ok
                                    };
                                    if parent_ok {
                                        if let NodeKind::Element(se) = &self.n(cur).kind {
                                            if cx.compound(subj, cur, se) && !found(cur) {
                                                break;
                                            }
                                        }
                                    }
                                }
                            })
                            .is_some()
                        {
                            return;
                        }
                    }
                }
                _ => {}
            }
        }
        // If an `EulerWalk` is already warm for `start` at the current `topology_version` and
        // `required_all | required_any` can prune subtrees, walk `pre_order` linearly and
        // skip entire non-matching subtrees in O(1) with specialized register-hoisted loops.
        let req_all = list.required_all;
        let req_any = list.required_any;
        if (req_all | req_any) != 0 {
            let tv = self.topology_version();
            let euler_guard = self.euler_cache.borrow();
            if let Some(euler) = euler_guard.as_ref().filter(|w| w.root == start && w.topology_version == tv) {
                self.fast_select_euler(start, list, &cx, euler, &mut found);
                return;
            }
        }

        // The walk reads the dense 16-byte walk array (`crate::dom::Walk`), and a
        // node only when it is an element its summary does not rule out.
        let walk = self.walk_slice();
        let mut cur = walk[start as usize].first_child;
        if cur == NIL {
            return;
        }
        if !cx.quirks {
            match &list.single_fast {
                SingleFast::TagOnly { sum_name, local } => {
                    let sum_name = *sum_name;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if (w.sum & crate::dom::SUM_NAME) == sum_name {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if (e.name.local == *local
                                    || (cx.html_doc && e.name.ns == ns!(svg) && e.name.local.eq_ignore_ascii_case(local)))
                                    && !found(cur)
                                {
                                    return;
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::ClassOnly { mask, class } => {
                    let mask = *mask;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if (w.sum & mask) == mask {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if e.classes().contains(class) && !found(cur) {
                                    return;
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::TagAndClass { mask, expected, local, class } => {
                    let (mask, expected) = (*mask, *expected);
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if (w.sum & mask) == expected {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if (e.name.local == *local
                                    || (cx.html_doc && e.name.ns == ns!(svg) && e.name.local.eq_ignore_ascii_case(local)))
                                    && e.classes().contains(class)
                                    && !found(cur)
                                {
                                    return;
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::TagAndAttrEq { mask, expected, local, attr_name, attr_val } => {
                    let (mask, expected) = (*mask, *expected);
                    let want_val = &**attr_val;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if (w.sum & mask) == expected {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                let tag_ok = match local {
                                    Some(l) => {
                                        e.name.local == *l
                                            || (cx.html_doc
                                                && e.name.ns == ns!(svg)
                                                && e.name.local.eq_ignore_ascii_case(l))
                                    }
                                    None => true,
                                };
                                if tag_ok
                                    && e.attrs.iter().any(|a| {
                                        a.name.local == *attr_name && a.name.ns == ns!() && &*a.value == want_val
                                    })
                                    && !found(cur)
                                {
                                    return;
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::ChildTwo { subj_mask, subj_exp, parent_mask, parent_exp } => {
                    let (subj_mask, subj_exp) = (*subj_mask, *subj_exp);
                    let (parent_mask, parent_exp) = (*parent_mask, *parent_exp);
                    let subj = &list.selectors[0].compounds[0];
                    let parent_c = &list.selectors[0].compounds[1];
                    let mut last_parent = NIL;
                    let mut last_parent_ok = false;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if (w.sum & subj_mask) == subj_exp {
                            let p = w.parent;
                            if p != NIL {
                                let parent_ok = if p == last_parent {
                                    last_parent_ok
                                } else {
                                    let pw = walk[p as usize];
                                    let ok = (pw.sum & parent_mask) == parent_exp
                                        && matches!(&self.n(p).kind, NodeKind::Element(pe) if cx.compound(parent_c, p, pe));
                                    last_parent = p;
                                    last_parent_ok = ok;
                                    ok
                                };
                                if parent_ok {
                                    if let NodeKind::Element(se) = &self.n(cur).kind {
                                        if cx.compound(subj, cur, se) && !found(cur) {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::DescendantTwo { subj_mask, subj_exp, anc_mask, anc_exp } => {
                    let (subj_mask, subj_exp) = (*subj_mask, *subj_exp);
                    let (anc_mask, anc_exp) = (*anc_mask, *anc_exp);
                    let subj = &list.selectors[0].compounds[0];
                    let anc = &list.selectors[0].compounds[1];
                    // Check once whether `start` or any element ancestor of `start` already satisfies `anc`.
                    let mut anc_above = false;
                    let mut p = start;
                    while p != NIL {
                        let pw = walk[p as usize];
                        if pw.sum == 0 {
                            break;
                        }
                        if (pw.sum & anc_mask) == anc_exp {
                            if let NodeKind::Element(e) = &self.n(p).kind {
                                if cx.compound(anc, p, e) {
                                    anc_above = true;
                                    break;
                                }
                            }
                        }
                        p = pw.parent;
                    }
                    if anc_above {
                        while cur != NIL {
                            let w = walk[cur as usize];
                            if (w.sum & subj_mask) == subj_exp {
                                if let NodeKind::Element(e) = &self.n(cur).kind {
                                    if cx.compound(subj, cur, e) && !found(cur) {
                                        return;
                                    }
                                }
                            }
                            cur = next_in_walk(walk, cur, w, start);
                        }
                        return;
                    }
                    // Top-down descendant walk: when `anc` matches at `cur`, scan `cur`'s
                    // subtree in a tight inner loop for `subj` and jump straight past `cur`'s
                    // subtree, avoiding per-node `anc_root` tracking on the outer walk.
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if w.first_child != NIL && (w.sum & anc_mask) == anc_exp {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if cx.compound(anc, cur, e) {
                                    let mut sub = w.first_child;
                                    while sub != NIL {
                                        let sw = walk[sub as usize];
                                        if (sw.sum & subj_mask) == subj_exp {
                                            if let NodeKind::Element(se) = &self.n(sub).kind {
                                                if cx.compound(subj, sub, se) && !found(sub) {
                                                    return;
                                                }
                                            }
                                        }
                                        sub = next_in_walk(walk, sub, sw, cur);
                                    }
                                    cur = next_after_subtree(walk, cur, w, start);
                                    continue;
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::SingleGeneral { mask, expected, quick } => {
                    let (mask, expected, quick) = (*mask, *expected, *quick);
                    let sel = &list.selectors[0];
                    if sel.compounds.len() == 1 {
                        let subj = &sel.compounds[0];
                        while cur != NIL {
                            let w = walk[cur as usize];
                            if (w.sum & mask) == expected {
                                let quick_ok = match quick {
                                    QuickPseudo::None => true,
                                    QuickPseudo::Empty => w.first_child == NIL || cx.is_empty_element(cur),
                                    QuickPseudo::LastChild => {
                                        w.next == NIL
                                            || (walk[w.next as usize].sum == 0 && !cx.has_next_element_sibling(cur))
                                    }
                                    QuickPseudo::FirstChild => {
                                        self.n(cur).prev == NIL || !cx.has_prev_element_sibling(cur)
                                    }
                                };
                                if quick_ok {
                                    if let NodeKind::Element(e) = &self.n(cur).kind {
                                        if cx.compound(subj, cur, e) && !found(cur) {
                                            return;
                                        }
                                    }
                                }
                            }
                            cur = next_in_walk(walk, cur, w, start);
                        }
                    } else {
                        while cur != NIL {
                            let w = walk[cur as usize];
                            if (w.sum & mask) == expected {
                                let quick_ok = match quick {
                                    QuickPseudo::None => true,
                                    QuickPseudo::Empty => w.first_child == NIL || cx.is_empty_element(cur),
                                    QuickPseudo::LastChild => {
                                        w.next == NIL
                                            || (walk[w.next as usize].sum == 0 && !cx.has_next_element_sibling(cur))
                                    }
                                    QuickPseudo::FirstChild => {
                                        self.n(cur).prev == NIL || !cx.has_prev_element_sibling(cur)
                                    }
                                };
                                if quick_ok {
                                    let n = self.n(cur);
                                    if let NodeKind::Element(e) = &n.kind {
                                        if cx.complex(sel, cur, n, e) && !found(cur) {
                                            return;
                                        }
                                    }
                                }
                            }
                            cur = next_in_walk(walk, cur, w, start);
                        }
                    }
                    return;
                }
                SingleFast::MultiName { names, len } => {
                    let names = &names[..(*len as usize)];
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if w.sum != 0 && names.contains(&(w.sum & crate::dom::SUM_NAME)) {
                            let n = self.n(cur);
                            if let NodeKind::Element(e) = &n.kind {
                                if cx.matches(list, cur, n, e) && !found(cur) {
                                    return;
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::MultiFilter { filters, len } => {
                    let filters = &filters[..(*len as usize)];
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if w.sum != 0 {
                            for (i, &(m, exp)) in filters.iter().enumerate() {
                                if (w.sum & m) == exp {
                                    let n = self.n(cur);
                                    if let NodeKind::Element(e) = &n.kind {
                                        if cx.complex(&list.selectors[i], cur, n, e) {
                                            if !found(cur) {
                                                return;
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        cur = next_in_walk(walk, cur, w, start);
                    }
                    return;
                }
                SingleFast::None => {}
            }
        }
        while cur != NIL {
            let w = walk[cur as usize];
            if w.sum != 0 && !cx.rejects_all(list, w.sum) {
                let n = self.n(cur);
                if let NodeKind::Element(e) = &n.kind {
                    if cx.matches(list, cur, n, e) && !found(cur) {
                        return;
                    }
                }
            }
            cur = next_in_walk(walk, cur, w, start);
        }
    }

    #[inline(never)]
    fn fast_select_euler(
        &self,
        start: u32,
        list: &FastList,
        cx: &Cx<'_>,
        euler: &EulerWalk,
        found: &mut impl FnMut(u32) -> bool,
    ) {
        let req_all = list.required_all;
        let req_any = list.required_any;
        let pre = euler.pre_order_slots();
        let len = pre.len();
        if len <= 1 || subtree_pruned(euler.entries[pre[0] as usize].subtree_mask, req_all, req_any) {
            return;
        }
        let walk = self.walk_slice();
        let entries = &euler.entries;
        let ecx = cx.with_euler(euler);
        if !ecx.quirks {
            match &list.single_fast {
                SingleFast::TagOnly { sum_name, local } => {
                    let sum_name = *sum_name;
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        if (walk[cur as usize].sum & crate::dom::SUM_NAME) == sum_name {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if (e.name.local == *local
                                    || (ecx.html_doc
                                        && e.name.ns == ns!(svg)
                                        && e.name.local.eq_ignore_ascii_case(local)))
                                    && !found(cur)
                                {
                                    return;
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::ClassOnly { mask, class } => {
                    let mask = *mask;
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        if (walk[cur as usize].sum & mask) == mask {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if e.classes().contains(class) && !found(cur) {
                                    return;
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::TagAndClass { mask, expected, local, class } => {
                    let (mask, expected) = (*mask, *expected);
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        if (walk[cur as usize].sum & mask) == expected {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if (e.name.local == *local
                                    || (ecx.html_doc
                                        && e.name.ns == ns!(svg)
                                        && e.name.local.eq_ignore_ascii_case(local)))
                                    && e.classes().contains(class)
                                    && !found(cur)
                                {
                                    return;
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::TagAndAttrEq { mask, expected, local, attr_name, attr_val } => {
                    let (mask, expected) = (*mask, *expected);
                    let want_val = &**attr_val;
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        if (walk[cur as usize].sum & mask) == expected {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                let tag_ok = match local {
                                    Some(l) => {
                                        e.name.local == *l
                                            || (ecx.html_doc
                                                && e.name.ns == ns!(svg)
                                                && e.name.local.eq_ignore_ascii_case(l))
                                    }
                                    None => true,
                                };
                                if tag_ok
                                    && e.attrs.iter().any(|a| {
                                        a.name.local == *attr_name && a.name.ns == ns!() && &*a.value == want_val
                                    })
                                    && !found(cur)
                                {
                                    return;
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::ChildTwo { subj_mask, subj_exp, parent_mask, parent_exp } => {
                    let (subj_mask, subj_exp) = (*subj_mask, *subj_exp);
                    let (parent_mask, parent_exp) = (*parent_mask, *parent_exp);
                    let subj = &list.selectors[0].compounds[0];
                    let parent_c = &list.selectors[0].compounds[1];
                    let mut last_parent = NIL;
                    let mut last_parent_ok = false;
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let w = walk[cur as usize];
                        if (w.sum & subj_mask) == subj_exp {
                            let p = w.parent;
                            if p != NIL {
                                let parent_ok = if p == last_parent {
                                    last_parent_ok
                                } else {
                                    let pw = walk[p as usize];
                                    let ok = (pw.sum & parent_mask) == parent_exp
                                        && matches!(&self.n(p).kind, NodeKind::Element(pe) if ecx.compound(parent_c, p, pe));
                                    last_parent = p;
                                    last_parent_ok = ok;
                                    ok
                                };
                                if parent_ok {
                                    if let NodeKind::Element(se) = &self.n(cur).kind {
                                        if ecx.compound(subj, cur, se) && !found(cur) {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::DescendantTwo { subj_mask, subj_exp, anc_mask, anc_exp } => {
                    let (subj_mask, subj_exp) = (*subj_mask, *subj_exp);
                    let (anc_mask, anc_exp) = (*anc_mask, *anc_exp);
                    let subj = &list.selectors[0].compounds[0];
                    let anc = &list.selectors[0].compounds[1];
                    let mut anc_above = false;
                    let mut p = start;
                    while p != NIL {
                        let pw = walk[p as usize];
                        if pw.sum == 0 {
                            break;
                        }
                        if (pw.sum & anc_mask) == anc_exp {
                            if let NodeKind::Element(e) = &self.n(p).kind {
                                if ecx.compound(anc, p, e) {
                                    anc_above = true;
                                    break;
                                }
                            }
                        }
                        p = pw.parent;
                    }
                    let mut anc_exit = if anc_above { len } else { 0 };
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let sum = walk[cur as usize].sum;
                        if pos >= anc_exit {
                            if entry.exit > entry.enter + 1 && (sum & anc_mask) == anc_exp {
                                if let NodeKind::Element(e) = &self.n(cur).kind {
                                    if ecx.compound(anc, cur, e) {
                                        anc_exit = entry.exit as usize;
                                    }
                                }
                            }
                        } else if (sum & subj_mask) == subj_exp {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if ecx.compound(subj, cur, e) && !found(cur) {
                                    return;
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::SingleGeneral { mask, expected, quick } => {
                    let (mask, expected, quick) = (*mask, *expected, *quick);
                    let sel = &list.selectors[0];
                    let is_single_compound = sel.compounds.len() == 1;
                    let subj = &sel.compounds[0];
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let w = walk[cur as usize];
                        if (w.sum & mask) == expected {
                            let quick_ok = match quick {
                                QuickPseudo::None => true,
                                QuickPseudo::Empty => {
                                    entry.exit == entry.enter + 1
                                        || ((entry.subtree_mask & subtree_bits::HAS_TEXT) == 0
                                            && ecx.is_empty_element(cur))
                                }
                                QuickPseudo::LastChild => {
                                    w.next == NIL
                                        || (walk[w.next as usize].sum == 0 && !ecx.has_next_element_sibling(cur))
                                }
                                QuickPseudo::FirstChild => {
                                    self.n(cur).prev == NIL || !ecx.has_prev_element_sibling(cur)
                                }
                            };
                            if quick_ok {
                                if is_single_compound {
                                    if let NodeKind::Element(e) = &self.n(cur).kind {
                                        if ecx.compound(subj, cur, e) && !found(cur) {
                                            return;
                                        }
                                    }
                                } else {
                                    let n = self.n(cur);
                                    if let NodeKind::Element(e) = &n.kind {
                                        if ecx.complex(sel, cur, n, e) && !found(cur) {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::MultiName { names, len: nlen } => {
                    let names = &names[..(*nlen as usize)];
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let sum = walk[cur as usize].sum;
                        if sum != 0 && names.contains(&(sum & crate::dom::SUM_NAME)) {
                            let n = self.n(cur);
                            if let NodeKind::Element(e) = &n.kind {
                                if ecx.matches(list, cur, n, e) && !found(cur) {
                                    return;
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::MultiFilter { filters, len: flen } => {
                    let filters = &filters[..(*flen as usize)];
                    let mut pos = 1usize;
                    while pos < len {
                        let cur = pre[pos];
                        let entry = entries[cur as usize];
                        if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let sum = walk[cur as usize].sum;
                        if sum != 0 {
                            for (i, &(m, exp)) in filters.iter().enumerate() {
                                if (sum & m) == exp {
                                    let n = self.n(cur);
                                    if let NodeKind::Element(e) = &n.kind {
                                        if ecx.complex(&list.selectors[i], cur, n, e) {
                                            if !found(cur) {
                                                return;
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        pos += 1;
                    }
                    return;
                }
                SingleFast::None => {}
            }
        }
        let mut pos = 1usize;
        while pos < len {
            let cur = pre[pos];
            let entry = entries[cur as usize];
            if subtree_pruned(entry.subtree_mask, req_all, req_any) {
                pos = entry.exit as usize;
                continue;
            }
            let w = walk[cur as usize];
            if w.sum != 0 && !ecx.rejects_all(list, w.sum) {
                let n = self.n(cur);
                if let NodeKind::Element(e) = &n.kind {
                    if ecx.matches(list, cur, n, e) && !found(cur) {
                        return;
                    }
                }
            }
            pos += 1;
        }
    }
}

/// First node in pre-order *after* `cur`'s entire subtree within `start`.
#[inline(always)]
fn next_after_subtree(walk: &[crate::dom::Walk], cur: u32, w: crate::dom::Walk, start: u32) -> u32 {
    let mut c = cur;
    let mut cw = w;
    loop {
        if c == start {
            return NIL;
        }
        if cw.next != NIL {
            return cw.next;
        }
        c = cw.parent;
        if c == NIL {
            return NIL;
        }
        cw = walk[c as usize];
    }
}

/// Pre-order successor of `cur` within `start`, reading only the dense 16-byte `Walk` slice.
#[inline(always)]
pub(crate) fn next_in_walk(walk: &[crate::dom::Walk], cur: u32, w: crate::dom::Walk, start: u32) -> u32 {
    if w.first_child != NIL {
        return w.first_child;
    }
    let mut c = cur;
    let mut cw = w;
    loop {
        if c == start {
            return NIL;
        }
        if cw.next != NIL {
            return cw.next;
        }
        c = cw.parent;
        if c == NIL {
            return NIL;
        }
        cw = walk[c as usize];
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::dom::Dom;
    use crate::parse::{parse_document, DomRef};
    use crate::select::{parse_query, parse_selectors};

    #[test]
    fn fast_list_new_pseudos_match_reference_cold_and_warm_euler() {
        let html = concat!(
            "<!doctype html><html><body>",
            "<div id='box'>",
            "  <p class='a' data-k='3'>1</p>",
            "  <span class='b'>2</span>",
            "  <p class='a' data-k='2'>3</p>",
            "  <div class='inner item' data-k='3'><p class='a'>4</p><span>S1</span><button>Go</button></div>",
            "  <p class='a'>5</p>",
            "</div>",
            "<table><tbody>",
            "  <tr class='r'><td>A</td><td><button>B1</button></td></tr>",
            "  <tr class='r'><td>C</td><td><a href='#'>L1</a></td></tr>",
            "  <tr class='r'><td></td><td><input type='checkbox' checked></td></tr>",
            "</tbody></table>",
            "</body></html>"
        );
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://test/", html);
        let dom = dom_ref.borrow();
        let box_el = dom.get_element_by_id(doc, "box").unwrap().unwrap();

        let selectors = [
            ":root",
            ":scope > p",
            ":scope.missing > p",
            ":scope > div > p",
            "p[data-k=\"3\"]",
            "[data-k=\"3\"]",
            ".item[data-k=\"3\"] span",
            "div div",
            "p:nth-child(2n of .a)",
            "p:nth-last-child(2n of .a)",
            "p:not(.inner > p)",
            ":is(div > p, tbody > tr)",
            ":where(table > tbody > tr)",
            "tr:has(button)",
            "tr:has(> td)",
            "tr:nth-child(2n) td",
            "td:empty",
            "tr:first-child",
            "tr:last-child",
        ];

        for pass in 0..2 {
            if pass == 1 {
                let _ = dom.euler_walk(doc).unwrap();
            }
            for sel in selectors {
                let q = parse_query(sel).unwrap();
                assert!(q.is_compiled(), "expected FastList for `{sel}`");
                let lp = parse_selectors(sel).unwrap();
                for root in [doc, box_el] {
                    let got = dom.query_all(root, &q).unwrap();
                    let want = dom.query_selector_all(root, &lp).unwrap();
                    assert_eq!(got, want, "mismatch for `{sel}` (pass={pass}, root={root:?})");
                }
            }
        }
    }

    #[test]
    fn sibling_combinator_with_id_anchor_finds_siblings() {
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(
            &dom_ref,
            "http://test/",
            r#"<!doctype html><html><body>
                <div id="adj"></div><div id="hit1" class="c"></div><span id="s"></span><div id="hit2"></div>
            </body></html>"#,
        );
        let dom = dom_ref.borrow();
        let hit1 = dom.get_element_by_id(doc, "hit1").unwrap().unwrap();
        let hit2 = dom.get_element_by_id(doc, "hit2").unwrap().unwrap();
        for pass in 0..2 {
            if pass == 1 {
                let _ = dom.euler_walk(doc).unwrap();
            }
            assert_eq!(dom.query_all(doc, &parse_query("#adj + div").unwrap()).unwrap(), vec![hit1]);
            assert_eq!(dom.query_all(doc, &parse_query("#adj + .c").unwrap()).unwrap(), vec![hit1]);
            assert_eq!(dom.query_all(doc, &parse_query("#adj ~ div").unwrap()).unwrap(), vec![hit1, hit2]);
        }
    }

    #[test]
    fn euler_after_attr_drops_stale_walk_without_oob_panic() {
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://test/", r#"<!doctype html><html><body><div id="a"></div></body></html>"#);
        let a = {
            let dom = dom_ref.borrow();
            // Build and cache EulerWalk when the DOM has a small number of slots.
            let _ = dom.euler_walk(doc).unwrap();
            dom.get_element_by_id(doc, "a").unwrap().unwrap()
        };
        {
            let mut dom = dom_ref.borrow_mut();
            let body = dom.body(doc).unwrap().unwrap();
            // Allocate many new nodes so the new parent slot exceeds the stale EulerWalk::entries len.
            let mut new_parent = body;
            for _ in 0..64 {
                new_parent = dom.create_element(doc, "div").unwrap();
                dom.append_child(body, new_parent).unwrap();
            }
            // Reparent low-slot `a` under the high-slot `new_parent`, then edit an attribute on `a`.
            dom.append_child(new_parent, a).unwrap();
            dom.set_attribute(a, "aria-label", "updated").unwrap();
            assert!(dom.euler_cache.borrow().is_none(), "stale EulerWalk should be dropped on attr edit");
        }
    }
}
