//! Blink's `SelectorQuery` fast paths for the DOM's selector APIs. A selector
//! list made only of type, universal, id, class and attribute tests joined by
//! descendant and child combinators is compiled once, when its text is parsed,
//! into tests on what elements already store (name atoms, the parsed `id` and
//! `class` atoms). `matches`, `closest` and `querySelector(All)` run it with
//! one small context per call instead of the `selectors` machinery (a matching
//! context, selector caches and trait dispatch per element), and a query
//! whose selector names an id walks only the subtree that can match.

use markup5ever::{local_name, ns, LocalName};
use selectors::attr::{AttrSelectorOperator, CaseSensitivity, ParsedCaseSensitivity};
use selectors::parser::{Combinator, Component, SelectorImpl, SelectorList};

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
    pub(crate) tree_version: u64,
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

        EulerWalk { root, tree_version: dom.tree_version(), entries, pre_order }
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
fn compute_node_mask(node: &Node) -> u64 {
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
                    local_name!("button") | local_name!("input") | local_name!("select") | local_name!("textarea") => {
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
    /// Returns a borrowed reference to the cached [`EulerWalk`] rooted at `root`,
    /// building it lazily in O(N) if absent or stale (`tree_version` changed).
    pub fn euler_walk(&self, root: NodeId) -> DomResult<std::cell::Ref<'_, EulerWalk>> {
        let r = self.check(root)?;
        let tv = self.tree_version();
        let needs_build = {
            let guard = self.euler_cache.borrow();
            !matches!(&*guard, Some(w) if w.root == r && w.tree_version == tv)
        };
        if needs_build {
            let built = EulerWalk::build(self, r);
            *self.euler_cache.borrow_mut() = Some(built);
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

/// The simple selectors of one compound selector, all of which must hold.
#[derive(Default)]
struct Compound {
    local: Option<Name>,
    id: Option<Atom>,
    classes: Box<[Atom]>,
    attrs: Box<[AttrTest]>,
    /// The combinator to the compound on the left: the parent must match it
    /// (`>`), or an ancestor (descendant).
    child: bool,
    /// What the type and class tests need of an element's summary
    /// (`crate::dom::summary`): the name's hash (a name compared as written
    /// in some elements and lowercased in others has none) and the bits of
    /// its classes.
    sum_name: Option<u32>,
    sum_classes: u32,
}

impl Compound {
    fn seal(&mut self) {
        self.sum_name = self.local.as_ref().filter(|n| !n.mixed_case).map(|n| crate::dom::name_hash(&n.lower));
        self.sum_classes = self.classes.iter().fold(0, |m, c| m | crate::dom::class_bit(c));
    }
}

/// One complex selector: its compounds from the subject leftwards.
struct Complex {
    compounds: Box<[Compound]>,
}

/// Specialized fast dispatch for single-selector `FastList`s (the 99% `querySelectorAll` case),
/// avoiding slice loops, `Option` checks, and `quirks` branches inside the per-node walk loop.
enum SingleFast {
    None,
    /// Single selector, single compound, pure non-mixed-case tag (e.g. `div`, `li`).
    TagOnly { sum_name: u32, local: LocalName },
    /// Single selector, single compound, pure single class (e.g. `.item`).
    ClassOnly { sum_class: u32, class: Atom },
    /// Single selector, single compound, non-mixed-case tag + single class (e.g. `div.item`).
    TagAndClass { sum_name: u32, sum_class: u32, local: LocalName, class: Atom },
    /// Single selector, two compounds joined by a descendant combinator (`A B`),
    /// e.g. `.item[data-k="3"] span`: matched top-down without per-subject ancestor walks.
    DescendantTwo {
        subj_sum_name: u32,
        subj_sum_classes: u32,
        anc_sum_name: u32,
        anc_sum_classes: u32,
    },
    /// Any other single selector: subject summary hoisted into registers.
    SingleGeneral { sum_name: u32, sum_classes: u32 },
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
    /// Specialized fast path for single-selector lists in non-quirks mode.
    single_fast: SingleFast,
    /// Intersection of `subtree_bits::*` guaranteed to be set on any matching element
    /// (used for O(1) subtree skipping when an `EulerWalk` is already warm).
    required_mask: u64,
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
                "button" | "input" | "select" | "textarea" => {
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
    m
}

/// Compiles `list` when every selector in it is of the supported form.
pub(crate) fn compile<I: Source>(list: &SelectorList<I>) -> Option<FastList> {
    let mut selectors = Vec::with_capacity(list.len());
    let mut needs_doc = false;
    for sel in list.slice() {
        let mut compounds = Vec::new();
        let mut cur = Compound::default();
        let (mut classes, mut attrs) = (Vec::new(), Vec::new());
        for c in sel.iter_raw_match_order() {
            match c {
                Component::LocalName(n) => {
                    let name = Name::new(I::local(&n.name), I::local(&n.lower_name));
                    needs_doc |= name.mixed_case;
                    if cur.local.replace(name).is_some() {
                        return None;
                    }
                }
                Component::ExplicitUniversalType => {}
                Component::ID(id) => {
                    needs_doc = true;
                    if cur.id.replace(I::ident(id).clone()).is_some() {
                        return None;
                    }
                }
                Component::Class(class) => {
                    needs_doc = true;
                    classes.push(I::ident(class).clone());
                }
                Component::AttributeInNoNamespaceExists { local_name, local_name_lower } => {
                    let name = Name::new(I::local(local_name), I::local(local_name_lower));
                    needs_doc |= name.mixed_case;
                    attrs.push(AttrTest::Exists(name));
                }
                Component::AttributeInNoNamespace { local_name, operator, value, case_sensitivity } => {
                    needs_doc |=
                        *case_sensitivity == ParsedCaseSensitivity::AsciiCaseInsensitiveIfInHtmlElementInHtmlDocument;
                    attrs.push(AttrTest::Value {
                        name: I::local(local_name).clone(),
                        op: *operator,
                        value: I::value(value).into(),
                        case: *case_sensitivity,
                    });
                }
                Component::Combinator(comb @ (Combinator::Child | Combinator::Descendant)) => {
                    cur.child = *comb == Combinator::Child;
                    cur.classes = std::mem::take(&mut classes).into();
                    cur.attrs = std::mem::take(&mut attrs).into();
                    cur.seal();
                    compounds.push(std::mem::take(&mut cur));
                }
                _ => return None,
            }
        }
        cur.classes = classes.into();
        cur.attrs = attrs.into();
        cur.seal();
        compounds.push(cur);
        selectors.push(Complex { compounds: compounds.into() });
    }
    let anchor = match &selectors[..] {
        [one] => one.compounds.iter().enumerate().find_map(|(k, c)| Some((c.id.clone()?, k == 0))),
        _ => None,
    };
    let single_fast = match &selectors[..] {
        [one] => match &one.compounds[..] {
            [subj] if subj.id.is_none() && subj.attrs.is_empty() => {
                match (&subj.local, &*subj.classes) {
                    (Some(n), []) if !n.mixed_case => {
                        SingleFast::TagOnly { sum_name: subj.sum_name.unwrap_or(0), local: n.lower.clone() }
                    }
                    (None, [cls]) => {
                        SingleFast::ClassOnly { sum_class: subj.sum_classes, class: cls.clone() }
                    }
                    (Some(n), [cls]) if !n.mixed_case => SingleFast::TagAndClass {
                        sum_name: subj.sum_name.unwrap_or(0),
                        sum_class: subj.sum_classes,
                        local: n.lower.clone(),
                        class: cls.clone(),
                    },
                    _ => SingleFast::SingleGeneral {
                        sum_name: subj.sum_name.unwrap_or(0),
                        sum_classes: subj.sum_classes,
                    },
                }
            }
            [subj, anc] if !subj.child => SingleFast::DescendantTwo {
                subj_sum_name: subj.sum_name.unwrap_or(0),
                subj_sum_classes: subj.sum_classes,
                anc_sum_name: anc.sum_name.unwrap_or(0),
                anc_sum_classes: anc.sum_classes,
            },
            [subj, ..] => SingleFast::SingleGeneral {
                sum_name: subj.sum_name.unwrap_or(0),
                sum_classes: subj.sum_classes,
            },
            [] => SingleFast::None,
        },
        _ => SingleFast::None,
    };
    // Intersection of required masks across all selectors in the list (excluding the universal HAS_ELEMENT bit).
    let mut required_mask = u64::MAX;
    for sel in &selectors {
        let mut sel_mask = 0u64;
        if let Some(subj) = sel.compounds.first() {
            sel_mask = compound_required_mask(subj);
        }
        required_mask &= sel_mask;
    }
    if selectors.is_empty() {
        required_mask = 0;
    } else {
        required_mask &= !subtree_bits::HAS_ELEMENT;
    }
    Some(FastList { selectors: selectors.into(), needs_doc, anchor, single_fast, required_mask })
}

/// What one call's tests need from the document, read once.
#[derive(Clone, Copy)]
pub(crate) struct Cx<'a> {
    dom: &'a Dom,
    /// Ids and classes compare ASCII case-insensitively.
    quirks: bool,
    /// An HTML document: its HTML elements compare names in lowercase.
    html_doc: bool,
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
    pub(crate) fn new(dom: &'a Dom, list: &FastList, doc: u32) -> Cx<'a> {
        if !list.needs_doc {
            return Cx { dom, quirks: false, html_doc: false };
        }
        match &dom.n(doc).kind {
            NodeKind::Document(d) => {
                Cx { dom, quirks: d.quirks == QuirksMode::Quirks, html_doc: d.kind == DocumentKind::Html }
            }
            _ => Cx { dom, quirks: false, html_doc: false },
        }
    }

    /// Whether element node `n` (its data `e`) matches a selector of `list`.
    #[inline]
    pub(crate) fn matches(&self, list: &FastList, n: &Node, e: &ElementData) -> bool {
        list.selectors.iter().any(|sel| self.complex(sel, n, e))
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
        // Quirks mode compares classes ASCII case-insensitively.
        !self.quirks && sum & c.sum_classes != c.sum_classes
    }

    #[inline]
    fn complex(&self, sel: &Complex, n: &Node, e: &ElementData) -> bool {
        let Some((subject, rest)) = sel.compounds.split_first() else { return false };
        self.compound(subject, e) && (rest.is_empty() || self.ancestors(subject.child, rest, n) == Res::Matched)
    }

    /// `rest[0]` (and what follows it) against the parent of `node` (`child`)
    /// or its ancestors, nearest first. A shadow root or document ends the
    /// walk: these selectors have no `:host`. The walk reads the dense walk
    /// array (`crate::dom::Walk`), and an ancestor's data only when its
    /// summary does not rule out `rest[0]`.
    fn ancestors(&self, child: bool, rest: &[Compound], node: &Node) -> Res {
        let (c, more) = rest.split_first().expect("a compound");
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
                let node = self.dom.n(parent);
                let NodeKind::Element(e) = &node.kind else { return Res::Global };
                if self.compound(c, e) {
                    let r = if more.is_empty() { Res::Matched } else { self.ancestors(c.child, more, node) };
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

    /// The tests of `c` on `e`: inline, so a universal compound reads
    /// nothing of the element and a type test is one atom compare.
    #[inline(always)]
    fn compound(&self, c: &Compound, e: &ElementData) -> bool {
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
        c.attrs.is_empty() || self.attrs(c, e)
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
    pub(crate) fn fast_matches(&self, n: &Node, list: &FastList) -> Option<bool> {
        let NodeKind::Element(e) = &n.kind else { return None };
        Some(Cx::new(self, list, n.owner_doc).matches(list, n, e))
    }

    /// `Element.closest` for a compiled list on node `el` (`n`).
    pub(crate) fn fast_closest(&self, el: u32, n: &Node, list: &FastList) -> Option<u32> {
        let cx = Cx::new(self, list, n.owner_doc);
        let mut cur = el;
        let mut node = n;
        while let NodeKind::Element(e) = &node.kind {
            if cx.matches(list, node, e) {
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
        let cx = Cx::new(self, list, self.n(r).owner_doc);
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
                            if cx.matches(list, n, data) {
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
        // If an `EulerWalk` is already warm for `start` at the current `tree_version` and
        // `list.required_mask` can prune subtrees, skip entire non-matching subtrees in O(1).
        if list.required_mask != 0 {
            let tv = self.tree_version();
            let euler_guard = self.euler_cache.borrow();
            if let Some(euler) = euler_guard.as_ref().filter(|w| w.root == start && w.tree_version == tv) {
                let req = list.required_mask;
                let pre = euler.pre_order_slots();
                let len = pre.len();
                if len <= 1 || (euler.entries[pre[0] as usize].subtree_mask & req) == 0 {
                    return;
                }
                let walk = self.walk_slice();
                let mut pos = 1usize;
                while pos < len {
                    let cur = pre[pos];
                    let entry = euler.entries[cur as usize];
                    if (entry.subtree_mask & req) == 0 {
                        pos = entry.exit as usize;
                        continue;
                    }
                    let w = walk[cur as usize];
                    if w.sum != 0 && !cx.rejects_all(list, w.sum) {
                        let n = self.n(cur);
                        if let NodeKind::Element(e) = &n.kind {
                            if cx.matches(list, n, e) && !found(cur) {
                                return;
                            }
                        }
                    }
                    pos += 1;
                }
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
                SingleFast::ClassOnly { sum_class, class } => {
                    let sum_class = *sum_class;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if w.sum != 0 && (w.sum & sum_class) == sum_class {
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
                SingleFast::TagAndClass { sum_name, sum_class, local, class } => {
                    let sum_name = *sum_name;
                    let sum_class = *sum_class;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if (w.sum & crate::dom::SUM_NAME) == sum_name && (w.sum & sum_class) == sum_class {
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
                SingleFast::DescendantTwo { subj_sum_name, subj_sum_classes, anc_sum_name, anc_sum_classes } => {
                    let subj_sum_name = *subj_sum_name;
                    let subj_sum_classes = *subj_sum_classes;
                    let anc_sum_name = *anc_sum_name;
                    let anc_sum_classes = *anc_sum_classes;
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
                        if (anc_sum_name == 0 || (pw.sum & crate::dom::SUM_NAME) == anc_sum_name)
                            && (pw.sum & anc_sum_classes) == anc_sum_classes
                        {
                            if let NodeKind::Element(e) = &self.n(p).kind {
                                if cx.compound(anc, e) {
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
                            if w.sum != 0
                                && (subj_sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == subj_sum_name)
                                && (w.sum & subj_sum_classes) == subj_sum_classes
                            {
                                if let NodeKind::Element(e) = &self.n(cur).kind {
                                    if cx.compound(subj, e) && !found(cur) {
                                        return;
                                    }
                                }
                            }
                            cur = next_in_walk(walk, cur, w, start);
                        }
                        return;
                    }
                    // Top-down descendant tracking: `anc_root` is the outermost
                    // matching `anc` element containing `cur` (NIL when outside).
                    let mut anc_root = NIL;
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if anc_root == NIL {
                            if w.first_child != NIL
                                && w.sum != 0
                                && (anc_sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == anc_sum_name)
                                && (w.sum & anc_sum_classes) == anc_sum_classes
                            {
                                if let NodeKind::Element(e) = &self.n(cur).kind {
                                    if cx.compound(anc, e) {
                                        anc_root = cur;
                                    }
                                }
                            }
                        } else if w.sum != 0
                            && (subj_sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == subj_sum_name)
                            && (w.sum & subj_sum_classes) == subj_sum_classes
                        {
                            if let NodeKind::Element(e) = &self.n(cur).kind {
                                if cx.compound(subj, e) && !found(cur) {
                                    return;
                                }
                            }
                        }
                        cur = next_in_walk_track(walk, cur, w, start, &mut anc_root);
                    }
                    return;
                }
                SingleFast::SingleGeneral { sum_name, sum_classes } => {
                    let sum_name = *sum_name;
                    let sum_classes = *sum_classes;
                    let sel = &list.selectors[0];
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if w.sum != 0
                            && (sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == sum_name)
                            && (w.sum & sum_classes) == sum_classes
                        {
                            let n = self.n(cur);
                            if let NodeKind::Element(e) = &n.kind {
                                if cx.complex(sel, n, e) && !found(cur) {
                                    return;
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
                    if cx.matches(list, n, e) && !found(cur) {
                        return;
                    }
                }
            }
            cur = next_in_walk(walk, cur, w, start);
        }
    }
}

/// Pre-order successor of `cur` within `start`, clearing `anc_root` when ascending out of it.
#[inline(always)]
fn next_in_walk_track(
    walk: &[crate::dom::Walk],
    cur: u32,
    w: crate::dom::Walk,
    start: u32,
    anc_root: &mut u32,
) -> u32 {
    if w.first_child != NIL {
        return w.first_child;
    }
    let mut c = cur;
    let mut cw = w;
    loop {
        if c == *anc_root {
            *anc_root = NIL;
        }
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
fn next_in_walk(walk: &[crate::dom::Walk], cur: u32, w: crate::dom::Walk, start: u32) -> u32 {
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
