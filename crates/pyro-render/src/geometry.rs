//! Element boxes for layout queries (`getBoundingClientRect` and friends),
//! read from a Blitz document the way Chromium reports them. What Blitz lays
//! out and what Chromium reports differ in four places, adjusted here:
//!
//! - Boxes are the unrounded (fractional) layout; painting uses the rounded one.
//! - Table rows and row groups have no box in Blitz (cells sit in the table's
//!   grid): theirs is the union of their cells' (rows').
//! - Inline elements have no box either (their content is in the inline
//!   root's text layout): theirs is the union of their fragments.
//! - Collapsed table borders are gutters between borderless cells in Blitz
//!   (the first cell's widest borders; row borders are left out). Chromium's
//!   cells take half of each collapsed border, the row's included.
//!
//! Boxes are computed per element on request from the document as it is:
//! nothing is memoized between queries. An element's transform walks its
//! containing-block chain (O(depth)), and layout-tree membership reads the
//! list owner Blitz records on each node as it writes the layout child lists
//! (`Node::layout_child_of`).

use stylo_taffy::CopyStyleGetters;

use blitz_dom::{BaseDocument, NodeId};
use kurbo::{Affine, Rect};
use rustc_hash::FxHashMap;
use style::values::specified::box_::DisplayInside;

/// One element's boxes, CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutBox {
    /// Border box, document coordinates (viewport coordinates inside a
    /// `position: fixed` box, at window scroll 0).
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Padding box size less scrollbars.
    pub client_width: f64,
    pub client_height: f64,
    pub scroll_width: f64,
    pub scroll_height: f64,
    /// Whether it scrolls from the end of the horizontal and the vertical axis (its scroll
    /// origin there: `direction: rtl`, `row-reverse`, `column-reverse`, `wrap-reverse`), to
    /// negative offsets.
    pub scroll_reversed: [bool; 2],
    /// Inside (or itself) a `position: fixed` box.
    pub fixed: bool,
    /// Border and padding widths: top, right, bottom, left.
    pub border: [f64; 4],
    pub padding: [f64; 4],
    pub position: BoxPosition,
    /// pyro: discarded by a line clamp (it or an ancestor in the clamping box): laid out, not
    /// painted, and not hit (blitz-dom `NodeFlags::HIDDEN_BY_CLAMP`).
    pub hidden: bool,
    /// pyro: the border box's origin with no CSS transform applied (document coordinates, as
    /// `x`/`y`), when a transform on its containing-block chain moves it: `offsetLeft` and
    /// `offsetTop` ignore transforms (CSSOM View; Chromium).
    pub layout_origin: Option<[f64; 2]>,
    /// pyro: a flex or grid container whose items paint with its painter's inline content, its own
    /// box with the block backgrounds (blitz-dom `Node::items_in_phases`): hit testing orders its
    /// items as the painter does.
    pub items_in_phases: bool,
}

/// An element's `position`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoxPosition {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// A `position: sticky` element's inputs (its box is laid out as if static).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StickyBox {
    /// `top`, `right`, `bottom`, `left`: px plus a fraction of the scrollport
    /// (`None`: auto).
    pub insets: [Option<(f64, f64)>; 4],
    /// Its containing block's content box (the table's for table parts),
    /// document coordinates: the box never leaves it.
    pub limit: Option<(f64, f64, f64, f64)>,
    /// The key of its containing block's element, which the sticky boxes holding it move.
    pub cb: Option<u64>,
}

/// A box's layout place in its containing block (CSS px): its location without CSS transforms.
fn layout_placement(doc: &BaseDocument, node: &blitz_dom::Node) -> Affine {
    let location = doc.physical_unrounded_layout(node.id).location;
    // Blitz lays out an SVG `<foreignObject>` as a root (ignoring SVG `x`/`y` and applying CSS
    // margin to `location`); its placement in its `<svg>` container is its SVG `(x, y)` inside
    // any intermediate SVG transforms/viewBoxes.
    let delta = node.anchor_scroll_offset();
    if is_svg_foreign_object(node) {
        let attr_px = |name: &str| {
            node.element_data()
                .and_then(|e| e.attr(blitz_dom::LocalName::from(name)))
                .and_then(|v| v.trim().trim_end_matches("px").parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        let (base_x, base_y) = node.primary_styles().map_or_else(
            || (attr_px("x"), attr_px("y")),
            |s| {
                let svg = s.get_svg();
                (
                    svg.x.to_pixel_length(Default::default()).px() as f64,
                    svg.y.to_pixel_length(Default::default()).px() as f64,
                )
            },
        );
        return doc.foreign_object_svg_transform(node.id)
            * Affine::translate((base_x + delta.x, base_y + delta.y));
    }
    Affine::translate((location.x as f64 + delta.x, location.y as f64 + delta.y))
}

fn own_transform(node: &blitz_dom::Node, scale: f64) -> Affine {
    node.transform().as_deref().copied().map_or(Affine::IDENTITY, |t| {
        let [a, b, c, d, e, f] = t.as_coeffs();
        Affine::new([a, b, c, d, e / scale, f / scale])
    })
}

/// A box's place in its containing block (CSS px): its location, then its CSS transform.
pub(crate) fn placement(doc: &BaseDocument, node: &blitz_dom::Node, scale: f64) -> Affine {
    // Blitz keeps the CSS transform's translation in device px
    // (`Node::set_transform`); this chain is in CSS px.
    layout_placement(doc, node) * own_transform(node, scale)
}

fn is_svg_foreign_object(node: &blitz_dom::Node) -> bool {
    node.element_data().is_some_and(|e| e.name.ns == blitz_dom::ns!(svg) && &*e.name.local == "foreignObject")
}

fn is_laid_out_foreign_object(doc: &BaseDocument, id: NodeId) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    if !is_svg_foreign_object(node) {
        return false;
    }
    let mut cur = node.parent;
    while let Some(pid) = cur {
        let Some(p) = doc.get_node(pid) else { return false };
        if p.element_data().is_some_and(|e| e.name.ns == blitz_dom::ns!(svg) && &*e.name.local == "svg") {
            return doc.svg_foreign_object_nodes(pid).contains(&id);
        }
        cur = p.parent;
    }
    false
}

/// pyro: the move into its column of the box `chain[0]` in a multi-column container's strip:
/// `chain` is its containing-block chain, leaf first, up to the container's child (blitz-dom
/// `layout::multicol`).
fn column_shift(
    doc: &BaseDocument,
    columns: &blitz_dom::ColumnFragments,
    axes: Affine,
    chain: &[&blitz_dom::Node],
    scale: f64,
) -> Affine {
    let last = chain.len() - 1;
    // The box's origin in the container's strip, through the columns of any multi-column
    // container nested between them (where those show it: their rows lie in this strip).
    let mut origin = kurbo::Point::ZERO;
    for j in 0..last {
        origin = placement(doc, chain[j], scale) * origin;
        let parent = chain[j + 1];
        if let Some((nested, n_axes)) = parent.columns_with_axes() {
            let (x, y) = nested.shift_at((n_axes.inverse() * origin).y as f32);
            let delta = (n_axes * kurbo::Point::new(x as f64, y as f64)) - (n_axes * kurbo::Point::ZERO);
            origin += delta;
        }
        let scroll = parent.scroll_offset();
        origin -= kurbo::Vec2::new(scroll.x, scroll.y);
    }
    let origin = placement(doc, chain[last], scale) * origin;
    let (x, y) = columns.shift_at((axes.inverse() * origin).y as f32);
    let delta = (axes * kurbo::Point::new(x as f64, y as f64)) - (axes * kurbo::Point::ZERO);
    Affine::translate(delta)
}

/// pyro: for inline root `root_id` in a multi-column container (or being one), the move
/// (document CSS px) of its line at position `top` (its own coordinates) into the column
/// that shows it, past the one [`Geometry::transform`] gives the root (by the root's top). `None`
/// when no multi-column container shows the root.
pub(crate) fn line_column_shift(doc: &BaseDocument, root_id: NodeId) -> Option<impl Fn(kurbo::Point) -> Affine + '_> {
    if !doc.has_multicol() {
        return None;
    }
    let scale = doc.viewport().scale_f64();
    let root = doc.get_node(root_id)?;
    // The root's box to the strip of the container that shows it.
    let (columns, axes, to_strip, is_self) = match root.columns_with_axes() {
        Some((columns, axes)) => (columns, axes, Affine::IDENTITY, true),
        None => {
            let mut chain = vec![root];
            loop {
                let cb = doc.get_node(chain.last()?.containing_block()?)?;
                if let Some((columns, axes)) = cb.columns_with_axes() {
                    let last = chain.len() - 1;
                    let mut t = placement(doc, chain[last], scale);
                    for j in (0..last).rev() {
                        let scroll = chain[j + 1].scroll_offset();
                        t = t * Affine::translate((-scroll.x, -scroll.y)) * placement(doc, chain[j], scale);
                    }
                    break (columns, axes, t, false);
                }
                chain.push(cb);
            }
        }
    };
    let inv_axes = axes.inverse();
    let base = if is_self {
        if sideways_lr(doc, root_id) {
            let l = doc.physical_unrounded_layout(root_id);
            let col_w = columns.fragments.first().map_or(0.0, |f| f.width);
            let content_h = l.size.height - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom;
            ((content_h - col_w).max(0.0), 0.0)
        } else {
            (0.0, 0.0)
        }
    } else {
        columns.shift_at((inv_axes * to_strip * kurbo::Point::ZERO).y as f32)
    };
    Some(move |top: kurbo::Point| {
        let (x, y) = columns.shift_at((inv_axes * to_strip * top).y as f32);
        let delta = (axes * kurbo::Point::new((x - base.0) as f64, (y - base.1) as f64)) - (axes * kurbo::Point::ZERO);
        Affine::translate(delta)
    })
}

fn box_position(node: &blitz_dom::Node) -> BoxPosition {
    use style::computed_values::position::T;
    match node.primary_styles().map(|s| s.clone_position()) {
        Some(T::Relative) => BoxPosition::Relative,
        Some(T::Absolute) => BoxPosition::Absolute,
        Some(T::Fixed) => BoxPosition::Fixed,
        Some(T::Sticky) => BoxPosition::Sticky,
        _ => BoxPosition::Static,
    }
}

impl LayoutBox {
    fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.x + self.width, self.y + self.height)
    }

    fn from_rect(r: Rect, fixed: bool) -> LayoutBox {
        LayoutBox {
            x: r.x0,
            y: r.y0,
            width: r.width(),
            height: r.height(),
            client_width: r.width(),
            client_height: r.height(),
            scroll_width: r.width(),
            scroll_height: r.height(),
            fixed,
            ..LayoutBox::default()
        }
    }
}

/// Layout queries of one persistent document. Every query reads the document; the only state
/// is [`InlineCache`], which is keyed by the document's geometry generation.
#[derive(Clone, Copy)]
struct TransformSlot {
    epoch: u32,
    id: NodeId,
    /// `(transform, fixed, projective, has_transform)`
    value: (Affine, bool, bool, bool),
}

impl Default for TransformSlot {
    fn default() -> Self {
        Self { epoch: 0, id: NodeId::default(), value: (Affine::IDENTITY, false, false, false) }
    }
}

#[derive(Clone, Copy, Default)]
struct AncestorFlagSlot {
    epoch: u32,
    id: NodeId,
    /// bit 0: canvas_fallback known, bit 1: canvas_fallback value
    /// bit 2: clamp_hidden known, bit 3: clamp_hidden value
    /// bit 4: transform_hides known, bit 5: transform_hides value
    bits: u8,
}

struct AncestorFlagsCache {
    generation: u64,
    epoch: u32,
    max_slot: usize,
    slots: Vec<AncestorFlagSlot>,
}

impl Default for AncestorFlagsCache {
    fn default() -> Self {
        Self { generation: u64::MAX, epoch: 1, max_slot: 0, slots: Vec::new() }
    }
}

impl AncestorFlagsCache {
    #[inline]
    fn reset_if_stale(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            reset_dense_slots(&mut self.slots, &mut self.epoch, &mut self.max_slot);
        }
    }

    #[inline]
    fn get_bits(&self, id: NodeId) -> u8 {
        let slot = id.as_u64() as u32 as usize;
        match self.slots.get(slot) {
            Some(entry) if entry.epoch == self.epoch && entry.id == id => entry.bits,
            _ => 0,
        }
    }

    #[inline]
    fn set_bits(&mut self, id: NodeId, mask: u8, val: u8) {
        let slot = id.as_u64() as u32 as usize;
        self.max_slot = self.max_slot.max(slot);
        if slot >= self.slots.len() {
            self.slots.resize(slot + 1, AncestorFlagSlot::default());
        }
        let entry = &mut self.slots[slot];
        if entry.epoch == self.epoch && entry.id == id {
            entry.bits = (entry.bits & !mask) | val;
        } else {
            *entry = AncestorFlagSlot { epoch: self.epoch, id, bits: val };
        }
    }
}

const MAX_DENSE_CACHE_SLOTS: usize = 4096;

#[inline]
fn reset_dense_slots<T>(slots: &mut Vec<T>, epoch: &mut u32, max_slot: &mut usize) {
    let oversized = slots.capacity() > MAX_DENSE_CACHE_SLOTS && slots.capacity() > max_slot.saturating_mul(2);
    *max_slot = 0;
    if oversized {
        slots.clear();
        slots.shrink_to_fit();
        *epoch = 1;
        return;
    }
    *epoch = epoch.wrapping_add(1);
    if *epoch == 0 {
        slots.clear();
        if slots.capacity() > MAX_DENSE_CACHE_SLOTS {
            slots.shrink_to_fit();
        }
        *epoch = 1;
    }
}

struct TransformCache {
    generation: u64,
    scale_bits: u64,
    epoch: u32,
    max_slot: usize,
    slots: Vec<TransformSlot>,
}

impl Default for TransformCache {
    fn default() -> Self {
        Self { generation: u64::MAX, scale_bits: 0, epoch: 1, max_slot: 0, slots: Vec::new() }
    }
}

impl TransformCache {
    #[inline]
    fn reset_if_stale(&mut self, generation: u64, scale_bits: u64) -> bool {
        if self.generation != generation || self.scale_bits != scale_bits {
            self.generation = generation;
            self.scale_bits = scale_bits;
            reset_dense_slots(&mut self.slots, &mut self.epoch, &mut self.max_slot);
            true
        } else {
            false
        }
    }

    #[inline]
    fn get(&self, id: NodeId) -> Option<(Affine, bool, bool, bool)> {
        let slot = id.as_u64() as u32 as usize;
        let entry = self.slots.get(slot)?;
        (entry.epoch == self.epoch && entry.id == id).then_some(entry.value)
    }

    #[inline]
    fn insert(&mut self, id: NodeId, value: (Affine, bool, bool, bool)) {
        let slot = id.as_u64() as u32 as usize;
        self.max_slot = self.max_slot.max(slot);
        if slot >= self.slots.len() {
            self.slots.resize(slot + 1, TransformSlot::default());
        }
        self.slots[slot] = TransformSlot { epoch: self.epoch, id, value };
    }
}

#[derive(Clone, Copy, Default)]
struct BoxSlot {
    epoch: u32,
    id: NodeId,
    value: Option<LayoutBox>,
}

struct BoxCache {
    generation: u64,
    scale_bits: u64,
    epoch: u32,
    max_slot: usize,
    slots: Vec<BoxSlot>,
}

impl Default for BoxCache {
    fn default() -> Self {
        Self { generation: u64::MAX, scale_bits: 0, epoch: 1, max_slot: 0, slots: Vec::new() }
    }
}

impl BoxCache {
    #[inline]
    fn reset_if_stale(&mut self, generation: u64, scale_bits: u64) -> bool {
        if self.generation != generation || self.scale_bits != scale_bits {
            self.generation = generation;
            self.scale_bits = scale_bits;
            reset_dense_slots(&mut self.slots, &mut self.epoch, &mut self.max_slot);
            true
        } else {
            false
        }
    }

    #[inline]
    fn get(&self, id: NodeId) -> Option<Option<LayoutBox>> {
        let slot = id.as_u64() as u32 as usize;
        let entry = self.slots.get(slot)?;
        (entry.epoch == self.epoch && entry.id == id).then_some(entry.value)
    }

    #[inline]
    fn insert(&mut self, id: NodeId, value: Option<LayoutBox>) {
        let slot = id.as_u64() as u32 as usize;
        self.max_slot = self.max_slot.max(slot);
        if slot >= self.slots.len() {
            self.slots.resize(slot + 1, BoxSlot::default());
        }
        self.slots[slot] = BoxSlot { epoch: self.epoch, id, value };
    }
}

#[derive(Default)]
pub(crate) struct HitTableCache {
    pub(crate) generation: u64,
    pub(crate) scale_bits: u64,
    pub(crate) entered: rustc_hash::FxHashSet<NodeId>,
    pub(crate) rows: FxHashMap<NodeId, Rect>,
}

impl HitTableCache {
    #[inline]
    pub(crate) fn reset_if_stale(&mut self, generation: u64, scale_bits: u64) {
        if self.generation != generation || self.scale_bits != scale_bits {
            self.generation = generation;
            self.scale_bits = scale_bits;
            self.entered.clear();
            self.rows.clear();
        }
    }
}

#[derive(Default)]
pub(crate) struct Geometry {
    inline_cache: std::cell::RefCell<InlineCache>,
    transform_cache: std::cell::RefCell<TransformCache>,
    box_cache: std::cell::RefCell<BoxCache>,
    ancestor_flags: std::cell::RefCell<AncestorFlagsCache>,
    table_row_cache: std::cell::RefCell<TableRowCache>,
    pub(crate) hit_table_cache: std::cell::RefCell<HitTableCache>,
}

#[derive(Default)]
struct TableRowCache {
    generation: u64,
    by_table: FxHashMap<NodeId, FxHashMap<NodeId, usize>>,
    gutters: FxHashMap<NodeId, Option<(f64, f64)>>,
}

impl TableRowCache {
    #[inline]
    fn reset_if_stale(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            self.by_table.clear();
            self.gutters.clear();
        }
    }

    fn row_index(
        &mut self,
        generation: u64,
        table: NodeId,
        row_id: NodeId,
        rows: impl Iterator<Item = NodeId>,
    ) -> Option<usize> {
        self.reset_if_stale(generation);
        let map = self.by_table.entry(table).or_insert_with(|| {
            rows.enumerate().map(|(idx, id)| (id, idx)).collect()
        });
        map.get(&row_id).copied()
    }

    fn gutter_base(
        &mut self,
        generation: u64,
        doc: &BaseDocument,
        table: NodeId,
    ) -> Option<(f64, f64)> {
        self.reset_if_stale(generation);
        *self.gutters.entry(table).or_insert_with(|| table_gutter_base(doc, table))
    }
}

/// An inline root's text at least this long (bytes) has the fragments of its elements indexed
/// ([`InlineCache`]); a shorter one is walked for each element it is asked about.
const INDEXED_INLINE_TEXT: usize = 2048;
/// Inline roots indexed at once.
const INLINE_ROOTS: usize = 256;

/// One fragment of an inline root's layout, ready to hand out: where it is (the transform from
/// the root's text space and the line index) and its rects (the second for the element the
/// fragment starts in: a span edge without its margin).
struct IndexedItem {
    start: Option<NodeId>,
    origin: Affine,
    line: usize,
    rect: Rect,
    own_rect: Rect,
}

/// The fragments of one inline root and, by element, which of them are the element's (those of
/// its descendants included), in layout order.
struct IndexedRoot {
    layout: (usize, usize, [u64; 6]),
    lines: usize,
    items: Vec<IndexedItem>,
    /// `(element_id, item_slot)` pairs sorted stably by `element_id.as_u64()` so each
    /// element's slots are contiguous in layout order without per-element `Vec<u32>` allocations.
    by_element: Vec<(NodeId, u32)>,
}

/// Inline roots whose elements are measured one after the other (layout-shift tracking measures
/// every box of the document each tracked frame; 17,000 spans in one paragraph) are walked once,
/// not once per element: the walk is O(items) and was done per element. The index is valid for
/// one geometry generation of the document (layout, scroll and sticky offsets all bump it) and
/// the very text layout it was built from.
#[derive(Default)]
struct InlineCache {
    generation: u64,
    roots: FxHashMap<NodeId, std::rc::Rc<IndexedRoot>>,
    /// Inline roots (of short text) an element was already asked about in this generation: the
    /// second ask indexes the root, so one ask costs a walk and many cost one walk and an index.
    asked: rustc_hash::FxHashSet<NodeId>,
}

impl Geometry {
    /// Whether `id` is a box of the current layout: the root element, or a
    /// layout (or hoisted) child of its layout parent. O(1): Blitz records
    /// which list holds each layout child when it builds the lists
    /// (`Node::layout_child_of`), and Taffy the containing block of each
    /// hoisted box (`Node::oof_containing_block`).
    pub(crate) fn in_layout_tree(&self, doc: &BaseDocument, id: NodeId) -> bool {
        if doc.try_root_element().is_some_and(|root| root.id == id) || is_laid_out_foreign_object(doc, id) {
            return true;
        }
        let Some(node) = doc.get_node(id) else { return false };
        let Some(parent) = node.layout_parent.get() else { return false };
        let found = doc.get_node(parent).is_some()
            && (node.layout_child_of.get() == Some(parent) || node.oof_containing_block() == Some(parent));
        debug_assert_eq!(found, in_layout_tree(doc, id), "layout tree membership of {id:?} under {parent:?}");
        found
    }

    /// Whether any element is `position: sticky` (the set Blitz's style
    /// traversal keeps, not a scan of the document).
    pub(crate) fn has_sticky(&self, doc: &BaseDocument) -> bool {
        doc.has_sticky()
    }

    /// `id`'s border box to the document and whether it is in a fixed box:
    /// composed down its containing-block chain, root first.
    pub(crate) fn transform(&self, doc: &BaseDocument, id: NodeId) -> Option<(Affine, bool)> {
        self.transform_and_planes(doc, id).map(|(t, fixed, _)| (t, fixed))
    }

    /// pyro: the origin of `id`'s border box as its containing-block chain places it without
    /// the CSS transforms on it (scroll offsets and column shifts kept), when one has a
    /// transform. `None` when none has.
    fn untransformed_origin(&self, doc: &BaseDocument, id: NodeId) -> Option<[f64; 2]> {
        // O(1) fast path: if `TransformCache` already proved no ancestor on the containing-block
        // chain has a transform/3D plane, skip walking and allocating `chain`.
        if !self.has_transform_on_chain(doc, id) {
            return None;
        }
        let mut chain = Vec::new();
        let mut cur = Some(id);
        while let Some(i) = cur {
            let node = doc.get_node(i)?;
            chain.push(node);
            cur = node.containing_block();
        }
        // pyro: a plane of a 3D rendering context counts though its transform is the identity (a
        // `translateZ`): hit testing maps the point through it (`Self::hit_plane`).
        if !chain.iter().any(|node| node.transform().is_some() || node.plane_3d().is_some() || node.flags.contains(blitz_dom::node::NodeFlags::TRANSFORM_HIDES)) {
            return None;
        }
        let scale = doc.viewport().scale_f64();
        let multicol = doc.has_multicol();
        let mut t = Affine::IDENTITY;
        let mut parent: Option<&blitz_dom::Node> = None;
        for (index, &node) in chain.iter().enumerate().rev() {
            let mut base = match parent {
                Some(p) => {
                    let scroll = p.scroll_offset();
                    t * Affine::translate((-scroll.x, -scroll.y))
                }
                None => Affine::IDENTITY,
            };
            if let Some((columns, axes)) = parent.filter(|_| multicol).and_then(|p| p.columns_with_axes()) {
                base *= column_shift(doc, columns, axes, &chain[..=index], scale);
            }
            let location = doc.physical_unrounded_layout(node.id).location;
            let delta = node.anchor_scroll_offset();
            t = base * Affine::translate((location.x as f64 + delta.x, location.y as f64 + delta.y));
            parent = Some(node);
        }
        let origin = t * kurbo::Point::ZERO;
        Some([origin.x, origin.y])
    }

    /// Cached version of [`in_canvas_fallback`] using prefix-memoized DOM parent chain.
    fn in_canvas_fallback_cached(&self, doc: &BaseDocument, id: NodeId) -> bool {
        const KNOWN: u8 = 1 << 0;
        const VALUE: u8 = 1 << 1;
        const MASK: u8 = KNOWN | VALUE;
        let generation = doc.root_node().tree().geometry_generation();
        let mut cache = self.ancestor_flags.borrow_mut();
        cache.reset_if_stale(generation);
        let bits = cache.get_bits(id);
        if (bits & KNOWN) != 0 {
            return (bits & VALUE) != 0;
        }
        let is_non_drawable_canvas = |node: &blitz_dom::Node| -> bool {
            node.element_data()
                .is_some_and(|e| &*e.name.local == "canvas" && !e.is_drawable_canvas())
        };
        let Some(p) = doc.get_node(id).and_then(|n| n.parent) else {
            cache.set_bits(id, MASK, KNOWN);
            return false;
        };
        let p_bits = cache.get_bits(p);
        if (p_bits & KNOWN) != 0 {
            let val = (p_bits & VALUE) != 0 || doc.get_node(p).is_some_and(is_non_drawable_canvas);
            cache.set_bits(id, MASK, KNOWN | if val { VALUE } else { 0 });
            return val;
        }
        let mut chain = Vec::new();
        chain.push(id);
        let mut cur = p;
        let mut base = false;
        loop {
            let Some(node) = doc.get_node(cur) else {
                break;
            };
            if is_non_drawable_canvas(node) {
                base = true;
                break;
            }
            let c_bits = cache.get_bits(cur);
            if (c_bits & KNOWN) != 0 {
                base = (c_bits & VALUE) != 0;
                break;
            }
            chain.push(cur);
            match node.parent {
                Some(next) => cur = next,
                None => break,
            }
        }
        let val_bits = KNOWN | if base { VALUE } else { 0 };
        for nid in chain {
            cache.set_bits(nid, MASK, val_bits);
        }
        base
    }

    /// Cached version of [`hidden_by_clamp`] using prefix-memoized `layout_parent` chain.
    pub(crate) fn hidden_by_clamp_cached(&self, doc: &BaseDocument, id: NodeId) -> bool {
        const KNOWN: u8 = 1 << 2;
        const VALUE: u8 = 1 << 3;
        const MASK: u8 = KNOWN | VALUE;
        let generation = doc.root_node().tree().geometry_generation();
        let mut cache = self.ancestor_flags.borrow_mut();
        cache.reset_if_stale(generation);
        let bits = cache.get_bits(id);
        if (bits & KNOWN) != 0 {
            return (bits & VALUE) != 0;
        }
        let Some(node) = doc.get_node(id) else {
            cache.set_bits(id, MASK, KNOWN);
            return false;
        };
        if node.flags.contains(blitz_dom::node::NodeFlags::HIDDEN_BY_CLAMP) {
            cache.set_bits(id, MASK, KNOWN | VALUE);
            return true;
        }
        let Some(lp) = node.layout_parent.get() else {
            cache.set_bits(id, MASK, KNOWN);
            return false;
        };
        let lp_bits = cache.get_bits(lp);
        if (lp_bits & KNOWN) != 0 {
            let val = (lp_bits & VALUE) != 0;
            cache.set_bits(id, MASK, KNOWN | if val { VALUE } else { 0 });
            return val;
        }
        let mut chain = Vec::new();
        chain.push(id);
        let mut cur = lp;
        let mut base = false;
        loop {
            let c_bits = cache.get_bits(cur);
            if (c_bits & KNOWN) != 0 {
                base = (c_bits & VALUE) != 0;
                break;
            }
            let Some(n) = doc.get_node(cur) else {
                break;
            };
            if n.flags.contains(blitz_dom::node::NodeFlags::HIDDEN_BY_CLAMP) {
                cache.set_bits(cur, MASK, KNOWN | VALUE);
                base = true;
                break;
            }
            chain.push(cur);
            match n.layout_parent.get() {
                Some(next) => cur = next,
                None => break,
            }
        }
        let val_bits = KNOWN | if base { VALUE } else { 0 };
        for nid in chain {
            cache.set_bits(nid, MASK, val_bits);
        }
        base
    }

    /// Cached check for `NodeFlags::TRANSFORM_HIDES` along `id`'s DOM parent chain.
    fn transform_hides_cached(&self, doc: &BaseDocument, id: NodeId) -> bool {
        const KNOWN: u8 = 1 << 4;
        const VALUE: u8 = 1 << 5;
        const MASK: u8 = KNOWN | VALUE;
        let generation = doc.root_node().tree().geometry_generation();
        let mut cache = self.ancestor_flags.borrow_mut();
        cache.reset_if_stale(generation);
        let bits = cache.get_bits(id);
        if (bits & KNOWN) != 0 {
            return (bits & VALUE) != 0;
        }
        let Some(node) = doc.get_node(id) else {
            cache.set_bits(id, MASK, KNOWN);
            return false;
        };
        if node.flags.contains(blitz_dom::node::NodeFlags::TRANSFORM_HIDES) {
            cache.set_bits(id, MASK, KNOWN | VALUE);
            return true;
        }
        let Some(p) = node.parent else {
            cache.set_bits(id, MASK, KNOWN);
            return false;
        };
        let p_bits = cache.get_bits(p);
        if (p_bits & KNOWN) != 0 {
            let val = (p_bits & VALUE) != 0;
            cache.set_bits(id, MASK, KNOWN | if val { VALUE } else { 0 });
            return val;
        }
        let mut chain = Vec::new();
        chain.push(id);
        let mut cur = p;
        let mut base = false;
        loop {
            let c_bits = cache.get_bits(cur);
            if (c_bits & KNOWN) != 0 {
                base = (c_bits & VALUE) != 0;
                break;
            }
            let Some(n) = doc.get_node(cur) else {
                break;
            };
            if n.flags.contains(blitz_dom::node::NodeFlags::TRANSFORM_HIDES) {
                cache.set_bits(cur, MASK, KNOWN | VALUE);
                base = true;
                break;
            }
            chain.push(cur);
            match n.parent {
                Some(next) => cur = next,
                None => break,
            }
        }
        let val_bits = KNOWN | if base { VALUE } else { 0 };
        for nid in chain {
            cache.set_bits(nid, MASK, val_bits);
        }
        base
    }

    #[inline]
    pub(crate) fn table_gutter_base_cached(&self, doc: &BaseDocument, table: NodeId) -> Option<(f64, f64)> {
        let generation = doc.root_node().tree().geometry_generation();
        self.table_row_cache.borrow_mut().gutter_base(generation, doc, table)
    }

    /// Whether any node on `id`'s containing-block chain has a CSS transform, 3D plane, or
    /// `TRANSFORM_HIDES` flag (O(1) via [`TransformCache`]).
    #[inline]
    fn has_transform_on_chain(&self, doc: &BaseDocument, id: NodeId) -> bool {
        self.transform_and_planes_full(doc, id).is_some_and(|(_, _, _, has_tf)| has_tf)
    }

    /// [`Self::transform`], and whether a plane on the chain is placed by its homography (drawn
    /// through a perspective, or in a context element placed so; then [`Self::projective`] places
    /// the box). Cached per `(geometry_generation, scale)` so repeated queries on the same layout
    /// resolve in O(1) instead of walking the containing-block chain.
    #[inline]
    pub(crate) fn transform_and_planes(&self, doc: &BaseDocument, id: NodeId) -> Option<(Affine, bool, bool)> {
        self.transform_and_planes_full(doc, id).map(|(t, fixed, proj, _)| (t, fixed, proj))
    }

    fn transform_and_planes_full(&self, doc: &BaseDocument, id: NodeId) -> Option<(Affine, bool, bool, bool)> {
        let generation = doc.root_node().tree().geometry_generation();
        let scale = doc.viewport().scale_f64();
        let scale_bits = scale.to_bits();
        let mut cache = self.transform_cache.borrow_mut();
        if !cache.reset_if_stale(generation, scale_bits) {
            if let Some(hit) = cache.get(id) {
                return Some(hit);
            }
        }
        let node_has_tf = |node: &blitz_dom::Node| -> bool {
            node.transform().is_some()
                || node.plane_3d().is_some()
                || node.flags.contains(blitz_dom::node::NodeFlags::TRANSFORM_HIDES)
        };
        let multicol = doc.has_multicol();
        if !multicol {
            let node = doc.get_node(id)?;
            // Fast path: root or immediate containing block already cached (zero heap allocations).
            match node.containing_block() {
                None => {
                    let fixed = node
                        .primary_styles()
                        .is_some_and(|s| s.clone_position() == style::computed_values::position::T::Fixed);
                    let projective = node.plane_3d().is_some_and(is_projective_plane);
                    let has_tf = node_has_tf(node);
                    let t = placement(doc, node, scale);
                    let val = (t, fixed, projective, has_tf);
                    cache.insert(node.id, val);
                    return Some(val);
                }
                Some(pid) => {
                    if let Some((pt, pfixed, pproj, phas_tf)) = cache.get(pid) {
                        let p = doc.get_node(pid)?;
                        let scroll = p.scroll_offset();
                        let base = pt * Affine::translate((-scroll.x, -scroll.y));
                        let fixed = pfixed
                            || node
                                .primary_styles()
                                .is_some_and(|s| s.clone_position() == style::computed_values::position::T::Fixed);
                        let projective = pproj || node.plane_3d().is_some_and(is_projective_plane);
                        let has_tf = phas_tf || node_has_tf(node);
                        let t = base * placement(doc, node, scale);
                        let val = (t, fixed, projective, has_tf);
                        cache.insert(node.id, val);
                        return Some(val);
                    }
                }
            }
            // Walk up until we hit either the root or an already-cached ancestor,
            // then compose downward and cache every node along the suffix.
            let mut chain: Vec<&blitz_dom::Node> = Vec::new();
            chain.push(node);
            let mut cur = node.containing_block();
            let mut base_state: Option<(NodeId, Affine, bool, bool, bool)> = None;
            while let Some(i) = cur {
                if let Some((t, fixed, proj, has_tf)) = cache.get(i) {
                    base_state = Some((i, t, fixed, proj, has_tf));
                    break;
                }
                let n = doc.get_node(i)?;
                chain.push(n);
                cur = n.containing_block();
            }
            let (mut t, mut fixed, mut projective, mut has_tf, mut parent) = match base_state {
                Some((pid, t, f, p, tf)) => (t, f, p, tf, Some(doc.get_node(pid)?)),
                None => (Affine::IDENTITY, false, false, false, None),
            };
            for &n in chain.iter().rev() {
                let base = match parent {
                    Some(p) => {
                        let scroll = p.scroll_offset();
                        t * Affine::translate((-scroll.x, -scroll.y))
                    }
                    None => Affine::IDENTITY,
                };
                fixed = fixed
                    || n
                        .primary_styles()
                        .is_some_and(|s| s.clone_position() == style::computed_values::position::T::Fixed);
                projective |= n.plane_3d().is_some_and(is_projective_plane);
                has_tf |= node_has_tf(n);
                t = base * placement(doc, n, scale);
                cache.insert(n.id, (t, fixed, projective, has_tf));
                parent = Some(n);
            }
            return Some((t, fixed, projective, has_tf));
        }
        let mut chain = Vec::new();
        let mut projective = false;
        let mut has_tf = false;
        let mut cur = Some(id);
        while let Some(i) = cur {
            let node = doc.get_node(i)?;
            projective |= node.plane_3d().is_some_and(is_projective_plane);
            has_tf |= node_has_tf(node);
            chain.push(node);
            cur = node.containing_block();
        }
        let (mut t, mut fixed) = (Affine::IDENTITY, false);
        let mut parent: Option<&blitz_dom::Node> = None;
        for (index, &node) in chain.iter().enumerate().rev() {
            let mut base = match parent {
                Some(p) => {
                    let scroll = p.scroll_offset();
                    t * Affine::translate((-scroll.x, -scroll.y))
                }
                None => Affine::IDENTITY,
            };
            // pyro: a box in a multi-column container is shown in the column whose strip range
            // holds the box `id` itself (blitz-dom `layout::multicol`).
            if let Some((columns, axes)) = parent.filter(|_| multicol).and_then(|p| p.columns_with_axes()) {
                base *= column_shift(doc, columns, axes, &chain[..=index], scale);
            }
            fixed = fixed
                || node
                    .primary_styles()
                    .is_some_and(|s| s.clone_position() == style::computed_values::position::T::Fixed);
            t = base * placement(doc, node, scale);
            parent = Some(node);
        }
        let val = (t, fixed, projective, has_tf);
        cache.insert(id, val);
        Some(val)
    }

    /// pyro (lane H2): `id`'s border box to the document as a homography (CSS px), when a plane
    /// on its containing-block chain is placed by its homography (`Plane3D::places_by_local`): a 2D
    /// transform only stands in for such a plane, and a layout query reports the box where paint
    /// draws it: each such plane is composed by its homography (`Plane3D::local`, into its parent's
    /// coordinates as this chain places the parent). `None` otherwise (the chain's affine is exact).
    pub(crate) fn projective(&self, doc: &BaseDocument, id: NodeId) -> Option<Homography> {
        if !self.transform_and_planes_full(doc, id).is_some_and(|(_, _, proj, _)| proj) {
            return None;
        }
        let mut chain = Vec::new();
        let mut projective = false;
        let mut cur = Some(id);
        while let Some(i) = cur {
            let node = doc.get_node(i)?;
            projective |= node.plane_3d().is_some_and(is_projective_plane);
            chain.push(node);
            cur = node.containing_block();
        }
        if !projective {
            return None;
        }
        let scale = doc.viewport().scale_f64();
        let mut t = Homography::IDENTITY;
        let mut parent: Option<&blitz_dom::Node> = None;
        for node in chain.into_iter().rev() {
            let base = match parent {
                Some(p) => {
                    let scroll = p.scroll_offset();
                    t.then_affine_before(Affine::translate((-scroll.x, -scroll.y)))
                }
                None => Homography::IDENTITY,
            };
            let location = doc.physical_unrounded_layout(node.id).location;
            let origin = base.then_affine_before(Affine::translate((location.x as f64, location.y as f64)));
            let own = node.transform().as_deref().copied().map_or(Affine::IDENTITY, |t| {
                let [a, b, c, d, e, f] = t.as_coeffs();
                Affine::new([a, b, c, d, e / scale, f / scale])
            });
            t = match node.plane_3d().filter(|plane| is_projective_plane(plane)) {
                Some(plane) => origin.mul(&Homography(plane.local)),
                None => origin.then_affine_before(own),
            };
            parent = Some(node);
        }
        Some(t)
    }

    /// pyro: `(x, y)` (document CSS px, as [`Self::element_box`] places the box) in `id`'s own
    /// coordinates (its border box's origin at 0, 0), by the inverse of the transform chain (a
    /// homography where a plane is drawn through a perspective), and whether the point is in
    /// front of the viewer. `None` when the chain cannot be inverted.
    fn local_point(&self, doc: &BaseDocument, id: NodeId, x: f64, y: f64) -> Option<(f64, f64, bool)> {
        let (t, _, projective) = self.transform_and_planes(doc, id)?;
        if projective {
            if let Some(h) = self.projective(doc, id) {
                let inverse = h.inverse()?;
                let m = &inverse.0;
                let w = m[6] * x + m[7] * y + m[8];
                if !w.is_finite() || w == 0.0 {
                    return None;
                }
                let (u, v) = ((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w);
                let f = &h.0;
                return Some((u, v, f[6] * u + f[7] * v + f[8] > 1e-6));
            }
        }
        if t.determinant().abs() < 1e-12 {
            return None;
        }
        let p = t.inverse() * kurbo::Point::new(x, y);
        (p.x.is_finite() && p.y.is_finite()).then_some((p.x, p.y, true))
    }

    /// pyro: whether `(x, y)` (document CSS px, as [`Self::element_box`] places the box) is inside
    /// the shape `shape` of `id` (`blitz_paint::hit_shape_contains`: its `clip-path`, its own box
    /// with a `border-shape` or rounded and shaped corners, what its `border-shape` leaves of its
    /// clipped overflow), the point taken into the element's own coordinates through the inverse of
    /// its transforms. `true` where it has no such shape, or none can be told.
    pub(crate) fn hit_shape(&self, doc: &BaseDocument, id: NodeId, shape: blitz_paint::HitShape, x: f64, y: f64) -> bool {
        if !self.in_layout_tree(doc, id) {
            if matches!(shape, blitz_paint::HitShape::Own) {
                return self.inline_hit_border_radius(doc, id, x, y);
            }
            return true;
        }
        match self.local_point(doc, id, x, y) {
            Some((u, v, true)) => blitz_paint::hit_shape_contains(doc, id, shape, u, v),
            Some((_, _, false)) => false,
            None => true,
        }
    }

    /// pyro: hit-testing `border-radius` on fragmented inline boxes (CSS Break 3 § 5.4;
    /// WPT css-break `hit-test-inline-fragmentation-with-border-radius`).
    fn inline_hit_border_radius(&self, doc: &BaseDocument, id: NodeId, x: f64, y: f64) -> bool {
        use style::Zero;
        let Some(node) = doc.get_node(id) else { return true };
        let Some(style) = node.primary_styles() else { return true };
        let b = style.get_border();
        if b.border_top_left_radius.is_zero()
            && b.border_top_right_radius.is_zero()
            && b.border_bottom_right_radius.is_zero()
            && b.border_bottom_left_radius.is_zero()
        {
            return true;
        }
        let p = style.get_padding();
        let side = |v: &style::values::computed::LengthPercentage| {
            v.resolve(style::values::computed::Length::new(0.0)).px() as f64
        };
        let border = [
            used_border(&b.border_top_width, b.border_top_style),
            used_border(&b.border_right_width, b.border_right_style),
            used_border(&b.border_bottom_width, b.border_bottom_style),
            used_border(&b.border_left_width, b.border_left_style),
        ];
        let padding =
            [side(&p.padding_top.0), side(&p.padding_right.0), side(&p.padding_bottom.0), side(&p.padding_left.0)];
        let mut lines: Vec<(Affine, Rect)> = Vec::new();
        let mut last_line = usize::MAX;
        let walked = self.inline_items(doc, id, &mut |origin, line, r| {
            if line == last_line {
                if let Some((first_origin, acc)) = lines.last_mut() {
                    let [_, _, _, _, first_x, first_y] = first_origin.as_coeffs();
                    let [_, _, _, _, ox, oy] = origin.as_coeffs();
                    let delta = first_origin.inverse() * kurbo::Point::new(ox, oy);
                    let shifted = if ox == first_x && oy == first_y { r } else { r + delta.to_vec2() };
                    *acc = acc.union(shifted);
                }
            } else {
                last_line = line;
                lines.push((origin, r));
            }
        });
        if walked.is_none() || lines.is_empty() {
            return true;
        }
        let cloned = b.box_decoration_break == style::values::computed::BoxDecorationBreak::Clone;
        let wm = style.writing_mode;
        let vertical = wm.is_vertical();
        let rtl = !wm.is_bidi_ltr();
        let count = lines.len();
        let pt = kurbo::Point::new(x, y);
        let mut hit_any_box = false;
        for (i, (origin, r)) in lines.into_iter().enumerate() {
            let r = Rect::new(r.x0, r.y0 - border[0] - padding[0], r.x1, r.y1 + border[2] + padding[2]);
            // Map to physical axis-aligned rect in document space for corner testing.
            let phys = origin.transform_rect_bbox(r);
            if pt.x < phys.x0 || pt.x > phys.x1 || pt.y < phys.y0 || pt.y > phys.y1 {
                continue;
            }
            hit_any_box = true;
            let (w, h) = (phys.width(), phys.height());
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            let has_start = cloned || count == 1 || i == 0;
            let has_end = cloned || count == 1 || i + 1 == count;
            let (keep_tl, keep_tr, keep_br, keep_bl) = if vertical {
                let (top, bot) = if rtl { (has_end, has_start) } else { (has_start, has_end) };
                (top, top, bot, bot)
            } else {
                let (left, right) = if rtl { (has_end, has_start) } else { (has_start, has_end) };
                (left, right, right, left)
            };
            let resolve = |rad: &style::values::computed::BorderCornerRadius, keep: bool| -> (f64, f64) {
                if !keep {
                    return (0.0, 0.0);
                }
                let rx = rad.0.width.0.resolve(style::values::computed::Length::new(w as f32)).px().max(0.0) as f64;
                let ry = rad.0.height.0.resolve(style::values::computed::Length::new(h as f32)).px().max(0.0) as f64;
                (rx, ry)
            };
            let mut tl = resolve(&b.border_top_left_radius, keep_tl);
            let mut tr = resolve(&b.border_top_right_radius, keep_tr);
            let mut br = resolve(&b.border_bottom_right_radius, keep_br);
            let mut bl = resolve(&b.border_bottom_left_radius, keep_bl);
            // CSS Backgrounds 3 § 5.5 overlapping curves reduction.
            let mut f = 1.0_f64;
            for (sum, dim) in [(tl.0 + tr.0, w), (bl.0 + br.0, w), (tl.1 + bl.1, h), (tr.1 + br.1, h)] {
                if sum > dim && sum > 0.0 {
                    f = f.min(dim / sum);
                }
            }
            if f < 1.0 {
                for c in [&mut tl, &mut tr, &mut br, &mut bl] {
                    c.0 *= f;
                    c.1 *= f;
                }
            }
            let (u, v) = (pt.x - phys.x0, pt.y - phys.y0);
            let outside_corner = (tl.0 > 0.0 && tl.1 > 0.0 && u < tl.0 && v < tl.1 && {
                let (dx, dy) = ((tl.0 - u) / tl.0, (tl.1 - v) / tl.1);
                dx * dx + dy * dy > 1.0
            }) || (tr.0 > 0.0 && tr.1 > 0.0 && u > w - tr.0 && v < tr.1 && {
                let (dx, dy) = ((u - (w - tr.0)) / tr.0, (tr.1 - v) / tr.1);
                dx * dx + dy * dy > 1.0
            }) || (br.0 > 0.0 && br.1 > 0.0 && u > w - br.0 && v > h - br.1 && {
                let (dx, dy) = ((u - (w - br.0)) / br.0, (v - (h - br.1)) / br.1);
                dx * dx + dy * dy > 1.0
            }) || (bl.0 > 0.0 && bl.1 > 0.0 && u < bl.0 && v > h - bl.1 && {
                let (dx, dy) = ((bl.0 - u) / bl.0, (v - (h - bl.1)) / bl.1);
                dx * dx + dy * dy > 1.0
            });
            if !outside_corner {
                return true;
            }
        }
        !hit_any_box
    }

    /// pyro: how a box under a transform answers a hit test at `(x, y)` (document CSS px, as
    /// [`Self::element_box`] places it): whether the point maps back into the border box through
    /// the inverse of its transforms (Chromium hit-tests the local point, not the bounds of the
    /// transformed box), and, for a plane of a 3D rendering context, the context's root and the
    /// plane's depth at the point (`Z / W` towards the viewer) which orders the planes of a
    /// context. A box a 3D transform hides (its back face with `backface-visibility: hidden`,
    /// or behind the viewer), or inside one, is not hit. `None`: no transform other than a
    /// translation applies to it, the caller tests the box.
    pub(crate) fn hit_plane(&self, doc: &BaseDocument, id: NodeId, x: f64, y: f64) -> Option<(bool, Option<(NodeId, f64)>)> {
        if !self.in_layout_tree(doc, id) || is_cell(doc, id) || is_table_part(doc, id) {
            return None;
        }
        if self.transform_hides_cached(doc, id) {
            return Some((false, None));
        }
        // O(1) cached check: untransformed containing-block chains cannot have a transform or 3D plane.
        if !self.has_transform_on_chain(doc, id) {
            return None;
        }
        let node = doc.get_node(id)?;
        let (mut any, mut plane_node) = (false, None);
        let mut cur = Some(node);
        while let Some(n) = cur {
            any |= n.transform().is_some() || n.plane_3d().is_some();
            if plane_node.is_none() && n.plane_3d().is_some() {
                plane_node = Some(n);
            }
            cur = n.containing_block().and_then(|p| doc.get_node(p));
        }
        if !any {
            return None;
        }
        // Pure 2D translations are already exact in element/fragment rects; only non-translation
        // 2D/3D transforms and perspective planes need inverse local-point hit testing (which in
        // multicol would otherwise test against only the first column's transform).
        if plane_node.is_none() {
            if let Some((t, _, false)) = self.transform_and_planes(doc, id) {
                let [a, b, c, d, _, _] = t.as_coeffs();
                if a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 {
                    return None;
                }
            }
        }
        const EDGE: f64 = 1e-3;
        let l = doc.physical_unrounded_layout(id);
        let (w, h) = (l.size.width as f64, l.size.height as f64);
        // Chromium hit-tests the 1 x 1 px footprint of the point (`HitTestLocation`'s bounding box,
        // mapped through the transforms), not its infinitely small centre: a box is hit when
        // the footprint reaches it, which a slanted edge (a perspective, a rotation) decides a
        // pixel earlier than the point alone (WPT css-transforms `3d-point-mapping-origins`). The
        // far corners are pulled in by `FOOTPRINT_END`: the footprint is half-open, so one that
        // only touches the box's edge misses it. The tolerance absorbs f32 layout noise.
        const FOOTPRINT_END: f64 = 0.01;
        let hit = |px: f64, py: f64| match self.local_point(doc, id, px, py) {
            Some((u, v, front)) => front && u >= -EDGE && u < w - EDGE && v >= -EDGE && v < h - EDGE,
            None => false,
        };
        let inside = (hit(x, y) || hit(x + 1.0 - FOOTPRINT_END, y) || hit(x, y + 1.0 - FOOTPRINT_END) || hit(x + 1.0 - FOOTPRINT_END, y + 1.0 - FOOTPRINT_END))
            && !node.plane_3d().is_some_and(|plane| plane.own_hidden);
        let depth = plane_node.and_then(|n| {
            let plane = n.plane_3d()?;
            let (u, v, front) = self.local_point(doc, n.id, x, y)?;
            let m = &plane.matrix;
            let w = u * m.m14 + v * m.m24 + m.m44;
            let z = (u * m.m13 + v * m.m23 + m.m43) / w;
            (front && z.is_finite()).then_some((plane.root, z))
        });
        Some((inside, depth))
    }

    /// pyro: the border box of `id` in the columns of the nearest multi-column container on its
    /// containing-block chain (blitz-dom `layout::multicol`): the bounding box of its pieces
    /// ([`Geometry::columns_pieces`], document CSS px), as Chromium unites a box's fragments for
    /// `getBoundingClientRect`. `None` when no such container shows it.
    pub(crate) fn columns_box(&self, doc: &BaseDocument, id: NodeId) -> Option<Rect> {
        self.columns_pieces(doc, id)?.into_iter().reduce(|a, b| a.union(b))
    }

    /// pyro: like [`Geometry::columns_box`], including repeated hit fragments and initial-consumption
    /// clamping, returning their union whenever at least one piece is shown.
    pub(crate) fn columns_hit_box(&self, doc: &BaseDocument, id: NodeId) -> Option<Rect> {
        self.column_rects_in(doc, id, true, false, None)?.into_iter().reduce(|a, b| a.union(b))
    }

    /// pyro: the border box of `id` cut at the column breaks it spans, each piece shown in its
    /// column (document CSS px; Chromium's fragments, which `getClientRects` lists and hit
    /// testing tests one by one). `None` when no multi-column container shows it.
    pub(crate) fn columns_pieces(&self, doc: &BaseDocument, id: NodeId) -> Option<Vec<Rect>> {
        self.column_rects(doc, id, false)
    }

    pub(crate) fn column_rects(&self, doc: &BaseDocument, id: NodeId, for_hit: bool) -> Option<Vec<Rect>> {
        self.column_rects_in(doc, id, for_hit, for_hit, None)
    }

    /// [`Geometry::column_rects`] of `local` (in `id`'s own coordinates) instead of `id`'s border
    /// box: a table column or column group has no box of its own, its tracks are a rectangle of the
    /// table's (`column_track_local`).
    fn column_rects_in(&self, doc: &BaseDocument, id: NodeId, for_hit: bool, only_fragmented: bool, local: Option<Rect>) -> Option<Vec<Rect>> {
        if !doc.has_multicol() {
            return None;
        }
        let mut chain = vec![doc.get_node(id)?];
        let container = loop {
            let cb = doc.get_node(chain.last()?.containing_block()?)?;
            if cb.columns_with_axes().is_some() {
                break cb;
            }
            chain.push(cb);
        };
        let scale = doc.viewport().scale_f64();
        // `chain` (leaf first, up to the container's child) places a box in the container's strip.
        // CSS Break 3 § 7: fragmentation cuts the untransformed layout flow, then pure 2D
        // translations in `chain` shift the resulting fragments afterward.
        let mut chain_tx = 0.0;
        let mut chain_ty = 0.0;
        let all_translations = chain.iter().all(|node| {
            if node.plane_3d().is_some_and(is_projective_plane) {
                return false;
            }
            let [a, b, c, d, e, f] = own_transform(node, scale).as_coeffs();
            if a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 {
                chain_tx += e;
                chain_ty += f;
                true
            } else {
                false
            }
        });
        let to_strip = |chain: &[&blitz_dom::Node]| {
            let last = chain.len() - 1;
            let place = |node: &blitz_dom::Node| {
                if all_translations { layout_placement(doc, node) } else { placement(doc, node, scale) }
            };
            let mut below = place(chain[last]);
            for j in (0..last).rev() {
                let scroll = chain[j + 1].scroll_offset();
                below = below * Affine::translate((-scroll.x, -scroll.y)) * place(chain[j]);
            }
            below
        };
        // A strip rectangle cut at the container's breaks, each piece where its column shows it
        // (the container's coordinates), with its height in the strip.
        let mut restricted = false;
        let mut cut = |(columns, axes): (&blitz_dom::ColumnFragments, Affine), chain: &[&blitz_dom::Node], strip: Rect, out: &mut Vec<(Rect, Option<f64>)>| {
            let begin = out.len();
            let strip = axes.inverse().transform_rect_bbox(strip);
            let child = chain.iter().find(|node| columns.first_after_spanner.contains_key(&node.id)).unwrap_or(&chain[0]).id;
            let wrapper = chain.iter()
                    .find(|node| columns.run_wrappers.contains(&node.id) || box_position(node) != BoxPosition::Static || node.is_stacking_context_root(false))
                    .and_then(|node| columns.wrapper_initial_consumption.get(&node.id));
            for f in &columns.fragments {
                if f.spanner && columns.wrapper_initial_consumption.contains_key(&chain[0].id) {
                    if !for_hit && out.is_empty() && strip.y0 >= f64::from(f.start) && strip.y0 < f64::from(f.end) {
                        let top = strip.y0 + f64::from(f.offset.y);
                        out.push((Rect::new(strip.x0, top, strip.x1, top), None));
                    }
                    continue;
                }
                let Some(start) = columns.child_start(child, f.start) else { continue };
                let start = if for_hit && start < f.start {
                    restricted = true;
                    wrapper.map_or(start, |consumed| f.start.min(strip.y0 as f32 + consumed))
                } else { start };
                let (y0, y1) = (strip.y0.max(start as f64), strip.y1.min(f.end as f64));
                let shows =
                    if strip.height() > 0.0 { y1 > y0 } else { strip.y0 >= start as f64 && strip.y0 < f.end as f64 };
                if shows {
                    let (x0, x1) = match columns.fragment_inline_rect(chain[0].id, f.start, f.end) {
                        Some((dx, w)) => {
                            let x0 = strip.x0 + f64::from(dx);
                            (x0, x0 + f64::from(w))
                        }
                        None => (strip.x0, strip.x1),
                    };
                    let mut piece = Rect::new(x0, y0, x1, y1) + kurbo::Vec2::new(f.offset.x as f64, f.offset.y as f64);
                    if y1 == f64::from(f.end)
                        && (columns.owner_spends_slot(chain[0].id, f.end)
                            || (!for_hit && strip.y1 > f64::from(f.end) + 0.5))
                    {
                        piece.y1 = piece.y1.max(f64::from(f.top + f.height));
                    }
                    out.push((piece, (strip.height() > 0.0).then_some(y1 - y0)));
                } else if !for_hit && f.start as f64 >= strip.y1 && columns.continuation_end(chain[0].id).is_some_and(|end| f.start < end) {
                    let top = f64::from(f.top);
                    let dx = f64::from(f.offset.x);
                    out.push((Rect::new(strip.x0 + dx, top, strip.x1 + dx, top), None));
                }
            }
            if for_hit {
                for f in &columns.repeated {
                    if f.spanner {
                        continue;
                    }
                    let (y0, y1) = (strip.y0.max(f.start as f64), strip.y1.min(f.end as f64));
                    let shows =
                        if strip.height() > 0.0 { y1 > y0 } else { strip.y0 >= f.start as f64 && strip.y0 < f.end as f64 };
                    if shows {
                        let piece = Rect::new(strip.x0, y0, strip.x1, y1) + kurbo::Vec2::new(f.offset.x as f64, f.offset.y as f64);
                        out.push((piece, (strip.height() > 0.0).then_some(y1 - y0)));
                    }
                }
            }
            if axes != Affine::IDENTITY {
                for (piece, _) in &mut out[begin..] { *piece = axes.transform_rect_bbox(*piece); }
            }
        };
        let l = doc.physical_unrounded_layout(id);
        let plane = chain[0].plane_3d().filter(|plane| is_projective_plane(plane));
        let own_2d = (local.is_none() && plane.is_none() && !all_translations).then(|| {
            let own_t = own_transform(chain[0], scale);
            let [a, b, c, d, _, _] = own_t.as_coeffs();
            let half = kurbo::Point::new(l.size.width as f64 * 0.5, l.size.height as f64 * 0.5);
            let shift = (own_t * half) - half;
            (Affine::new([a, b, c, d, 0.0, 0.0]), shift)
        });
        let into_strip = if plane.is_some() {
            let parent = if chain.len() > 1 {
                let scroll = chain[1].scroll_offset();
                to_strip(&chain[1..]) * Affine::translate((-scroll.x, -scroll.y))
            } else {
                Affine::IDENTITY
            };
            parent * Affine::translate((f64::from(l.location.x), f64::from(l.location.y)))
        } else if own_2d.is_some() {
            let parent = if chain.len() > 1 {
                let scroll = chain[1].scroll_offset();
                to_strip(&chain[1..]) * Affine::translate((-scroll.x, -scroll.y))
            } else {
                Affine::IDENTITY
            };
            parent * layout_placement(doc, chain[0])
        } else {
            to_strip(&chain)
        };
        let strip = into_strip.transform_rect_bbox(local.unwrap_or_else(|| Rect::new(0.0, 0.0, l.size.width as f64, l.size.height as f64)));
        let mut out = Vec::new();
        cut(container.columns_with_axes()?, &chain, strip, &mut out);
        // pyro: a sliver under a pixel where a box meets a column break (its unrounded strip
        // position against the rounded break) is no fragment of it: a monolithic box a column
        // holds stays one box (WPT css-overflow/scroll-markers/targeted-column-scroll-marker-*).
        if out.iter().any(|&(_, height)| height.is_some_and(|height| height >= 1.0)) {
            out.retain(|&(_, height)| height.is_none_or(|height| height >= 1.0));
        }
        if let Some((linear, shift)) = own_2d {
            for (piece, _) in &mut out {
                let cx = (piece.x0 + piece.x1) * 0.5;
                let cy = (piece.y0 + piece.y1) * 0.5;
                let xf = Affine::translate((cx + shift.x, cy + shift.y))
                    * linear
                    * Affine::translate((-cx, -cy));
                *piece = xf.transform_rect_bbox(*piece);
            }
        }
        if let Some(plane) = plane {
            let origin = into_strip * kurbo::Point::ZERO;
            let local_axes = Affine::translate((-origin.x, -origin.y)) * into_strip;
            out.retain_mut(|(piece, _)| {
                let placement = Affine::translate((origin.x + piece.x0 - strip.x0, origin.y + piece.y0 - strip.y0))
                    * local_axes;
                let local = placement.inverse().transform_rect_bbox(*piece);
                let projected = Homography::IDENTITY.then_affine_before(placement).mul(&Homography(plane.local));
                projected.bbox(local).is_some_and(|rect| {
                    *piece = rect;
                    true
                })
            });
        }
        // pyro: a container nested in another's columns has its rows there too: the pieces are cut
        // again at the outer container's breaks, out to the outermost one (as paint shows them).
        let mut container = container;
        loop {
            let mut outer_chain = vec![container];
            let outer = loop {
                match outer_chain.last().and_then(|n| n.containing_block()).and_then(|cb| doc.get_node(cb)) {
                    Some(cb) if cb.columns_with_axes().is_some() => break Some(cb),
                    Some(cb) => outer_chain.push(cb),
                    None => break None,
                }
            };
            let Some(outer) = outer else { break };
            let scroll = container.scroll_offset();
            let into = to_strip(&outer_chain) * Affine::translate((-scroll.x, -scroll.y));
            let columns = outer.columns_with_axes()?;
            let mut next = Vec::new();
            for (piece, height) in out {
                let before = next.len();
                cut(columns, &outer_chain, into.transform_rect_bbox(piece), &mut next);
                for entry in &mut next[before..] {
                    entry.1 = height;
                }
            }
            out = next;
            container = outer;
        }
        let (t, _) = self.transform(doc, container.id)?;
        let scroll = container.scroll_offset();
        let shift = if all_translations { Affine::translate((chain_tx, chain_ty)) } else { Affine::IDENTITY };
        let base = t * Affine::translate((-scroll.x, -scroll.y)) * shift;
        (restricted || if only_fragmented { out.len() > 1 || (all_translations && (chain_tx != 0.0 || chain_ty != 0.0)) } else { !out.is_empty() })
            .then(|| out.into_iter().map(|(rect, _)| base.transform_rect_bbox(rect)).collect())
    }

    /// The box Blitz lays out for `id`, before the adjustments. A node that
    /// is not in the layout tree now (an inline element in an inline
    /// formatting context) has none, whatever an earlier layout left in it.
    fn laid_out(&self, doc: &BaseDocument, id: NodeId) -> Option<LayoutBox> {
        let node = doc.get_node(id)?;
        let el = node.element_data()?;
        if !self.in_layout_tree(doc, id) {
            let (_, fixed) = self.transform(doc, id)?;
            return Some(LayoutBox { fixed, ..LayoutBox::default() });
        }
        let (t, fixed, projective) = self.transform_and_planes(doc, id)?;
        let l = doc.physical_unrounded_layout(id);
        let border = Rect::new(0.0, 0.0, l.size.width as f64, l.size.height as f64);
        // pyro: a box in a plane drawn through a perspective is where paint draws it;
        // pyro: a box in columns is the union of its pieces in them, with its first piece's
        // top-left as its untransformed layout origin for `offsetLeft`/`offsetTop`.
        let columns = !projective || node.plane_3d().is_some_and(is_projective_plane);
        let pieces = columns.then(|| self.columns_pieces(doc, id)).flatten();
        let (rect, layout_origin) = match pieces.as_deref() {
            Some([first, rest @ ..]) => {
                let union = rest.iter().copied().fold(*first, |a, b| a.union(b));
                let origin = (!rest.is_empty()).then_some([first.x0, first.y0]);
                (union, origin)
            }
            _ => (
                match projective.then(|| self.projective(doc, id)).flatten() {
                    Some(h) => h.bbox(border).unwrap_or(Rect::ZERO),
                    None => t.transform_rect_bbox(border),
                },
                None,
            ),
        };
        let client_width = (l.size.width - l.border.left - l.border.right - l.scrollbar_size.width).max(0.0) as f64;
        let client_height = (l.size.height - l.border.top - l.border.bottom - l.scrollbar_size.height).max(0.0) as f64;
        // Scrollable overflow is kept in device px.
        let o = node.scroll_area_overflow().scale_from_origin(1.0 / doc.viewport().scale_f64());
        // A box whose scroll origin is at the end of an axis (Taffy's scrollable overflow carries
        // it: `direction: rtl`, `row-reverse`, `column-reverse`, `wrap-reverse`) scrolls over the
        // overflow on its start side, from the padding box's end edge; one at the start, over
        // the overflow on its end side.
        let mut reversed = node.final_layout().scrollable_overflow_rect.is_reversed();
        let styles = node.primary_styles();
        if el.text_input_data().is_some() {
            if let Some(style) = styles.as_deref() {
                let wm = style.writing_mode;
                if !wm.is_vertical() && !wm.is_bidi_ltr() {
                    reversed.x = true;
                }
            }
        }
        // pyro: classic scrollbars: the scrollport is the padding box less the scrollbar gutters.
        let g = node.classic_scrollbars().map(|bars| bars.gutters);
        let g = (
            g.map_or(0.0, |g| g.left),
            g.map_or(0.0, |g| g.right),
            g.map_or(0.0, |g| g.top),
            g.map_or(0.0, |g| g.bottom),
        );
        let (vis_right, vis_bottom, overflow_y_scrolling) = styles.as_deref().map_or((false, false, false), |style| {
            use style::logical_geometry::PhysicalSide;
            use style::values::computed::Overflow;
            let non_scrolling = |value| matches!(value, Overflow::Visible | Overflow::Clip);
            let oy_non_scroll = non_scrolling(style.clone_overflow_y());
            if !non_scrolling(style.clone_overflow_x()) || !oy_non_scroll {
                return (false, false, !oy_non_scroll);
            }
            let wm = style.writing_mode;
            let mut right = wm.inline_start_physical_side() == PhysicalSide::Right
                || wm.block_start_physical_side() == PhysicalSide::Right;
            let mut bottom = wm.inline_start_physical_side() == PhysicalSide::Bottom
                || wm.block_start_physical_side() == PhysicalSide::Bottom;
            if style.clone_display().inside() == DisplayInside::Flex {
                use style::computed_values::flex_direction::T as FlexDirection;
                use style::values::computed::FlexWrap;
                let position = style.get_position();
                let row = matches!(position.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
                let main_is_vertical = row == wm.is_vertical();
                if matches!(position.flex_direction, FlexDirection::RowReverse | FlexDirection::ColumnReverse) {
                    if main_is_vertical {
                        bottom = !bottom;
                    } else {
                        right = !right;
                    }
                }
                if position.flex_wrap.contains(FlexWrap::WRAP_REVERSE) {
                    if main_is_vertical {
                        right = !right;
                    } else {
                        bottom = !bottom;
                    }
                }
            }
            (right, bottom, false)
        });
        let measure_width_from_right = reversed.x || vis_right;
        let measure_height_from_bottom = reversed.y || vis_bottom;
        let scroll_width = if measure_width_from_right {
            client_width.max((l.size.width - l.border.right - g.1) as f64 - o.x0)
        } else {
            client_width.max(o.x1 - (l.border.left + g.0) as f64)
        };
        // pyro: HTML § 15.3.13: a scrolling `<fieldset>`'s anonymous scrollable content box
        // excludes its rendered `<legend>`, so the legend's height past the top border is not
        // part of `scrollHeight`.
        let legend_extra = if overflow_y_scrolling && &*el.name.local == "fieldset" {
            doc.fieldset_rendered_legend(id).and_then(|lid| doc.get_node(lid)).map_or(0.0, |legend| {
                let ll = legend.unrounded_layout();
                ((ll.size.height + ll.margin.top + ll.margin.bottom) - l.border.top).max(0.0) as f64
            })
        } else {
            0.0
        };
        let scroll_height = if measure_height_from_bottom {
            client_height.max((l.size.height - l.border.bottom - g.3) as f64 - o.y0)
        } else {
            client_height.max(o.y1 - (l.border.top + g.2) as f64 - legend_extra)
        };
        Some(LayoutBox {
            x: rect.x0,
            y: rect.y0,
            width: rect.width(),
            height: rect.height(),
            client_width,
            client_height,
            scroll_width,
            scroll_height,
            scroll_reversed: [reversed.x, reversed.y],
            fixed,
            // pyro: with the classic scrollbar gutters at each edge (CSSOM `clientLeft`/`clientTop`
            // include a left/top one: Chrome's 3px-border rtl scroller's clientLeft is 18).
            border: [l.border.top + g.2, l.border.right + g.1, l.border.bottom + g.3, l.border.left + g.0].map(f64::from),
            padding: [l.padding.top, l.padding.right, l.padding.bottom, l.padding.left].map(f64::from),
            position: BoxPosition::Static,
            hidden: self.hidden_by_clamp_cached(doc, id),
            layout_origin,
            items_in_phases: false,
        })
    }

    /// `id`'s box as Chromium reports it (see the module docs), in
    /// Chromium's layout units: each value truncated toward zero to 1/64 px
    /// (100.7px reports 100.6875). The values are exact binary fractions, so
    /// arithmetic on them agrees wherever it is done; a 1/100 unit tolerance
    /// keeps f32 layout noise (19.999998) from losing a whole unit.
    pub(crate) fn element_box(&self, doc: &BaseDocument, id: NodeId) -> Option<LayoutBox> {
        let generation = doc.root_node().tree().geometry_generation();
        let scale_bits = doc.viewport().scale_f64().to_bits();
        {
            let mut cache = self.box_cache.borrow_mut();
            if !cache.reset_if_stale(generation, scale_bits) {
                if let Some(hit) = cache.get(id) {
                    return hit;
                }
            }
        }
        let result = self.element_box_uncached(doc, id);
        self.box_cache.borrow_mut().insert(id, result);
        result
    }

    fn element_box_uncached(&self, doc: &BaseDocument, id: NodeId) -> Option<LayoutBox> {
        // The fallback content of a canvas that is not drawable is not rendered: no box, though
        // an earlier layout (while `content` was `drawable`) may have left one on it (WPT
        // draw-element-image/layout-canvas-children).
        if self.in_canvas_fallback_cached(doc, id) {
            return None;
        }
        let mut b = self.adjusted_box(doc, id)?;
        let node = doc.get_node(id)?;
        let styles = node.primary_styles();
        // CSSOM View: an inline box has no client or scroll area (atomic
        // inlines, which `display: inline` controls and replaced elements
        // are, do).
        let atomic = node.element_data().is_some_and(|e| {
            matches!(
                &*e.name.local,
                "img"
                    | "input"
                    | "textarea"
                    | "select"
                    | "button"
                    | "video"
                    | "canvas"
                    | "iframe"
                    | "object"
                    | "embed"
                    | "svg"
            )
        });
        let inline = !atomic && styles.as_deref().is_some_and(|s| s.clone_display().is_inline_flow());
        if inline {
            (b.client_width, b.client_height, b.scroll_width, b.scroll_height) = (0.0, 0.0, 0.0, 0.0);
        }
        let position = {
            use style::computed_values::position::T;
            match styles.as_deref().map(|s| s.clone_position()) {
                Some(T::Relative) => BoxPosition::Relative,
                Some(T::Absolute) => BoxPosition::Absolute,
                Some(T::Fixed) => BoxPosition::Fixed,
                Some(T::Sticky) => BoxPosition::Sticky,
                _ => BoxPosition::Static,
            }
        };
        drop(styles);
        let unit = |v: f64| v.signum() * ((v.abs() * 64.0 + 0.01).trunc() / 64.0);
        let x = unit(b.x);
        let y = unit(b.y);
        Some(LayoutBox {
            x,
            y,
            width: (unit(b.x + b.width) - x).max(0.0),
            height: (unit(b.y + b.height) - y).max(0.0),
            client_width: unit(b.client_width),
            client_height: unit(b.client_height),
            scroll_width: unit(b.scroll_width),
            scroll_height: unit(b.scroll_height),
            scroll_reversed: b.scroll_reversed,
            fixed: b.fixed,
            border: b.border.map(unit),
            padding: b.padding.map(unit),
            position,
            hidden: b.hidden,
            layout_origin: if self.has_transform_on_chain(doc, id) {
                self.untransformed_origin(doc, id)
            } else {
                None
            }
            .or(b.layout_origin)
            .map(|origin| origin.map(unit)),
            items_in_phases: node.items_in_phases(),
        })
    }

    /// The sticky inputs of `id` (see [`StickyBox`]), and its containing block (whose key the
    /// caller sets as [`StickyBox::cb`]).
    pub(crate) fn sticky_box(&self, doc: &BaseDocument, id: NodeId) -> (StickyBox, Option<NodeId>) {
        let Some(style) = doc.get_node(id).and_then(|n| n.primary_styles()) else { return (StickyBox::default(), None) };
        use style::values::generics::position::GenericInset;
        let inset = |v: &style::values::computed::Inset| {
            let mut v = v;
            // An `anchor()` is valid only in an absolutely positioned box (css-anchor-position-1
            // § valid-anchor-function): in a sticky one it is its fallback, `auto` without one (WPT
            // `sticky-anchor-position-invalid`).
            for _ in 0..64 {
                match v {
                    GenericInset::AnchorFunction(func) => v = func.fallback.as_ref()?,
                    _ => break,
                }
            }
            let GenericInset::LengthPercentage(lp) = v else { return None };
            let px = lp.resolve(style::values::computed::Length::new(0.0)).px() as f64;
            let hundred = lp.resolve(style::values::computed::Length::new(100.0)).px() as f64;
            Some((px, (hundred - px) / 100.0))
        };
        let insets = [
            inset(&style.slow_clone_top()),
            inset(&style.slow_clone_right()),
            inset(&style.slow_clone_bottom()),
            inset(&style.slow_clone_left()),
        ];
        // Containing block: the table for table parts, else the nearest ancestor that is no
        // inline box (CSS 2.1 § 10.1: the nearest block container; an inline box split around
        // a block-level sticky box is none: WPT `position-sticky-large-top-2`).
        let mut cb = doc.get_node(id).and_then(|n| n.parent);
        if is_table_part(doc, id) || is_cell(doc, id) {
            cb = table_of(doc, id);
        } else {
            let inline = |c: NodeId| {
                doc.get_node(c).and_then(|n| n.primary_styles()).is_some_and(|s| {
                    let display = s.clone_display();
                    display.is_inline_flow() || display.is_contents()
                })
            };
            while let Some(c) = cb.filter(|&c| inline(c)) {
                cb = doc.get_node(c).and_then(|n| n.parent);
            }
            // A table row or row group has no box: the box's containing block is the anonymous
            // cell it is laid out in (WPT `position-sticky-contained-by-display-table`).
            let row_or_group = |c: NodeId| {
                use style::values::specified::box_::DisplayInside;
                doc.get_node(c).and_then(|n| n.primary_styles()).is_some_and(|s| {
                    matches!(
                        s.clone_display().inside(),
                        DisplayInside::TableRow
                            | DisplayInside::TableRowGroup
                            | DisplayInside::TableHeaderGroup
                            | DisplayInside::TableFooterGroup
                    )
                })
            };
            if cb.is_some_and(|c| row_or_group(c) && !self.in_layout_tree(doc, c)) {
                let layout_parent = doc.get_node(id).and_then(|n| n.layout_parent.get());
                if layout_parent.is_some_and(|p| doc.get_node(p).is_some_and(|p| p.is_anonymous())) {
                    cb = layout_parent;
                }
            }
        }
        let limit = cb.and_then(|c| {
            let b = self.element_box(doc, c)?;
            let (t, r, bo, l) = (
                b.border[0] + b.padding[0],
                b.border[1] + b.padding[1],
                b.border[2] + b.padding[2],
                b.border[3] + b.padding[3],
            );
            // A direct child of a scrolling box is bounded by its scrolling
            // content, rather than its unscrolled viewport-sized border box.
            let scroll_container = doc.get_node(c).and_then(|n| n.primary_styles()).is_some_and(|style| {
                use style::values::computed::Overflow;
                [style.clone_overflow_x(), style.clone_overflow_y()]
                    .into_iter()
                    .any(|overflow| overflow != Overflow::Visible)
            });
            // pyro: a containing block under a transform bounds the box where layout put it, not where
            // the transform draws it (the transform moves block and box together afterwards: WPT
            // `position-sticky-transforms-translate`).
            let (bx, by, bwidth, bheight) = match b.layout_origin {
                Some([x, y]) => {
                    let size = doc.physical_unrounded_layout(c).size;
                    (x, y, size.width as f64, size.height as f64)
                }
                None => (b.x, b.y, b.width, b.height),
            };
            let (width, height) = if scroll_container {
                (b.scroll_width + b.border[3] + b.border[1], b.scroll_height + b.border[0] + b.border[2])
            } else {
                (bwidth, bheight)
            };
            // One whose scroll origin is at an axis' end (right-to-left, a reversed flex
            // container) has that content on the axis' start side: it reaches back from the
            // scrollport's end (WPT `position-sticky-column-reverse-flex`).
            let (dx, dy) = match scroll_container {
                true => (
                    if b.scroll_reversed[0] { (b.client_width - b.scroll_width).min(0.0) } else { 0.0 },
                    if b.scroll_reversed[1] { (b.client_height - b.scroll_height).min(0.0) } else { 0.0 },
                ),
                false => (0.0, 0.0),
            };
            // The box's margins count in staying inside it: its margin box, not its border box, may
            // not leave the containing block's content box (css-position-3 § 3.4 "sticky view
            // rectangle"; WPT `position-sticky-margins`: stuck, the margin is irrelevant).
            // An `auto` margin is no margin to keep: it takes the free space the box is aligned by
            // (WPT `position-sticky-margins-002`/`-003`: the box still sticks), so it counts as 0.
            let m = doc.physical_unrounded_layout(id).margin;
            let margins = style.get_margin();
            let fixed = |auto: bool, used: f32| if auto { 0.0 } else { used as f64 };
            let (mt, mr, mb, ml) = (
                fixed(margins.margin_top.is_auto(), m.top),
                fixed(margins.margin_right.is_auto(), m.right),
                fixed(margins.margin_bottom.is_auto(), m.bottom),
                fixed(margins.margin_left.is_auto(), m.left),
            );
            Some((
                bx + l + dx + ml,
                by + t + dy + mt,
                (width - l - r - ml - mr).max(0.0),
                (height - t - bo - mt - mb).max(0.0),
            ))
        });
        (StickyBox { insets, limit, cb: None }, cb)
    }

    fn adjusted_box(&self, doc: &BaseDocument, id: NodeId) -> Option<LayoutBox> {
        let mut b = self.laid_out(doc, id)?;
        // A cell with no box now (not in the layout tree: a `<td>` in a
        // block, which Blitz does not wrap in an anonymous table) gets no
        // gutters either: grown by them, its empty box would be hit.
        if is_cell(doc, id) && self.in_layout_tree(doc, id) {
            if let Some(table) = table_of(doc, id) {
                if let Some(base) = self.table_gutter_base_cached(doc, table) {
                    let (gx, top, bottom) = row_gutters(doc, doc.get_node(id).and_then(|n| n.parent), base);
                    b.x -= gx;
                    b.y -= top;
                    b.width += 2.0 * gx;
                    b.height += top + bottom;
                    if let Some([ox, oy]) = &mut b.layout_origin {
                        *ox -= gx;
                        *oy -= top;
                    }
                }
            }
            return Some(b);
        }
        if doc.get_node(id).is_some_and(|node| node.is_split_inline()) {
            let mut r = self.inline_union(doc, id);
            if (b.width > 0.0 && b.height > 0.0) || (r.is_none() && (b.width > 0.0 || b.height > 0.0)) {
                let own = Rect::new(b.x, b.y, b.x + b.width, b.y + b.height);
                r = Some(r.map_or(own, |acc| acc.union(own)));
            }
            if let Some(r) = r {
                return Some(LayoutBox {
                    client_width: 0.0,
                    client_height: 0.0,
                    scroll_width: 0.0,
                    scroll_height: 0.0,
                    ..LayoutBox::from_rect(r, b.fixed)
                });
            }
        }
        if b.width != 0.0 || b.height != 0.0 {
            return Some(b);
        }
        let inside = display_inside(doc, id);
        if matches!(inside, Some(DisplayInside::TableColumn | DisplayInside::TableColumnGroup)) {
            return Some(self.column_track_box(doc, id).unwrap_or(b));
        }
        if is_row_or_group(inside) {
            if inside == Some(DisplayInside::TableRow) {
                if let Some(row) = self.row_track_box(doc, id) {
                    return Some(row);
                }
            }
            if let Some((r, layout_origin)) = self.children_union(doc, id) {
                return Some(LayoutBox { layout_origin, ..LayoutBox::from_rect(r, b.fixed) });
            }
            return Some(b);
        }
        if doc.get_node(id).is_some_and(|node| node.is_non_atomic_inline() || node.is_line_break()) {
            if let Some(r) = self.inline_union(doc, id) {
                return Some(LayoutBox {
                    client_width: 0.0,
                    client_height: 0.0,
                    scroll_width: 0.0,
                    scroll_height: 0.0,
                    ..LayoutBox::from_rect(r, b.fixed)
                });
            }
            // No fragment (an empty span among collapsed white space): a
            // zero box at the content-box origin of the nearest box around it,
            // pyro: the anonymous block laying it out where there is one (an
            // empty line between two blocks is where that block is).
            if let Some(anon) = self.anonymous_inline_root(doc, id) {
                if let Some(pb) = self.laid_out(doc, anon) {
                    let (x, y) = (pb.x + pb.border[3] + pb.padding[3], pb.y + pb.border[0] + pb.padding[0]);
                    return Some(LayoutBox { fixed: pb.fixed, ..LayoutBox::from_rect(Rect::new(x, y, x, y), pb.fixed) });
                }
            }
            let mut cur = doc.get_node(id).and_then(|n| n.parent);
            while let Some(p) = cur {
                if self.in_layout_tree(doc, p) {
                    let pb = self.laid_out(doc, p)?;
                    let (x, y) = (pb.x + pb.border[3] + pb.padding[3], pb.y + pb.border[0] + pb.padding[0]);
                    return Some(LayoutBox {
                        fixed: pb.fixed,
                        ..LayoutBox::from_rect(Rect::new(x, y, x, y), pb.fixed)
                    });
                }
                cur = doc.get_node(p).and_then(|n| n.parent);
            }
        }
        Some(b)
    }

    /// Rows have no Blitz box. Project their actual grid track instead of
    /// unioning cells, since a cell originating here may span later rows.
    fn row_track_box(&self, doc: &BaseDocument, id: NodeId) -> Option<LayoutBox> {
        if let Some(pieces) = self.row_or_group_pieces(doc, id, false) {
            if let Some(rect) = pieces.into_iter().reduce(|a, b| a.union(b)) {
                let table = table_of(doc, id)?;
                let (_, fixed) = self.transform(doc, table)?;
                return Some(LayoutBox::from_rect(rect, fixed));
            }
        }
        let table = table_of(doc, id)?;
        self.row_tracks_apply(doc, table)?;
        // Table/ancestor transforms are handled below. Keep the old child
        // projection for independently transformed row parts.
        let mut ancestor = id;
        while ancestor != table {
            let node = doc.get_node(ancestor)?;
            if transformed_table_part(node) {
                return None;
            }
            ancestor = node.parent?;
        }
        let element = doc.get_node(table)?.element_data()?;
        let blitz_dom::node::SpecialElementData::TableRoot(context) = &element.special_data else { return None };
        let generation = doc.root_node().tree().geometry_generation();
        let index = self
            .table_row_cache
            .borrow_mut()
            .row_index(generation, table, id, context.rows.iter().map(|r| r.node_id))?;
        let info = context.computed_grid_info.try_borrow().ok()?;
        let info = info.as_ref()?;
        // Oversized rowspans can create grid tracks without corresponding DOM
        // rows. In that case a single track is not the row's complete box;
        // preserve the existing cell-union projection instead.
        if info.rows.positions.len() > context.rows.len() {
            return None;
        }
        let row = info.rows.positions.get(index)?;
        let columns = row_columns_extent(
            doc,
            table,
            info.columns.positions.first().map(|c| c.start).zip(info.columns.positions.last().map(|c| c.end)),
        )?;
        let (transform, fixed) = self.transform(doc, table)?;
        let base = self.table_gutter_base_cached(doc, table);
        // (Moved by its own relative offset and its group's, as its cells are.)
        let offset = part_offset(doc, id);
        let top = context.grid_box.borrow().map_or(0.0, |(top, _)| f64::from(top));
        let local = row_track_local(doc, table, (top + row.start as f64, top + row.end as f64), columns, id, base, offset)?;
        Some(self.fragment_local_box(doc, table, local, fixed, transform))
    }

    fn fragment_local_box(&self, doc: &BaseDocument, table: NodeId, local: Rect, fixed: bool, transform: Affine) -> LayoutBox {
        if let Some(pieces) = self.column_rects_in(doc, table, false, false, Some(local)) {
            if let Some((&first, rest)) = pieces.split_first() {
                let union = rest.iter().copied().fold(first, |a, b| a.union(b));
                let mut b = LayoutBox::from_rect(union, fixed);
                if !rest.is_empty() {
                    b.layout_origin = Some([first.x0, first.y0]);
                }
                return b;
            }
        }
        LayoutBox::from_rect(transform.transform_rect_bbox(local), fixed)
    }

    fn column_track_box(&self, doc: &BaseDocument, id: NodeId) -> Option<LayoutBox> {
        let (table, local) = self.column_track_local(doc, id)?;
        let (transform, fixed) = self.transform(doc, table)?;
        Some(self.fragment_local_box(doc, table, local, fixed, transform))
    }

    /// The table of row or row group `id` and its tracks' rectangle in the table's coordinates.
    fn row_or_group_local(&self, doc: &BaseDocument, id: NodeId) -> Option<(NodeId, Rect)> {
        let table = table_of(doc, id)?;
        if !self.in_layout_tree(doc, table) {
            return None;
        }
        let mut ancestor = id;
        while ancestor != table {
            let node = doc.get_node(ancestor)?;
            if transformed_table_part(node) {
                return None;
            }
            ancestor = node.parent?;
        }
        let table_node = doc.get_node(table)?;
        let wm = table_node.primary_styles()?.writing_mode;
        let element = table_node.element_data()?;
        let blitz_dom::node::SpecialElementData::TableRoot(context) = &element.special_data else { return None };
        let info = context.computed_grid_info.try_borrow().ok()?;
        let info = info.as_ref()?;
        if info.rows.positions.len() > context.rows.len() {
            return None;
        }
        let row_id = (display_inside(doc, id) == Some(DisplayInside::TableRow)).then_some(id);
        let (first, last) = if let Some(rid) = row_id {
            let generation = doc.root_node().tree().geometry_generation();
            let index = self
                .table_row_cache
                .borrow_mut()
                .row_index(generation, table, rid, context.rows.iter().map(|r| r.node_id))?;
            let track = info.rows.positions.get(index)?;
            (track, track)
        } else {
            let mut tracks = context
                .rows
                .iter()
                .zip(&info.rows.positions)
                .filter_map(|(row, track)| (row.node_id == id || row.group == Some(id)).then_some(track));
            let first = tracks.next()?;
            let last = tracks.next_back().unwrap_or(first);
            (first, last)
        };
        let top = f64::from(context.grid_box.borrow().map_or(0.0, |(top, _)| top));
        let block_start = top + f64::from(first.start.min(last.start));
        let block_end = top + f64::from(first.end.max(last.end));
        let columns = row_columns_extent(
            doc,
            table,
            info.columns.positions.first().map(|c| c.start).zip(info.columns.positions.last().map(|c| c.end)),
        )?;
        let (gx, top_g, bottom_g) = self
            .table_gutter_base_cached(doc, table)
            .map(|b| row_gutters(doc, row_id, b))
            .unwrap_or((0.0, 0.0, 0.0));
        let offset = part_offset(doc, id);
        let local = if wm.is_vertical() {
            let table_size = doc.physical_unrounded_layout(table).size;
            let (x0, x1) = if wm.is_vertical_lr() {
                (block_start - top_g, block_end + bottom_g)
            } else {
                let w = f64::from(table_size.width);
                (w - (block_end + bottom_g), w - (block_start - top_g))
            };
            let (y0, y1) = if wm.is_bidi_ltr() {
                (columns.0 - gx, columns.1 + gx)
            } else {
                let h = f64::from(table_size.height);
                (h - (columns.1 + gx), h - (columns.0 - gx))
            };
            Rect::new(x0, y0, x1, y1) + offset
        } else {
            Rect::new(columns.0 - gx, block_start - top_g, columns.1 + gx, block_end + bottom_g) + offset
        };
        Some((table, local))
    }

    /// pyro: the pieces of table row or row group `id` cut at the column breaks the table's
    /// tracks span (or repeated in columns when `for_hit`).
    pub(crate) fn row_or_group_pieces(&self, doc: &BaseDocument, id: NodeId, for_hit: bool) -> Option<Vec<Rect>> {
        if !doc.has_multicol() || !is_row_or_group(display_inside(doc, id)) {
            return None;
        }
        let (table, local) = self.row_or_group_local(doc, id)?;
        self.column_rects_in(doc, table, for_hit, for_hit, Some(local))
    }

    /// The table of column or column group `id` and its tracks' rectangle in the table's coordinates.
    fn column_track_local(&self, doc: &BaseDocument, id: NodeId) -> Option<(NodeId, Rect)> {
        let table = table_of(doc, id)?;
        if !self.in_layout_tree(doc, table) {
            return None;
        }
        let table_node = doc.get_node(table)?;
        let element = table_node.element_data()?;
        let blitz_dom::node::SpecialElementData::TableRoot(context) = &element.special_data else { return None };
        let grid = context.computed_grid_info.try_borrow().ok()?;
        let grid = grid.as_ref()?;
        let mut tracks = context
            .columns
            .iter()
            .zip(&grid.columns.positions)
            .filter_map(|(column, track)| (column.node_id == id || column.group == Some(id)).then_some(track));
        let first = tracks.next()?;
        let last = tracks.next_back().unwrap_or(first);
        let top = context.grid_box.borrow().map_or(0.0, |(top, _)| top);
        let inline_start = f64::from(first.start.min(last.start));
        let inline_end = f64::from(first.end.max(last.end));
        let block_start = f64::from(top + grid.rows.positions.first()?.start);
        let block_end = f64::from(top + grid.rows.positions.last()?.end);
        let local = table_local_rect(doc, table, inline_start, inline_end, block_start, block_end)?;
        Some((table, local))
    }

    /// pyro: the pieces of table column or column group `id` cut at the column breaks the table's
    /// tracks span, one box per fragment of the table (WPT css-multicol `getclientrects-005`..`-007`).
    pub(crate) fn column_track_pieces(&self, doc: &BaseDocument, id: NodeId) -> Option<Vec<Rect>> {
        if !doc.has_multicol() {
            return None;
        }
        let (table, local) = self.column_track_local(doc, id)?;
        self.column_rects_in(doc, table, false, false, Some(local))
    }

    /// The checks of [`Geometry::row_track_box`] that depend on the table
    /// alone (`None`: no row of it is projected from its track).
    fn row_tracks_apply(&self, doc: &BaseDocument, table: NodeId) -> Option<()> {
        // A table out of the layout tree (in a cell made a block) keeps the context of its last
        // layout, which places no row now.
        if !self.in_layout_tree(doc, table) {
            return None;
        }
        Some(())
    }

    /// [`Geometry::children_union`] of a row group whose rows are all
    /// projected from their tracks ([`Geometry::row_track_box`]), reading
    /// the grid once for all of them instead of once per row (which scans
    /// the table's rows for the row's index: quadratic in the rows). `None`
    /// when a child is not such a row (the generic union applies); the
    /// result is otherwise what the generic union would be.
    fn group_rows_union(&self, doc: &BaseDocument, group: NodeId) -> Option<Option<(Rect, Option<[f64; 2]>)>> {
        if let Some(pieces) = self.row_or_group_pieces(doc, group, false) {
            if let Some((&first, rest)) = pieces.split_first() {
                let union = rest.iter().copied().fold(first, |a, b| a.union(b));
                let origin = (!rest.is_empty()).then_some([first.x0, first.y0]);
                return Some(Some((union, origin)));
            }
            return Some(None);
        }
        let table = table_of(doc, group)?;
        let has_anonymous_row = {
            let element = doc.get_node(table)?.element_data()?;
            let blitz_dom::node::SpecialElementData::TableRoot(context) = &element.special_data else { return None };
            context.rows.iter().any(|row| {
                row.group == Some(group) && doc.get_node(row.node_id).and_then(|r| r.parent) != Some(group)
            })
        };
        if has_anonymous_row {
            let (table, local) = self.row_or_group_local(doc, group)?;
            let (transform, _) = self.transform(doc, table)?;
            return Some(Some((transform.transform_rect_bbox(local), None)));
        }
        self.row_tracks_apply(doc, table)?;
        let node = doc.get_node(group)?;
        if transformed_table_part(node) || node.parent != Some(table) {
            return None;
        }
        let element = doc.get_node(table)?.element_data()?;
        let blitz_dom::node::SpecialElementData::TableRoot(context) = &element.special_data else { return None };
        let info = context.computed_grid_info.try_borrow().ok()?;
        let info = info.as_ref()?;
        if info.rows.positions.len() > context.rows.len() {
            return None;
        }
        let columns = row_columns_extent(
            doc,
            table,
            info.columns.positions.first().map(|c| c.start).zip(info.columns.positions.last().map(|c| c.end)),
        )?;
        let (transform, fixed) = self.transform(doc, table)?;
        let base = self.table_gutter_base_cached(doc, table);
        let unit = |v: f64| v.signum() * ((v.abs() * 64.0 + 0.01).trunc() / 64.0);
        let group_offset = part_offset(doc, group);
        let top = context.grid_box.borrow().map_or(0.0, |(top, _)| f64::from(top));
        let mut rows = context.rows.iter().enumerate().filter(|(_, row)| row.group == Some(group)).peekable();
        let mut acc: Option<Rect> = None;
        let mut first_origin: Option<[f64; 2]> = None;
        let mut fragmented = false;
        let mut add = |b: LayoutBox| {
            let (x, y, w, h) = (unit(b.x), unit(b.y), unit(b.width), unit(b.height));
            if w > 0.0 || h > 0.0 {
                let origin = b.layout_origin.map(|o| o.map(unit)).unwrap_or([x, y]);
                if first_origin.is_none() {
                    first_origin = Some(origin);
                }
                if b.layout_origin.is_some() {
                    fragmented = true;
                }
                let r = Rect::new(x, y, x + w, y + h);
                acc = Some(acc.map_or(r, |a| a.union(r)));
            }
        };
        for &c in &node.children {
            let Some(child) = doc.get_node(c) else { continue };
            if !child.is_element() {
                continue;
            }
            // The group's rows in the grid, in order: a row child the grid
            // placed is the next of them; one it did not (hidden) is read
            // as any other child.
            if rows.peek().is_some_and(|(_, row)| row.node_id == c) {
                let (index, _) = rows.next()?;
                if transformed_table_part(child) {
                    return None;
                }
                let track = info.rows.positions.get(index)?;
                // (The group's box moves with the group's relative offset alone, not its rows'.)
                if let Some(local) = row_track_local(doc, table, (top + track.start as f64, top + track.end as f64), columns, c, base, group_offset) {
                    add(self.fragment_local_box(doc, table, local, fixed, transform));
                }
            } else if let Some(b) = self.element_box(doc, c) {
                add(b);
            }
        }
        drop(add);
        if rows.next().is_some() {
            return None;
        }
        if acc.is_none() {
            if let Some(dom_idx) = context.row_groups.iter().position(|g| g.node_id == group) {
                if let Some(&(_, start_y, height)) =
                    context.empty_group_boxes.borrow().iter().find(|&&(idx, _, _)| idx == dom_idx)
                {
                    if height > 0.0 {
                        let grid_top = context.grid_box.borrow().map_or(0.0, |(top, _)| f64::from(top));
                        let local = Rect::new(
                            columns.0,
                            f64::from(start_y) + grid_top,
                            columns.1,
                            f64::from(start_y + height) + grid_top,
                        ) + group_offset;
                        let b = LayoutBox::from_rect(transform.transform_rect_bbox(local), fixed);
                        let (x, y, w, h) = (unit(b.x), unit(b.y), unit(b.width), unit(b.height));
                        if w > 0.0 || h > 0.0 {
                            acc = Some(Rect::new(x, y, x + w, y + h));
                        }
                    }
                }
            }
        }
        if acc.is_none() && display_inside(doc, group) == Some(DisplayInside::TableRowGroup) {
            let group_height = node
                .primary_styles()
                .and_then(|s| match s.get_height() {
                    style::values::computed::Size::LengthPercentage(lp) => lp.0.to_length().map(|l| l.px()),
                    _ => None,
                })
                .filter(|&h| h > 0.0);
            let first_empty_tbody = context.rows.is_empty()
                && doc
                    .get_node(table)
                    .and_then(|t| {
                        t.children
                            .iter()
                            .copied()
                            .find(|&c| display_inside(doc, c) == Some(DisplayInside::TableRowGroup))
                    })
                    == Some(group);
            if group_height.is_some() || first_empty_tbody {
                let l = doc.physical_unrounded_layout(table);
                let style = doc.get_node(table)?.primary_styles()?;
                let (border, padding) = (style.get_border(), style.get_padding());
                let zero = style::values::computed::Length::new(0.0);
                let bt = side(border.border_top_width.0, border.border_top_style)
                    + padding.padding_top.0.resolve(zero).px() as f64;
                let bb = side(border.border_bottom_width.0, border.border_bottom_style)
                    + padding.padding_bottom.0.resolve(zero).px() as f64;
                let (grid_top, grid_bottom) = match *context.grid_box.borrow() {
                    Some((top, height)) => (top as f64 + bt, (top + height) as f64 - bb),
                    None => (bt, l.size.height as f64 - bb - l.scrollbar_size.height as f64),
                };
                let bottom = group_height
                    .map(|h| (grid_top + h as f64).min(grid_bottom.max(grid_top)))
                    .unwrap_or(grid_bottom.max(grid_top));
                if bottom > grid_top {
                    let local = Rect::new(columns.0, grid_top, columns.1, bottom) + group_offset;
                    let b = LayoutBox::from_rect(transform.transform_rect_bbox(local), fixed);
                    let (x, y, w, h) = (unit(b.x), unit(b.y), unit(b.width), unit(b.height));
                    if w > 0.0 || h > 0.0 {
                        acc = Some(Rect::new(x, y, x + w, y + h));
                    }
                }
            }
        }
        if acc.is_none() {
            if let Some(dom_idx) = context.row_groups.iter().position(|g| g.node_id == group) {
                if let Some(&(_, start_y, _)) =
                    context.empty_group_boxes.borrow().iter().find(|&&(idx, _, _)| idx == dom_idx)
                {
                    let grid_top = context.grid_box.borrow().map_or(0.0, |(top, _)| f64::from(top));
                    let local = Rect::new(
                        columns.0,
                        f64::from(start_y) + grid_top,
                        columns.0,
                        f64::from(start_y) + grid_top,
                    ) + group_offset;
                    let b = LayoutBox::from_rect(transform.transform_rect_bbox(local), fixed);
                    let (x, y) = (unit(b.x), unit(b.y));
                    acc = Some(Rect::new(x, y, x, y));
                }
            }
        }
        Some(acc.map(|r| (r, fragmented.then_some(first_origin).flatten())))
    }

    /// Union of the (adjusted) boxes of a table part's children.
    fn children_union(&self, doc: &BaseDocument, id: NodeId) -> Option<(Rect, Option<[f64; 2]>)> {
        if display_inside(doc, id) != Some(DisplayInside::TableRow) {
            if let Some(union) = self.group_rows_union(doc, id) {
                return union;
            }
        }
        let node = doc.get_node(id)?;
        let mut acc: Option<Rect> = None;
        let mut first_origin: Option<[f64; 2]> = None;
        let mut fragmented = false;
        for &c in &node.children {
            if !doc.get_node(c).is_some_and(|n| n.is_element()) {
                continue;
            }
            let Some(b) = self.element_box(doc, c) else { continue };
            if b.width > 0.0 || b.height > 0.0 {
                if first_origin.is_none() {
                    first_origin = Some(b.layout_origin.unwrap_or([b.x, b.y]));
                }
                if b.layout_origin.is_some() {
                    fragmented = true;
                }
                acc = Some(acc.map_or(b.rect(), |a| a.union(b.rect())));
            }
        }
        acc.map(|r| (r, fragmented.then_some(first_origin).flatten()))
    }

    /// Union of the fragments of inline element `id` in its inline root's
    /// text layout (see [`Geometry::inline_items`]), each grown by the
    /// element's block-axis border and padding: its border box.
    /// pyro: the anonymous block that lays out inline element `id` (the first, for one split
    /// around blocks), if `id` is not laid out by a DOM ancestor.
    fn anonymous_inline_root(&self, doc: &BaseDocument, id: NodeId) -> Option<NodeId> {
        let (roots, is_anon) = find_inline_roots(doc, id)?;
        is_anon.then(|| roots.as_slice().first().copied()).flatten().filter(|&a| self.in_layout_tree(doc, a))
    }

    pub(crate) fn transition_inline_rect(
        &self,
        doc: &BaseDocument,
        id: NodeId,
        root: Option<NodeId>,
    ) -> Option<(Rect, Option<NodeId>)> {
        if Some(id) == root {
            return None;
        }
        let node = doc.get_node(id)?;
        let bounds = node.final_layout().size;
        if node.is_split_inline() {
            let mut rect = self.inline_union(doc, id);
            if let Some(lb) = self.laid_out(doc, id) {
                let own = Rect::new(lb.x, lb.y, lb.x + lb.width, lb.y + lb.height);
                rect = Some(rect.map_or(own, |r| r.union(own)));
            }
            rect.filter(|r| r.width() > 0.0 || r.height() > 0.0).map(|r| (r, None))
        } else if bounds.width == 0.0 && bounds.height == 0.0 {
            // pyro: when an inline participant lives in a single inline root, return its rect in
            // that inline root's local coordinates so ancestor transforms (e.g. `transform: scale(2)`
            // in WPT `inline-with-offset-from-containing-block`) are preserved on `::view-transition-group`.
            if let Some(root_id) = self.single_inline_root(doc, id) {
                if let Some((t, _)) = self.transform(doc, root_id) {
                    let inv = t.inverse();
                    if inv.is_finite() {
                        let (top, bottom) = inline_block_growth(doc, id);
                        let mut acc: Option<Rect> = None;
                        self.root_inline_items(doc, id, root_id, 0, &mut |origin, _, r| {
                            let local_origin = inv * origin;
                            let r = local_origin.transform_rect_bbox(Rect::new(r.x0, r.y0 - top, r.x1, r.y1 + bottom));
                            acc = Some(acc.map_or(r, |a| a.union(r)));
                        });
                        if let Some(r) = acc.filter(|r| r.width() > 0.0 || r.height() > 0.0) {
                            return Some((r, Some(root_id)));
                        }
                    }
                }
            }
            self.inline_union(doc, id).filter(|r| r.width() > 0.0 || r.height() > 0.0).map(|r| (r, None))
        } else {
            None
        }
    }

    fn single_inline_root(&self, doc: &BaseDocument, id: NodeId) -> Option<NodeId> {
        let (roots, _) = find_inline_roots(doc, id)?;
        let slice = roots.as_slice();
        (slice.len() == 1).then(|| slice[0])
    }

    pub(crate) fn inline_union(&self, doc: &BaseDocument, id: NodeId) -> Option<Rect> {
        let (top, bottom) = inline_block_growth(doc, id);
        let mut acc: Option<Rect> = None;
        self.inline_items(doc, id, &mut |origin, _, r| {
            let r = origin.transform_rect_bbox(Rect::new(r.x0, r.y0 - top, r.x1, r.y1 + bottom));
            acc = Some(acc.map_or(r, |a| a.union(r)));
        })?;
        acc
    }

    /// Calls `f` with each fragment of inline element `id` in its inline
    /// root's text layout: the transform from the root's text space to the
    /// document, the line index and the fragment in text space (CSS px).
    /// The fragments are the glyph runs (content area: the ascent and
    /// descent of the span's first font, as the lines round them) and atomic
    /// inlines inside the element, and the edges of the spans inside it
    /// (inline-axis margin, border and padding; its own without the margin).
    /// `None` when `id` has no inline root.
    fn inline_items(&self, doc: &BaseDocument, id: NodeId, f: &mut dyn FnMut(Affine, usize, Rect)) -> Option<()> {
        let (roots, _) = find_inline_roots(doc, id)?;
        // Line indices go on from one root to the next.
        let mut lines = 0;
        for &root_id in roots.as_slice() {
            lines += self.root_inline_items(doc, id, root_id, lines, f).unwrap_or(0);
        }
        Some(())
    }

    /// The fragments of inline element `id` in the inline layout of `root_id` (see
    /// [`Self::inline_items`]), its lines numbered from `first_line`; how many lines it has.
    fn root_inline_items(
        &self,
        doc: &BaseDocument,
        id: NodeId,
        root_id: NodeId,
        first_line: usize,
        f: &mut dyn FnMut(Affine, usize, Rect),
    ) -> Option<usize> {
        let root = doc.get_node(root_id)?;
        let text = root.element_data()?.inline_layout_data.as_ref()?;
        let (t, _) = self.transform(doc, root_id)?;
        let line_origin = line_box_origin(doc, root_id, text);
        let origin = t * line_origin;
        let scale = text.layout.scale() as f64;
        // pyro: lines in a multi-column container's columns.
        let columns = line_column_shift(doc, root_id);
        // The offset in the text of the newline of `id`, when it is a `<br>` of this root.
        let br_offset = text.br_offsets.iter().find(|&&(_, n)| n == id).map(|&(offset, _)| offset);
        let generation = doc.root_node().tree().geometry_generation();
        let long = text.text.len() >= INDEXED_INLINE_TEXT;
        // (A `<br>`'s rect is not a fragment of the layout: only the walk below makes it.)
        let indexed = long || (br_offset.is_none() && {
            let mut cache = self.inline_cache.borrow_mut();
            if cache.generation != generation {
                cache.roots.clear();
                cache.asked.clear();
                cache.generation = generation;
            }
            if cache.asked.len() >= 4096 {
                cache.asked.clear();
            }
            !cache.asked.insert(root_id)
        });
        let inline_parent = |n: NodeId| {
            let p = doc.get_node(n)?.parent?;
            if doc.get_node(p).is_some_and(|pn| pn.interest_button() == Some(n)) {
                doc.get_node(p)?.parent
            } else {
                Some(p)
            }
        };
        if indexed {
            let key = (std::ptr::from_ref::<blitz_dom::node::TextLayout>(text) as usize, text.layout.len(), origin.as_coeffs().map(f64::to_bits));
            let cached = {
                let mut cache = self.inline_cache.borrow_mut();
                if cache.generation != generation {
                    cache.roots.clear();
                    cache.asked.clear();
                    cache.generation = generation;
                }
                cache
                    .roots
                    .get(&root_id)
                    .and_then(|r| (r.layout == key).then(|| r.clone()))
            };
            let indexed = cached.unwrap_or_else(|| {
                let mut items: Vec<IndexedItem> = Vec::new();
                let mut by_element: Vec<(NodeId, u32)> = Vec::new();
                for (index, line) in text.layout.lines().enumerate() {
                    let mut origin = origin * line_slot(doc, root_id, &line.metrics(), scale);
                    if let Some(shift) = &columns {
                        let top = line_block_start(doc, root_id, line_origin, &line.metrics(), scale);
                        origin = shift(top) * origin;
                    }
                    let phantom = line.metrics().advance == 0.0
                        && !line.items().any(|item| matches!(item, parley::PositionedLayoutItem::InlineBox(b) if !b.kind.is_span_edge() || b.width > 0.0));
                    for item in line.items() {
                        let (start, mut r) = inline_item_rect(&line, &item, scale, text.layout.is_rtl());
                        if phantom {
                            r.x1 = r.x0;
                            r.y1 = r.y0;
                        }
                        let scaled = |r: Rect| Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale);
                        let ancestor = match &item {
                            parley::PositionedLayoutItem::InlineBox(b) if !b.kind.is_span_edge() && !phantom => {
                                let (top, bottom) = line.span_box_area(b.style_index);
                                Rect::new(r.x0, top as f64, r.x1, bottom as f64)
                            }
                            _ => r,
                        };
                        let slot = items.len() as u32;
                        // The element the fragment starts in and its ancestors below the root.
                        let mut cur = start;
                        while let Some(n) = cur.filter(|&n| n != root_id) {
                            by_element.push((n, slot));
                            cur = inline_parent(n);
                        }
                        items.push(IndexedItem {
                            start,
                            origin: inline_item_origin(doc, root_id, start, text, t, origin),
                            line: index,
                            rect: scaled(ancestor),
                            own_rect: scaled(span_edge_box(doc, &item, r, scale)),
                        });
                    }
                    if !text.annotations.is_empty() {
                        for (ann_id, r) in blitz_paint::ruby_annotation_rects(&line, &text.annotations, &text.text, doc, scale) {
                            let scaled = Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale);
                            let slot = items.len() as u32;
                            by_element.push((ann_id, slot));
                            items.push(IndexedItem {
                                start: Some(ann_id),
                                origin: inline_item_origin(doc, root_id, Some(ann_id), text, t, origin),
                                line: index,
                                rect: scaled,
                                own_rect: scaled,
                            });
                        }
                    }
                }
                by_element.sort_by_key(|&(n, _)| n.as_u64());
                INLINE_INDEX_BUILDS.with(|c| c.set(c.get() + 1));
                let built = std::rc::Rc::new(IndexedRoot { layout: key, lines: text.layout.len(), items, by_element });
                let mut cache = self.inline_cache.borrow_mut();
                if cache.roots.len() >= INLINE_ROOTS && !cache.roots.contains_key(&root_id) {
                    cache.roots.clear();
                }
                cache.roots.insert(root_id, built.clone());
                built
            });
            let start = indexed.by_element.partition_point(|&(n, _)| n.as_u64() < id.as_u64());
            for &(n, slot) in &indexed.by_element[start..] {
                if n != id {
                    break;
                }
                let item = &indexed.items[slot as usize];
                f(item.origin, first_line + item.line, if item.start == Some(id) { item.own_rect } else { item.rect });
            }
            return Some(indexed.lines);
        }
        INLINE_WALKS.with(|c| c.set(c.get() + 1));
        // Whether `start` is `id` or inside it (below the root).
        let within = |start: Option<NodeId>| {
            let mut cur = start;
            while let Some(n) = cur {
                if n == id {
                    return true;
                }
                if n == root_id {
                    return false;
                }
                cur = inline_parent(n);
            }
            false
        };
        for (index, line) in text.layout.lines().enumerate() {
            let mut origin = origin * line_slot(doc, root_id, &line.metrics(), scale);
            if let Some(shift) = &columns {
                let top = line_block_start(doc, root_id, line_origin, &line.metrics(), scale);
                origin = shift(top) * origin;
            }
            let phantom = line.metrics().advance == 0.0
                && !line.items().any(|item| matches!(item, parley::PositionedLayoutItem::InlineBox(b) if !b.kind.is_span_edge() || b.width > 0.0));
            for item in line.items() {
                let (start, mut r) = inline_item_rect(&line, &item, scale, text.layout.is_rtl());
                if phantom {
                    r.x1 = r.x0;
                    r.y1 = r.y0;
                }
                if within(start) {
                    let origin = inline_item_origin(doc, root_id, start, text, t, origin);
                    if start == Some(id) {
                        r = span_edge_box(doc, &item, r, scale);
                    } else if !phantom {
                        if let parley::PositionedLayoutItem::InlineBox(b) = &item {
                            if !b.kind.is_span_edge() {
                                let (top, bottom) = line.span_box_area(b.style_index);
                                r.y0 = top as f64;
                                r.y1 = bottom as f64;
                            }
                        }
                    }
                    f(origin, first_line + index, Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale));
                }
            }
            if !text.annotations.is_empty() {
                for (ann_id, r) in blitz_paint::ruby_annotation_rects(&line, &text.annotations, &text.text, doc, scale) {
                    if ann_id == id {
                        let origin = inline_item_origin(doc, root_id, Some(ann_id), text, t, origin);
                        f(origin, first_line + index, Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale));
                    }
                }
            }
            // pyro: a `<br>` has the rect of its line's end: no inline size, the content area's block
            // size, where the line's content ends in the paragraph's direction (CSSOM View
            // `getClientRects`; Chromium: `200,100,0x19` for a `<br>` alone in a 200px `direction:
            // rtl` block, `181,200,19x0` in `vertical-rl`; WPT cssom-view `getClientRects-br-*`).
            if let Some(offset) = br_offset {
                let range = line.text_range();
                if range.start <= offset && offset < range.end.max(range.start + 1) {
                    let mut rect = None;
                    for item in line.items() {
                        let parley::PositionedLayoutItem::GlyphRun(run) = &item else { continue };
                        let (start, r) = inline_item_rect(&line, &item, scale, text.layout.is_rtl());
                        // (Visual order: the newline, last in the text, is first in a right-to-left run.)
                        let mut x = run.offset() as f64;
                        let mut matched = false;
                        for cluster in run.visual_clusters() {
                            if cluster.text_range().contains(&offset) {
                                matched = true;
                                break;
                            }
                            x += cluster.advance() as f64;
                        }
                        if matched {
                            rect = Some((inline_item_origin(doc, root_id, start, text, t, origin), Rect::new(x, r.y0, x, r.y1)));
                            break;
                        }
                    }
                    let (origin, r) = rect.unwrap_or_else(|| {
                        // (A line with no glyph run: its content's end from the line's metrics.)
                        let m = line.metrics();
                        let x = if text.layout.is_rtl() { m.offset as f64 } else { (m.offset + m.advance) as f64 };
                        (origin, Rect::new(x, m.block_min_coord as f64, x, m.block_max_coord as f64))
                    });
                    f(origin, first_line + index, Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale));
                }
            }
            if !text.annotations.is_empty() {
                for (ann_id, r) in blitz_paint::ruby_annotation_rects(&line, &text.annotations, &text.text, doc, scale) {
                    if ann_id == id {
                        let origin = inline_item_origin(doc, root_id, Some(ann_id), text, t, origin);
                        f(origin, first_line + index, Rect::new(r.x0 / scale, r.y0 / scale, r.x1 / scale, r.y1 / scale));
                    }
                }
            }
        }
        Some(text.layout.len())
    }

    /// `id`'s CSS boxes as quads (CDP `DOM.getBoxModel`/`getContentQuads`),
    /// document coordinates. A box under a transform other than a
    /// translation maps its own border box through the transforms of its
    /// containing-block chain (the points, not their bounding box, as
    /// Chromium's quads); other boxes keep [`Geometry::element_box`]. An
    /// inline box wrapping lines gets one quad per line: its fragments on
    /// that line (its start and end edges among them), grown by its
    /// vertical border and padding.
    pub(crate) fn element_quads(&self, doc: &BaseDocument, id: NodeId) -> Option<BoxQuads> {
        let node = doc.get_node(id)?;
        let style = node.primary_styles();
        // Margins as laid out; an inline box's from its style (its block
        // margins do not apply, as Chromium reports them).
        let side = |v: &style::values::computed::LengthPercentage| {
            v.resolve(style::values::computed::Length::new(0.0)).px() as f64
        };
        if matches!(display_inside(doc, id), Some(DisplayInside::TableColumn | DisplayInside::TableColumnGroup))
            || is_row_or_group(display_inside(doc, id))
        {
            let e = self.element_box(doc, id)?;
            let pieces = if is_row_or_group(display_inside(doc, id)) {
                self.row_or_group_pieces(doc, id, false)
            } else {
                self.column_track_pieces(doc, id)
            }
            .filter(|p| p.len() > 1);
            return Some(BoxQuads {
                border: quad(Affine::IDENTITY, e.rect()),
                transformed: false,
                border_widths: e.border,
                padding: e.padding,
                margin: [0.0; 4],
                width: e.width,
                height: e.height,
                fragments: pieces.map_or_else(Vec::new, |p| p.iter().map(|&r| quad(Affine::IDENTITY, r)).collect()),
                fixed: e.fixed,
            });
        }
        let is_split = node.is_split_inline();
        if !self.in_layout_tree(doc, id) || is_split {
            if let Some(style) = style {
                let (b, p, m) = (style.get_border(), style.get_padding(), style.get_margin());
                let border = [
                    used_border(&b.border_top_width, b.border_top_style),
                    used_border(&b.border_right_width, b.border_right_style),
                    used_border(&b.border_bottom_width, b.border_bottom_style),
                    used_border(&b.border_left_width, b.border_left_style),
                ];
                let padding =
                    [side(&p.padding_top.0), side(&p.padding_right.0), side(&p.padding_bottom.0), side(&p.padding_left.0)];
                let margin_side = |v: &style::values::computed::Margin| match v {
                    style::values::generics::length::GenericMargin::LengthPercentage(lp) => side(lp),
                    _ => 0.0,
                };
                let margin = [0.0, margin_side(&m.margin_right), 0.0, margin_side(&m.margin_left)];
                let mut lines: Vec<(Affine, Rect)> = Vec::new();
                let mut last_line = usize::MAX;
                let push_line = |lines: &mut Vec<(Affine, Rect)>, last_line: &mut usize, origin: Affine, line: usize, r: Rect| {
                    if line == *last_line {
                        if let Some((first_origin, acc)) = lines.last_mut() {
                            let [_, _, _, _, first_x, first_y] = first_origin.as_coeffs();
                            let [_, _, _, _, x, y] = origin.as_coeffs();
                            let delta = first_origin.inverse() * kurbo::Point::new(x, y);
                            let shifted = if x == first_x && y == first_y { r } else { r + delta.to_vec2() };
                            *acc = acc.union(shifted);
                        }
                    } else {
                        *last_line = line;
                        lines.push((origin, r));
                    }
                };
                let collect_ok = if is_split {
                    if let Some((roots, _)) = find_inline_roots(doc, id) {
                        let mut line_base = 0;
                        for &root_id in roots.as_slice() {
                            let before = lines.len();
                            let added = self
                                .root_inline_items(doc, id, root_id, line_base, &mut |origin, line, r| {
                                    push_line(&mut lines, &mut last_line, origin, line, r);
                                })
                                .unwrap_or(0);
                            line_base += added;
                            if lines.len() == before && doc.get_node(root_id).is_some_and(|n| n.is_split_edge()) {
                                if let Some(pb) = self.laid_out(doc, root_id) {
                                    let (x, y) = (pb.x + pb.border[3] + pb.padding[3], pb.y + pb.border[0] + pb.padding[0]);
                                    last_line = usize::MAX;
                                    lines.push((Affine::IDENTITY, Rect::new(x, y, x, y)));
                                }
                            }
                        }
                        lines.len() >= 2
                    } else {
                        false
                    }
                } else {
                    self.inline_items(doc, id, &mut |origin, line, r| {
                        push_line(&mut lines, &mut last_line, origin, line, r);
                    })
                    .is_some()
                };
                if collect_ok {
                    let count = lines.len();
                    let fragments: Vec<[f64; 8]> = lines
                        .into_iter()
                        .map(|(origin, r)| {
                            let r = Rect::new(r.x0, r.y0 - border[0] - padding[0], r.x1, r.y1 + border[2] + padding[2]);
                            quad(origin, r)
                        })
                        .collect();
                    if let Some(bounds) = fragments.iter().map(quad_bounds).reduce(|a, b| a.union(b)) {
                        let fixed = self.transform(doc, id).is_some_and(|(_, fixed)| fixed);
                        return Some(BoxQuads {
                            border: quad(Affine::IDENTITY, bounds),
                            transformed: false,
                            border_widths: border,
                            padding,
                            margin,
                            width: bounds.width(),
                            height: bounds.height(),
                            fragments: if count > 1 { fragments } else { Vec::new() },
                            fixed,
                        });
                    }
                }
            }
            if !self.in_layout_tree(doc, id) {
                return None;
            }
        }
        let l = doc.physical_unrounded_layout(id);
        let margin = [l.margin.top, l.margin.right, l.margin.bottom, l.margin.left].map(f64::from);
        let (t, fixed) = self.transform(doc, id)?;
        let [a, b, c, d, _, _] = t.as_coeffs();
        let translation_only = a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0;
        if translation_only || is_cell(doc, id) || is_table_part(doc, id) || matches!(display_inside(doc, id), Some(DisplayInside::TableColumn | DisplayInside::TableColumnGroup)) {
            let e = self.element_box(doc, id)?;
            // pyro: a box split by column breaks has a quad per piece.
            let pieces = if matches!(display_inside(doc, id), Some(DisplayInside::TableColumn | DisplayInside::TableColumnGroup)) {
                self.column_track_pieces(doc, id)
            } else if is_row_or_group(display_inside(doc, id)) {
                self.row_or_group_pieces(doc, id, false)
            } else {
                self.columns_pieces(doc, id)
            }
            .filter(|p| p.len() > 1);
            return Some(BoxQuads {
                border: quad(Affine::IDENTITY, e.rect()),
                transformed: false,
                border_widths: e.border,
                padding: e.padding,
                margin,
                width: e.width,
                height: e.height,
                fragments: pieces.map_or_else(Vec::new, |p| p.iter().map(|&r| quad(Affine::IDENTITY, r)).collect()),
                fixed: e.fixed,
            });
        }
        let (w, h) = (l.size.width as f64, l.size.height as f64);
        // A box in a plane drawn through a perspective is where paint draws it (its corners
        // through the homography, as `laid_out` bounds them), not where the 2D chain stands in.
        let projected = self.projective(doc, id).and_then(|hm| {
            let m = hm.0;
            let mut q = [0.0; 8];
            for (i, (x, y)) in [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].into_iter().enumerate() {
                let z = m[6] * x + m[7] * y + m[8];
                // (A corner behind the viewer has no place on screen.)
                if z < 1e-6 {
                    return None;
                }
                q[2 * i] = (m[0] * x + m[1] * y + m[2]) / z;
                q[2 * i + 1] = (m[3] * x + m[4] * y + m[5]) / z;
            }
            Some(q)
        });
        Some(BoxQuads {
            border: projected.unwrap_or_else(|| quad(t, Rect::new(0.0, 0.0, w, h))),
            transformed: true,
            border_widths: [l.border.top, l.border.right, l.border.bottom, l.border.left].map(f64::from),
            padding: [l.padding.top, l.padding.right, l.padding.bottom, l.padding.left].map(f64::from),
            margin,
            width: w,
            height: h,
            fragments: Vec::new(),
            fixed,
        })
    }
}

/// An element's CSS boxes as quads (see [`Geometry::element_quads`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoxQuads {
    /// Border box: four (x, y) points clockwise from the top-left corner.
    pub border: [f64; 8],
    /// A transform other than a translation applies.
    pub transformed: bool,
    /// Border, padding and margin widths: top, right, bottom, left.
    pub border_widths: [f64; 4],
    pub padding: [f64; 4],
    pub margin: [f64; 4],
    /// Untransformed border box size.
    pub width: f64,
    pub height: f64,
    /// One border-box quad per line of an inline box over several lines, or per piece of a box
    /// split by column breaks.
    pub fragments: Vec<[f64; 8]>,
    pub fixed: bool,
}

pub(crate) fn inline_item_origin(
    doc: &BaseDocument, root: NodeId, start: Option<NodeId>, text: &blitz_dom::node::TextLayout,
    placement: Affine, origin: Affine,
) -> Affine {
    if let Some(start) = start.filter(|_| text.relative_spans) {
        let (dx, dy) = doc.inline_span_offset(start, root, false);
        let [a, b, c, d, _, _] = placement.as_coeffs();
        let (dx, dy) = (f64::from(dx), f64::from(dy));
        Affine::translate((a * dx + c * dy, b * dx + d * dy)) * origin
    } else {
        origin
    }
}

/// One item of `line` in its inline root's text space (device px): the
/// node it belongs to (a glyph run's text node or innermost element, an
/// inline box's element, a span edge's span) and its fragment rect.
///
/// `rtl`: the layout's paragraphs are right-to-left (`Layout::is_rtl`), so white space hanging at a
/// line's end is at its left.
pub(crate) fn inline_item_rect(
    line: &parley::Line<'_, blitz_dom::node::TextBrush>,
    item: &parley::PositionedLayoutItem<'_, blitz_dom::node::TextBrush>,
    scale: f64,
    rtl: bool,
) -> (Option<NodeId>, Rect) {
    match item {
        parley::PositionedLayoutItem::GlyphRun(run) => {
            // The content area of the span the run is in: the ascent and
            // descent of its first font in whole CSS pixels, as Chromium's
            // font metrics and Parley's quantized lines round them (18px SF:
            // 17 + 4, not 21.1875), whatever font the run fell back to,
            // trimmed by `text-box-trim` (`span_box_area`).
            let (top, bottom) = line.span_box_area(run.style_index());
            let mut x = run.offset() as f64;
            // Chromium's text fragments are their advance ceiled to a layout
            // unit (1/64 px).
            let mut x1 = x + ((run.advance() as f64 / scale * 64.0 - 0.01).ceil() / 64.0) * scale;
            // Collapsible white space hanging at the line's end is in no fragment; preserved
            // and ideographic spaces that hang are content (`LineMetrics::collapsed_advance`).
            let metrics = line.metrics();
            if rtl && metrics.collapsed_advance > 0.0 {
                // pyro: in a right-to-left paragraph it is at the line's left end, at the
                // paragraph's level (UAX #9 L1), whatever the level of the text before it.
                let hung = (metrics.inline_min_coord + metrics.offset + metrics.hanging_advance) as f64
                    - (metrics.hanging_advance - metrics.collapsed_advance) as f64;
                x = x.max(hung).min(x1);
            } else if !run.run().is_rtl() && metrics.collapsed_advance > 0.0 {
                x1 = x1.min((metrics.offset + metrics.advance - metrics.collapsed_advance) as f64).max(x);
            }
            (Some(run.style().brush.id), Rect::new(x, top as f64, x1, bottom as f64))
        }
        parley::PositionedLayoutItem::InlineBox(b) => (
            Some(NodeId::from_u64(b.id)),
            Rect::new(b.x as f64, b.y as f64, (b.x + b.width) as f64, (b.y + b.height) as f64),
        ),
    }
}

/// The part of `r`, the rect of line item `item` (device px), that is in the
/// border box of the span the item belongs to: an edge of the span without
/// its margin; any other item whole.
pub(crate) fn span_edge_box(
    doc: &BaseDocument,
    item: &parley::PositionedLayoutItem<'_, blitz_dom::node::TextBrush>,
    r: Rect,
    scale: f64,
) -> Rect {
    use style::values::generics::length::GenericMargin;
    let parley::PositionedLayoutItem::InlineBox(b) = item else { return r };
    if !b.kind.is_span_edge() {
        return r;
    }
    let Some(style) = doc.get_node(NodeId::from_u64(b.id)).and_then(|n| n.primary_styles()) else { return r };
    let margin = |v: &style::values::computed::Margin| match v {
        GenericMargin::LengthPercentage(v) => v.resolve(style::values::computed::Length::new(0.0)).px() as f64 * scale,
        _ => 0.0,
    };
    let rtl = style.clone_direction() == style::computed_values::direction::T::Rtl;
    if (b.kind == parley::InlineBoxKind::SpanStart) != rtl {
        Rect::new(r.x0 + margin(&style.get_margin().margin_left), r.y0, r.x1, r.y1)
    } else {
        Rect::new(r.x0, r.y0, r.x1 - margin(&style.get_margin().margin_right), r.y1)
    }
}

/// The block-axis border and padding (CSS px) an inline element's fragments
/// grow by to its border box: before and after them.
pub(crate) fn inline_block_growth(doc: &BaseDocument, id: NodeId) -> (f64, f64) {
    let Some(style) = doc.get_node(id).and_then(|n| n.primary_styles()) else { return (0.0, 0.0) };
    let side = |v: &style::values::computed::LengthPercentage| {
        v.resolve(style::values::computed::Length::new(0.0)).px() as f64
    };
    let (b, p) = (style.get_border(), style.get_padding());
    (
        used_border(&b.border_top_width, b.border_top_style) + side(&p.padding_top.0),
        used_border(&b.border_bottom_width, b.border_bottom_style) + side(&p.padding_bottom.0),
    )
}

/// A border side's used width in CSS px: none where the side has no style.
fn used_border(width: &style::values::computed::BorderSideWidth, style: style::values::computed::BorderStyle) -> f64 {
    if style.none_or_hidden() { 0.0 } else { width.0.to_f64_px() }
}

/// The inline root's line coordinates (x inline, y block, in CSS px from the first line box) in
/// its border box. A vertical writing mode turns them a quarter clockwise; lines of `vertical-lr`
/// are then each rotated within their slot (see [`line_slot`]).
pub(crate) fn line_box_origin(doc: &BaseDocument, id: NodeId, text: &blitz_dom::node::TextLayout) -> Affine {
    let l = doc.physical_unrounded_layout(id);
    // pyro: after the start-edge classic scrollbar gutters (`Node::content_box_origin`).
    // pyro: inside the classic scrollbar gutters (`Node::gutter_insets`).
    let (gl, gt, gr, gb) = doc.get_node(id).map_or((0.0, 0.0, 0.0, 0.0), |n| {
        let g = n.gutter_insets();
        (g.left, g.top, g.right, g.bottom)
    });
    let (left, top) = ((l.border.left + l.padding.left + gl) as f64, (l.border.top + l.padding.top + gt) as f64);
    let block_offset = text.block_offset as f64;
    match doc.get_node(id).and_then(|n| n.vertical_block_axis()) {
        None => Affine::translate((left, top + block_offset)),
        // `sideways-lr`: a quarter counterclockwise, up from the content box's bottom.
        Some(true) if sideways_lr(doc, id) => {
            let bottom = (l.size.height - l.border.bottom - l.padding.bottom - gb) as f64;
            Affine::new([0.0, -1.0, 1.0, 0.0, left + block_offset, bottom])
        }
        Some(true) => Affine::new([0.0, 1.0, -1.0, 0.0, left + block_offset, top]),
        Some(false) => {
            let right = (l.size.width - l.border.right - l.padding.right - gr) as f64;
            Affine::new([0.0, 1.0, -1.0, 0.0, right - block_offset, top])
        }
    }
}

/// What moves a line (CSS px) to its slot in [`line_box_origin`]'s coordinates.
pub(crate) fn line_slot(doc: &BaseDocument, id: NodeId, metrics: &parley::layout::LineMetrics, scale: f64) -> Affine {
    match doc.get_node(id).and_then(|n| n.vertical_block_axis()) {
        Some(true) if !sideways_lr(doc, id) => {
            Affine::translate((0.0, -((metrics.block_min_coord + metrics.block_max_coord) as f64) / scale))
        }
        _ => Affine::IDENTITY,
    }
}

/// pyro: the block-start edge of a line in `id`'s physical coordinates, for [`line_column_shift`].
pub(crate) fn line_block_start(
    doc: &BaseDocument,
    id: NodeId,
    line_origin: Affine,
    metrics: &parley::layout::LineMetrics,
    scale: f64,
) -> kurbo::Point {
    let slot = line_slot(doc, id, metrics, scale);
    let y = match doc.get_node(id).and_then(|n| n.vertical_block_axis()) {
        Some(true) if !sideways_lr(doc, id) => metrics.block_max_coord as f64 / scale,
        _ => metrics.block_min_coord as f64 / scale,
    };
    (line_origin * slot) * kurbo::Point::new(0.0, y)
}

/// Whether `id`'s lines are `sideways-lr`'s: turned counterclockwise, their line-over side on the left
/// (blitz-paint's `draw_vertical_inline_layout`).
fn sideways_lr(doc: &BaseDocument, id: NodeId) -> bool {
    doc.get_node(id)
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| s.writing_mode.contains(style::logical_geometry::WritingMode::WRITING_MODE_SIDEWAYS_LR))
}

/// `r`'s corners through `t`, clockwise from the top-left one.
fn quad(t: Affine, r: Rect) -> [f64; 8] {
    let p = [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)].map(|(x, y)| t * kurbo::Point::new(x, y));
    [p[0].x, p[0].y, p[1].x, p[1].y, p[2].x, p[2].y, p[3].x, p[3].y]
}

fn quad_bounds(q: &[f64; 8]) -> Rect {
    let xs = [q[0], q[2], q[4], q[6]];
    let ys = [q[1], q[3], q[5], q[7]];
    let min = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
    let max = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
    Rect::new(min(xs), min(ys), max(xs), max(ys))
}

/// One word of a text node on a line (or the part of it in one glyph run):
/// its content area in document CSS px (viewport ones inside a fixed box).
#[derive(Clone, Debug, PartialEq)]
pub struct TextWord {
    pub node: NodeId,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub fixed: bool,
    pub vertical_edges: bool,
    /// UTF-16 offsets and their document coordinate on the physical inline axis.
    pub edges: Vec<(u32, f64)>,
}

impl Geometry {
    pub(crate) fn overflowing_text_hits(&self, doc: &BaseDocument, id: NodeId, border: Rect) -> Vec<Rect> {
        let Some(node) = doc.get_node(id) else { return Vec::new() };
        if !node.children.iter().any(|&child| doc.get_node(child).is_some_and(|child| child.is_text_node())) {
            return Vec::new();
        }
        let Some(style) = node.primary_styles() else { return Vec::new() };
        let clips_x = style.clone_overflow_x() != style::values::computed::Overflow::Visible;
        let clips_y = style.clone_overflow_y() != style::values::computed::Overflow::Visible;
        if clips_x && clips_y { return Vec::new(); }
        let mut words = Vec::new();
        self.root_words(doc, id, &mut words);
        for &root in &node.anonymous_blocks {
            self.root_words(doc, root, &mut words);
        }
        words.into_iter().filter(|word| doc.get_node(word.node).is_some_and(|text| text.parent == Some(id)))
            .filter_map(|word| {
                let mut rect = Rect::new(word.x, word.y, word.x + word.width, word.y + word.height);
                if clips_x { rect.x0 = rect.x0.max(border.x0); rect.x1 = rect.x1.min(border.x1); }
                if clips_y { rect.y0 = rect.y0.max(border.y0); rect.y1 = rect.y1.min(border.y1); }
                (rect.width() > 0.0 && rect.height() > 0.0 && rect.intersect(border) != rect).then_some(rect)
            }).collect()
    }

    /// Every word laid out in the document's inline formatting contexts, in
    /// layout order.
    pub(crate) fn text_words(&self, doc: &BaseDocument) -> Vec<TextWord> {
        let mut out = Vec::new();
        for (id, node) in doc.tree().iter() {
            if node.flags.is_inline_root() {
                self.root_words_with(doc, id, &mut |w| out.push(w));
            }
        }
        out
    }

    pub(crate) fn visit_text_words(&self, doc: &BaseDocument, mut on_word: impl FnMut(TextWord)) {
        for (id, node) in doc.tree().iter() {
            if node.flags.is_inline_root() {
                self.root_words_with(doc, id, &mut on_word);
            }
        }
    }

    fn subtree_word_roots(&self, doc: &BaseDocument, within: NodeId) -> Vec<NodeId> {
        let mut roots = Vec::new();
        // The context `within` lies in when it is inline content (or no box,
        // `display: contents`): the nearest ancestor that is an inline root,
        // or that wraps inline content in anonymous blocks (all of them).
        let boxless = doc
            .get_node(within)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| s.clone_display().is_inline_flow() || s.clone_display().is_contents());
        let mut cur = doc.get_node(within).and_then(|n| n.parent).filter(|_| boxless);
        while let Some(r) = cur {
            let Some(n) = doc.get_node(r) else { break };
            if n.flags.is_inline_root() {
                roots.push(r);
                break;
            }
            if !n.anonymous_blocks.is_empty() {
                roots.extend(n.anonymous_blocks.iter().copied());
                break;
            }
            cur = n.parent;
        }
        // The contexts inside it: inline roots, and the anonymous blocks
        // wrapping inline children.
        let mut stack = vec![within];
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else { continue };
            if !node.is_element() {
                continue;
            }
            if node.flags.is_inline_root() {
                roots.push(id);
            }
            roots.extend(node.anonymous_blocks.iter().copied());
            stack.extend(node.children.iter().copied());
        }
        // `text_words`' order: the slab's.
        roots.sort_unstable_by_key(|id| id.as_u64() as u32);
        roots.dedup();
        roots
    }

    /// The words [`Geometry::text_words`] reports for the text nodes in
    /// `within`'s subtree, in the same order, with others: the words of the
    /// inline formatting contexts inside it (in the flat tree pyro-dom mirrors,
    /// where a slotted node lies below its host) and of the one it lies in.
    /// Only those contexts are read, not the document.
    pub(crate) fn subtree_words(&self, doc: &BaseDocument, within: NodeId) -> Vec<TextWord> {
        let mut out = Vec::new();
        for id in self.subtree_word_roots(doc, within) {
            self.root_words_with(doc, id, &mut |w| out.push(w));
        }
        out
    }

    pub(crate) fn visit_subtree_words(&self, doc: &BaseDocument, within: NodeId, mut on_word: impl FnMut(TextWord)) {
        for id in self.subtree_word_roots(doc, within) {
            self.root_words_with(doc, id, &mut on_word);
        }
    }

    /// The words of inline formatting context `id` (nothing when it is not
    /// one laid out now), appended to `out`.
    fn root_words(&self, doc: &BaseDocument, id: NodeId, out: &mut Vec<TextWord>) {
        self.root_words_with(doc, id, &mut |w| out.push(w));
    }

    fn root_words_with(&self, doc: &BaseDocument, id: NodeId, out: &mut impl FnMut(TextWord)) {
        let Some(node) = doc.get_node(id) else { return };
        if !node.flags.is_inline_root() {
            return;
        }
        let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_ref()) else { return };
        if text.text_nodes.is_empty() || !self.in_layout_tree(doc, id) {
            return;
        }
        let Some((t, fixed)) = self.transform(doc, id) else { return };
        let line_origin = line_box_origin(doc, id, text);
        let base_origin = t * line_origin;
        let scale = text.layout.scale() as f64;
        let inv_scale = 1.0 / scale;
        // pyro: lines in a multi-column container's columns, as their boxes are
        // (`Geometry::line_rects`): words are where their columns show them (Range rects,
        // caret positions).
        let columns = line_column_shift(doc, id);
        // Per text node: the UTF-16 offset of each byte of its laid-out text.
        let offsets: Vec<OffsetMap> = text
            .text_nodes
            .iter()
            .map(|(n, range)| {
                let source = doc.get_node(*n).and_then(|n| n.text_data()).map_or("", |d| d.content.as_str());
                utf16_offsets_map(source, &text.text[range.clone()])
            })
            .collect();
        let mut last_owner: Option<usize> = None;
        for line in text.layout.lines() {
            let m = line.metrics();
            let mut origin = base_origin * line_slot(doc, id, m, scale);
            if let Some(shift) = &columns {
                let top = line_block_start(doc, id, line_origin, &m, scale);
                origin = shift(top) * origin;
            }
            let [a, b, c, d, tx, ty] = origin.as_coeffs();
            let vertical_edges = a.abs() < b.abs();
            let pure_translate = a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0;
            for item in line.items() {
                let parley::PositionedLayoutItem::GlyphRun(run) = item else { continue };
                let (top, bottom) = line.span_content_area(run.style_index());
                let (top, bottom) = (top as f64, bottom as f64);
                let top_s = top * inv_scale;
                let bottom_s = bottom * inv_scale;
                let mut x = run.offset() as f64;
                // (text_node_index, first_x_raw, last_x_raw, doc-space edges)
                let mut word: Option<(usize, f64, f64, Vec<(u32, f64)>)> = None;
                let edge_coord = |ex: f64| -> f64 {
                    let sx = ex * inv_scale;
                    if pure_translate {
                        sx + tx
                    } else if vertical_edges {
                        b * sx + d * top_s + ty
                    } else {
                        a * sx + c * top_s + tx
                    }
                };
                let mut flush = |word: &mut Option<(usize, f64, f64, Vec<(u32, f64)>)>| {
                    let Some((i, x0, x1, edges)) = word.take() else { return };
                    let r = if pure_translate {
                        let rx0 = x0 * inv_scale + tx;
                        let rx1 = x1 * inv_scale + tx;
                        let ry0 = top_s + ty;
                        let ry1 = bottom_s + ty;
                        Rect::new(rx0.min(rx1), ry0.min(ry1), rx0.max(rx1), ry0.max(ry1))
                    } else {
                        origin.transform_rect_bbox(Rect::new(x0 * inv_scale, top_s, x1 * inv_scale, bottom_s))
                    };
                    out(TextWord {
                        node: text.text_nodes[i].0,
                        x: r.x0,
                        y: r.y0,
                        // Chromium rounds a text fragment's width up to its layout unit.
                        width: (r.width() * 64.0 - 0.01).ceil() / 64.0,
                        height: r.height(),
                        fixed,
                        vertical_edges,
                        edges,
                    });
                };
                for cluster in run.visual_clusters() {
                    let advance = cluster.advance() as f64;
                    let range = cluster.text_range();
                    let byte = range.start;
                    let at = if let Some(prev) = last_owner {
                        let r = &text.text_nodes[prev].1;
                        if r.start <= byte && byte < r.end {
                            Some(prev)
                        } else {
                            let i = text.text_nodes.partition_point(|(_, r)| r.end <= byte);
                            let found = text.text_nodes.get(i).filter(|(_, r)| r.start <= byte).map(|_| i);
                            last_owner = found;
                            found
                        }
                    } else {
                        let i = text.text_nodes.partition_point(|(_, r)| r.end <= byte);
                        let found = text.text_nodes.get(i).filter(|(_, r)| r.start <= byte).map(|_| i);
                        last_owner = found;
                        found
                    };
                    let blank = cluster.is_space_or_nbsp() || cluster.is_hard_line_break() || at.is_none();
                    if blank || word.as_ref().is_some_and(|(i, ..)| Some(*i) != at) {
                        flush(&mut word);
                    }
                    if let Some(i) = at.filter(|_| !cluster.is_hard_line_break()) {
                        let base = text.text_nodes[i].1.start;
                        let map = &offsets[i];
                        let (start, end) =
                            if cluster.is_rtl() { (range.end, range.start) } else { (range.start, range.end) };
                        let off_start = map.get(start - base);
                        let off_end = map.get(end - base);
                        // A collapsed space the layout keeps at the start of this node's text
                        // (white space collapsing moved it there from the node before) is no
                        // character of this node: no word of it, or a range over the node would
                        // reach back to where the space is, at the end of the line before.
                        if blank && off_start == off_end {
                            x += advance;
                            continue;
                        }
                        let next_x = x + advance;
                        let w = word.get_or_insert_with(|| {
                            let mut v = Vec::with_capacity(if blank { 2 } else { 8 });
                            v.push((off_start, edge_coord(x)));
                            (i, x, x, v)
                        });
                        w.2 = next_x;
                        w.3.push((off_end, edge_coord(next_x)));
                        if blank {
                            flush(&mut word);
                        }
                    }
                    x += advance;
                }
                flush(&mut word);
            }
        }
    }
}

enum OffsetMap {
    /// `source == laid` and purely ASCII: UTF-16 offset == byte offset.
    AsciiIdentity(usize),
    /// Explicit byte -> UTF-16 offset table.
    Table(Vec<u32>),
}

impl OffsetMap {
    #[inline]
    fn get(&self, rel_byte: usize) -> u32 {
        match self {
            Self::AsciiIdentity(len) => rel_byte.min(*len) as u32,
            Self::Table(map) => map[rel_byte.min(map.len() - 1)],
        }
    }
}

/// The UTF-16 offset into `source` (a text node's data) of each byte of
/// `laid` (what it became in the layout: white space collapsed, case
/// transformed), plus one past the end.
fn utf16_offsets_map(source: &str, laid: &str) -> OffsetMap {
    if source == laid {
        if source.is_ascii() {
            return OffsetMap::AsciiIdentity(laid.len());
        }
        let mut map = vec![0u32; laid.len() + 1];
        let mut at = 0u32;
        for (b, c) in laid.char_indices() {
            map[b..b + c.len_utf8()].fill(at);
            at += c.len_utf16() as u32;
        }
        map[laid.len()] = at;
        return OffsetMap::Table(map);
    }
    OffsetMap::Table(utf16_offsets(source, laid))
}

fn utf16_offsets(source: &str, laid: &str) -> Vec<u32> {
    let mut map = vec![0u32; laid.len() + 1];
    let mut src = source.chars().peekable();
    let mut at = 0u32;
    let same = |s: char, l: char| {
        s == l
            || (s.is_whitespace() && l == ' ')
            || if s.is_ascii() && l.is_ascii() {
                s.eq_ignore_ascii_case(&l)
            } else {
                s.to_lowercase().eq(l.to_lowercase())
            }
    };
    for (b, c) in laid.char_indices() {
        // Source white space the layout collapsed away.
        while let Some(&s) = src.peek() {
            if same(s, c) || !s.is_whitespace() {
                break;
            }
            at += s.len_utf16() as u32;
            src.next();
        }
        map[b..b + c.len_utf8()].fill(at);
        if src.peek().is_some_and(|&s| same(s, c)) {
            at += src.next().unwrap().len_utf16() as u32;
        }
    }
    map[laid.len()] = at;
    map
}

/// Child lists shorter than this are scanned; longer ones are indexed ([`holds_child`]).
const INDEXED_CHILDREN: usize = 64;
/// Indexed child lists kept at once.
const CHILD_INDEXES: usize = 16;

thread_local! {
    /// Position of each child in a long child list, by the list's owner: the list's address and
    /// length it was built from, and the map. Only ever a hint: [`holds_child`] checks the list.
    static CHILD_INDEX: std::cell::RefCell<FxHashMap<NodeId, (usize, usize, FxHashMap<NodeId, usize>)>> =
        std::cell::RefCell::new(FxHashMap::default());
    /// Child lists indexed so far (a counter: tests assert work, never time).
    static CHILD_INDEX_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// Inline roots indexed so far ([`InlineCache`]; a counter: tests assert work, never time).
    static INLINE_INDEX_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// Times a whole inline root's fragments were walked for one element, not looked up in the
    /// index (a counter: tests assert work, never time).
    static INLINE_WALKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Walks of a whole inline root's fragments for one element on this thread so far.
pub fn inline_root_walks() -> u64 {
    INLINE_WALKS.with(|c| c.get())
}

/// Inline roots [`InlineCache`] indexed on this thread so far.
pub fn inline_index_builds() -> u64 {
    INLINE_INDEX_BUILDS.with(|c| c.get())
}

/// Child lists [`holds_child`] indexed on this thread so far.
pub fn child_index_builds() -> u64 {
    CHILD_INDEX_BUILDS.with(|c| c.get())
}

/// Whether `children` (the child list of `owner`) contains `child`. A long list is asked once
/// per element of it when every box of an inline run is measured (66,000 sibling spans: 66,000
/// scans of 66,000 entries), so it is indexed; the index only says where to look, and the answer
/// is always read from the list itself (a hit is checked there, a miss scans it), so a list
/// changed since it was indexed cannot give a wrong answer.
fn holds_child(owner: NodeId, children: &[NodeId], child: NodeId) -> bool {
    if children.len() < INDEXED_CHILDREN {
        return children.contains(&child);
    }
    let key = (children.as_ptr() as usize, children.len());
    let hint = CHILD_INDEX.with(|index| {
        let mut index = index.borrow_mut();
        if !index.get(&owner).is_some_and(|(ptr, len, _)| (*ptr, *len) == key) {
            if index.len() >= CHILD_INDEXES {
                index.clear();
            }
            let map = children.iter().enumerate().map(|(i, &c)| (c, i)).collect();
            index.insert(owner, (key.0, key.1, map));
            CHILD_INDEX_BUILDS.with(|c| c.set(c.get() + 1));
        }
        index.get(&owner).and_then(|(_, _, map)| map.get(&child).copied())
    });
    match hint {
        Some(i) if children.get(i) == Some(&child) => true,
        _ => children.contains(&child),
    }
}

fn collect_anon_inline_roots(doc: &BaseDocument, owner: NodeId, targets: &[NodeId], out: &mut Vec<NodeId>) {
    let Some(owner_node) = doc.get_node(owner) else { return };
    for &a in &owner_node.anonymous_blocks {
        let Some(an) = doc.get_node(a) else { continue };
        if an.flags.is_inline_root() && targets.iter().any(|&c| holds_child(a, &an.children, c)) {
            out.push(a);
        } else if !an.anonymous_blocks.is_empty() {
            collect_anon_inline_roots(doc, a, targets, out);
        }
    }
}

enum InlineRoots {
    One([NodeId; 1]),
    Many(Vec<NodeId>),
}

impl InlineRoots {
    #[inline]
    fn as_slice(&self) -> &[NodeId] {
        match self {
            Self::One(one) => one,
            Self::Many(many) => many,
        }
    }
}

/// The inline root(s) laying out inline element `id`, and whether they are anonymous blocks.
/// Searches nested anonymous boxes (e.g. an anonymous block inside an anonymous table cell) and
/// intermediate DOM ancestors (e.g. a `display: table-row` or `display: contents` between `id` and
/// the anonymous box owner).
fn find_inline_roots(doc: &BaseDocument, id: NodeId) -> Option<(InlineRoots, bool)> {
    let node = doc.get_node(id)?;
    let split = node.is_split_inline();
    let mut stack_targets = [NodeId::default(); 8];
    stack_targets[0] = id;
    let mut stack_len = 1usize;
    let mut heap_targets: Vec<NodeId> = Vec::new();
    let mut cur = node.layout_parent.get().or(node.parent);
    loop {
        let r = cur?;
        let n = doc.get_node(r)?;
        if n.flags.is_inline_root() {
            if split && n.is_anonymous() {
                cur = n.layout_parent.get().or(n.parent);
                continue;
            }
            return Some((InlineRoots::One([r]), n.is_anonymous()));
        }
        if !n.anonymous_blocks.is_empty() {
            let targets = if heap_targets.is_empty() { &stack_targets[..stack_len] } else { &heap_targets[..] };
            let mut out = Vec::new();
            collect_anon_inline_roots(doc, r, targets, &mut out);
            if !out.is_empty() {
                return Some((
                    if out.len() == 1 { InlineRoots::One([out[0]]) } else { InlineRoots::Many(out) },
                    true,
                ));
            }
        }
        if heap_targets.is_empty() {
            if stack_len < stack_targets.len() {
                stack_targets[stack_len] = r;
                stack_len += 1;
            } else {
                heap_targets.extend_from_slice(&stack_targets);
                heap_targets.push(r);
            }
        } else {
            heap_targets.push(r);
        }
        cur = n.layout_parent.get().or(n.parent);
    }
}

/// Whether `id` is a box of the current layout: the root element, or a
/// layout child of its layout parent (by scanning the parent's lists;
/// [`Geometry::in_layout_tree`] reads the list owner Blitz records instead).
fn in_layout_tree(doc: &BaseDocument, id: NodeId) -> bool {
    if doc.try_root_element().is_some_and(|root| root.id == id) || is_laid_out_foreign_object(doc, id) {
        return true;
    }
    let Some(parent) = doc.get_node(id).and_then(|n| n.layout_parent.get()) else { return false };
    doc.get_node(parent).is_some_and(|p| {
        p.layout_children.borrow().as_ref().is_some_and(|c| c.contains(&id))
            || p.hoisted_children.borrow().contains(&id)
    })
}

/// `id` and its ancestors as Blitz styled and laid them out (diagnostics).
pub(crate) fn describe(doc: &BaseDocument, id: NodeId) -> String {
    let mut out = Vec::new();
    let mut cur = Some(id);
    while let Some(i) = cur {
        let Some(n) = doc.get_node(i) else { break };
        if let Some(e) = n.element_data() {
            let class: String = e.attr(blitz_dom::local_name!("class")).unwrap_or("").chars().take(300).collect();
            let s = n.primary_styles();
            let display = s.as_ref().map(|s| format!("{:?}", s.clone_display())).unwrap_or_default();
            let height = s.as_ref().map(|s| format!("{:?}", s.slow_clone_height())).unwrap_or_default();
            let l = n.unrounded_layout();
            let text: String = n.text_content().chars().take(40).collect();
            let kids: Vec<String> = n
                .children
                .iter()
                .filter_map(|&c| doc.get_node(c))
                .map(|c| match c.element_data() {
                    Some(ce) => format!(
                        "<{} {:?} {:?}>",
                        ce.name.local,
                        ce.attr(blitz_dom::local_name!("class")).unwrap_or(""),
                        c.primary_styles().map(|s| format!("{:?}", s.clone_display())).unwrap_or_default()
                    ),
                    None => format!("text {:?}", c.text_content()),
                })
                .collect();
            out.push(format!(
                "<{} class={class:?}> display={display} height={height} laid={:.1}x{:.1} in_tree={} children={} kids={kids:?} text={text:?} padding={:?} border={:?}",
                e.name.local,
                l.size.width,
                l.size.height,
                in_layout_tree(doc, i),
                n.children.len(),
                l.padding,
                l.border,
            ));
        }
        if out.len() >= 8 {
            break;
        }
        cur = n.parent;
    }
    out.join("\n  ")
}

fn tag(doc: &BaseDocument, id: NodeId) -> Option<&str> {
    doc.get_node(id).and_then(|n| n.element_data()).map(|e| &*e.name.local)
}

pub(crate) fn is_cell(doc: &BaseDocument, id: NodeId) -> bool {
    matches!(tag(doc, id), Some("td" | "th"))
}

pub(crate) fn is_table_part(doc: &BaseDocument, id: NodeId) -> bool {
    is_row_or_group(display_inside(doc, id))
}

fn display_inside(doc: &BaseDocument, id: NodeId) -> Option<DisplayInside> {
    doc.get_node(id)?.table_box_display_inside()
}

fn is_row_or_group(inside: Option<DisplayInside>) -> bool {
    matches!(
        inside,
        Some(
            DisplayInside::TableRow
                | DisplayInside::TableRowGroup
                | DisplayInside::TableHeaderGroup
                | DisplayInside::TableFooterGroup
        )
    )
}

/// The nearest table box ancestor of `id`.
fn table_of(doc: &BaseDocument, id: NodeId) -> Option<NodeId> {
    let mut table = doc.get_node(id)?.parent?;
    while !doc.get_node(table)?.flags.is_table_root() {
        table = doc.get_node(table)?.parent?;
    }
    Some(table)
}

/// Whether `node` has a transform other than the identity.
fn transformed(node: &blitz_dom::Node) -> bool {
    node.transform().as_deref().is_some_and(|transform| *transform != Affine::IDENTITY)
}

/// How far relative positioning moves table part `id` (`BaseDocument::table_part_offset`).
fn part_offset(doc: &BaseDocument, id: NodeId) -> kurbo::Vec2 {
    doc.table_part_offset(id).map_or(kurbo::Vec2::ZERO, |o| kurbo::Vec2::new(o.x as f64, o.y as f64))
}

/// Whether a row or row group is transformed: a transform the node carries, or, since Blitz
/// transforms a table part's cells rather than the part itself (its `Node::transform` stays
/// empty), one its style gives it. Such a part's box is its cells' union, as they were moved; a
/// relative offset alone shifts its track's box instead (`BaseDocument::table_part_offset`).
fn transformed_table_part(node: &blitz_dom::Node) -> bool {
    use style::values::computed::{Rotate, Scale, Translate};
    transformed(node)
        || node.primary_styles().is_some_and(|style| {
            let b = style.get_box();
            !b.transform.0.is_empty()
                || !matches!(b.translate, Translate::None)
                || !matches!(b.rotate, Rotate::None)
                || !matches!(b.scale, Scale::None)
        })
}

/// Converts logical table track coordinates `(inline_start..inline_end, block_start..block_end)`
/// into a physical rectangle in `table`'s local coordinate space.
fn table_local_rect(
    doc: &BaseDocument,
    table: NodeId,
    inline_start: f64,
    inline_end: f64,
    block_start: f64,
    block_end: f64,
) -> Option<Rect> {
    let table_node = doc.get_node(table)?;
    let wm = table_node.primary_styles()?.writing_mode;
    if wm.is_vertical() {
        let table_size = doc.physical_unrounded_layout(table).size;
        let (x0, x1) = if wm.is_vertical_lr() {
            (block_start, block_end)
        } else {
            let w = f64::from(table_size.width);
            (w - block_end, w - block_start)
        };
        let (y0, y1) = if wm.is_bidi_ltr() {
            (inline_start, inline_end)
        } else {
            let h = f64::from(table_size.height);
            (h - inline_end, h - inline_start)
        };
        Some(Rect::new(x0, y0, x1, y1))
    } else {
        Some(Rect::new(inline_start, block_start, inline_end, block_end))
    }
}

/// The table-local rectangle of row `id` from its grid track `(start, end)` across the
/// table's columns `(inline_start, inline_end)`, grown by the collapsed-border gutters (`base`) and
/// moved by `offset`.
fn row_track_local(
    doc: &BaseDocument,
    table: NodeId,
    track: (f64, f64),
    columns: (f64, f64),
    id: NodeId,
    base: Option<(f64, f64)>,
    offset: kurbo::Vec2,
) -> Option<Rect> {
    let (gx, top, bottom) = base.map(|b| row_gutters(doc, Some(id), b)).unwrap_or((0.0, 0.0, 0.0));
    let local = table_local_rect(doc, table, columns.0 - gx, columns.1 + gx, track.0 - top, track.1 + bottom)?;
    Some(local + offset)
}

/// The inline extent `(start, end)`, in the table's coordinates, that a row's box spans: the
/// first column's start to the last column's end. A table with no columns (rows but no cells)
/// has none: its rows span the table's inner inline extent (css-tables-3 § 3.8, WPT css-tables
/// `tentative/table-rows-with-zero-columns`, as Chrome), from the table's border and padding
/// edge, without border spacing, which sits between columns only.
fn row_columns_extent(
    doc: &BaseDocument,
    table: NodeId,
    columns: Option<(f32, f32)>,
) -> Option<(f64, f64)> {
    if let Some((start, end)) = columns {
        return Some((start as f64, end as f64));
    }
    // (From the computed style: the table box's own layout border and padding are those of its
    // wrapper, which are zero here. A percentage padding counts as zero.)
    let l = doc.physical_unrounded_layout(table);
    let style = doc.get_node(table)?.primary_styles()?;
    let (border, padding) = (style.get_border(), style.get_padding());
    let zero = style::values::computed::Length::new(0.0);
    if style.writing_mode.is_vertical() {
        let top = side(border.border_top_width.0, border.border_top_style)
            + padding.padding_top.0.resolve(zero).px() as f64;
        let bottom = l.size.height as f64
            - side(border.border_bottom_width.0, border.border_bottom_style)
            - padding.padding_bottom.0.resolve(zero).px() as f64
            - l.scrollbar_size.height as f64;
        Some((top, bottom.max(top)))
    } else {
        let left = side(border.border_left_width.0, border.border_left_style)
            + padding.padding_left.0.resolve(zero).px() as f64;
        let right = l.size.width as f64
            - side(border.border_right_width.0, border.border_right_style)
            - padding.padding_right.0.resolve(zero).px() as f64
            - l.scrollbar_size.width as f64;
        Some((left, right.max(left)))
    }
}

fn side(w: app_units::Au, s: style::values::computed::BorderStyle) -> f64 {
    if s.none_or_hidden() {
        0.0
    } else {
        w.to_f64_px()
    }
}

/// Half the collapsed borders around cell `id` (horizontal, top, bottom):
/// Blitz's gutter (the table's first cell's widest borders) and the row's own.
/// `None` outside collapsed-border tables.
pub(crate) fn cell_gutters(doc: &BaseDocument, id: NodeId) -> Option<(f64, f64, f64)> {
    let table = table_of(doc, id)?;
    table_gutters(doc, table, doc.get_node(id)?.parent)
}

fn table_gutters(doc: &BaseDocument, table: NodeId, row: Option<NodeId>) -> Option<(f64, f64, f64)> {
    Some(row_gutters(doc, row, table_gutter_base(doc, table)?))
}

/// The part of [`table_gutters`] that depends on the table alone: half its
/// first cell's widest horizontal and vertical borders (`None` outside
/// collapsed-border tables with uniform borders).
pub(crate) fn table_gutter_base(doc: &BaseDocument, table: NodeId) -> Option<(f64, f64)> {
    let styles = doc.get_node(table)?.primary_styles()?;
    if styles.clone_border_collapse() != style::computed_values::border_collapse::T::Collapse {
        return None;
    }
    // Without uniform borders the cell boxes already hold them.
    if matches!(
        doc.get_node(table)?.element_data()?.special_data,
        blitz_dom::node::SpecialElementData::TableRoot(ref context) if context.collapsed_edges.is_some()
    ) {
        return None;
    }
    let cell = doc.get_node(first_cell(doc, table)?)?.primary_styles()?;
    let b = cell.get_border();
    let gx =
        side(b.border_left_width.0, b.border_left_style).max(side(b.border_right_width.0, b.border_right_style)) / 2.0;
    let gy =
        side(b.border_top_width.0, b.border_top_style).max(side(b.border_bottom_width.0, b.border_bottom_style)) / 2.0;
    Some((gx, gy))
}

/// [`table_gutters`] of the cells of `row` from the table's `(gx, gy)`
/// ([`table_gutter_base`]): the row's own borders widen the vertical ones.
pub(crate) fn row_gutters(doc: &BaseDocument, row: Option<NodeId>, (gx, gy): (f64, f64)) -> (f64, f64, f64) {
    let (mut top, mut bottom) = (gy, gy);
    if let Some(rs) = row.and_then(|p| doc.get_node(p)).and_then(|r| r.primary_styles()) {
        let b = rs.get_border();
        top = top.max(side(b.border_top_width.0, b.border_top_style) / 2.0);
        bottom = bottom.max(side(b.border_bottom_width.0, b.border_bottom_style) / 2.0);
    }
    (gx, top, bottom)
}

fn first_cell(doc: &BaseDocument, id: NodeId) -> Option<NodeId> {
    for &c in &doc.get_node(id)?.children {
        if is_cell(doc, c) {
            return Some(c);
        }
        if tag(doc, c) != Some("table") {
            if let Some(f) = first_cell(doc, c) {
                return Some(f);
            }
        }
    }
    None
}

/// pyro (lane H2): whether layout queries place a plane by its homography (`Plane3D::local`):
/// paint draws it through a perspective, or it is in a context element placed so.
pub(crate) fn is_projective_plane(plane: &blitz_dom::node::Plane3D) -> bool {
    plane.places_by_local
}

/// pyro (lane H2): a homography of the plane, row-major: a point (x, y) maps to (X / W, Y / W)
/// with `(X, Y, W) = H (x, y, 1)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Homography(pub(crate) [f64; 9]);

impl Homography {
    pub(crate) const IDENTITY: Homography = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    fn mul(&self, next: &Homography) -> Homography {
        let (a, b) = (&self.0, &next.0);
        Homography(std::array::from_fn(|i| {
            let (row, col) = (i / 3, i % 3);
            (0..3).map(|k| a[row * 3 + k] * b[k * 3 + col]).sum()
        }))
    }

    /// `self` with `t` applied first.
    pub(crate) fn then_affine_before(&self, t: Affine) -> Homography {
        let [a, b, c, d, e, f] = t.as_coeffs();
        self.mul(&Homography([a, c, e, b, d, f, 0.0, 0.0, 1.0]))
    }

    /// The inverse homography, `None` for a singular one.
    pub(crate) fn inverse(&self) -> Option<Homography> {
        let m = &self.0;
        let cofactor = |r0: usize, r1: usize, c0: usize, c1: usize| m[r0 * 3 + c0] * m[r1 * 3 + c1] - m[r0 * 3 + c1] * m[r1 * 3 + c0];
        let adjugate = [
            cofactor(1, 2, 1, 2),
            -cofactor(0, 2, 1, 2),
            cofactor(0, 1, 1, 2),
            -cofactor(1, 2, 0, 2),
            cofactor(0, 2, 0, 2),
            -cofactor(0, 1, 0, 2),
            cofactor(1, 2, 0, 1),
            -cofactor(0, 2, 0, 1),
            cofactor(0, 1, 0, 1),
        ];
        let determinant = m[0] * adjugate[0] + m[1] * adjugate[3] + m[2] * adjugate[6];
        (determinant.is_finite() && determinant != 0.0).then(|| Homography(adjugate.map(|v| v / determinant)))
    }

    /// The bounds of `rect`'s projection, its part behind the viewer cut away; `None` when nothing
    /// of it is in front.
    pub(crate) fn bbox(&self, rect: Rect) -> Option<Rect> {
        const MIN_W: f64 = 1e-6;
        let m = &self.0;
        let apply =
            |x: f64, y: f64| [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5], m[6] * x + m[7] * y + m[8]];
        let corners =
            [(rect.x0, rect.y0), (rect.x1, rect.y0), (rect.x1, rect.y1), (rect.x0, rect.y1)].map(|(x, y)| apply(x, y));
        let mut bounds: Option<Rect> = None;
        let mut add = |x: f64, y: f64| {
            let p = Rect::new(x, y, x, y);
            bounds = Some(bounds.map_or(p, |b| b.union(p)));
        };
        for i in 0..4 {
            let (a, b) = (corners[i], corners[(i + 1) % 4]);
            if a[2] >= MIN_W {
                add(a[0] / a[2], a[1] / a[2]);
            }
            if (a[2] >= MIN_W) != (b[2] >= MIN_W) {
                let t = (MIN_W - a[2]) / (b[2] - a[2]);
                add((a[0] + (b[0] - a[0]) * t) / MIN_W, (a[1] + (b[1] - a[1]) * t) / MIN_W);
            }
        }
        // A plane reaching towards the horizon is bounded where layout can hold it.
        const LIMIT: f64 = 1e7;
        bounds.map(|b| Rect::new(b.x0.max(-LIMIT), b.y0.max(-LIMIT), b.x1.min(LIMIT), b.y1.min(LIMIT)))
    }
}

/// pyro: whether a line clamp discarded `id` or a box it is laid out in (blitz-dom
/// `NodeFlags::HIDDEN_BY_CLAMP`).
pub(crate) fn hidden_by_clamp(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> bool {
    let mut current = doc.get_node(id);
    while let Some(node) = current {
        if node.flags.contains(blitz_dom::node::NodeFlags::HIDDEN_BY_CLAMP) {
            return true;
        }
        current = node.layout_parent.get().and_then(|parent| doc.get_node(parent));
    }
    false
}

/// pyro: HTML § 15.3.13: vertical offset past a scrolling `<fieldset>`'s top border occupied
/// by its rendered `<legend>`.
pub(crate) fn fieldset_legend_extra(doc: &BaseDocument, id: NodeId) -> f64 {
    let Some(node) = doc.get_node(id) else { return 0.0 };
    if !node.element_data().is_some_and(|e| &*e.name.local == "fieldset") {
        return 0.0;
    }
    if !node.primary_styles().is_some_and(|s| {
        !matches!(s.clone_overflow_y(), style::values::computed::Overflow::Visible | style::values::computed::Overflow::Clip)
    }) {
        return 0.0;
    }
    let l = doc.physical_unrounded_layout(id);
    doc.fieldset_rendered_legend(id).and_then(|lid| doc.get_node(lid)).map_or(0.0, |legend| {
        let ll = legend.unrounded_layout();
        ((ll.size.height + ll.margin.top + ll.margin.bottom) - l.border.top).max(0.0) as f64
    })
}

#[cfg(test)]
mod r3_geometry_tests {
    use super::*;

    #[test]
    fn utf16_offsets_map_matches_general_utf16_offsets() {
        for (src, laid) in [
            ("hello world 123", "hello world 123"),
            ("café 😀 世界", "café 😀 世界"),
            ("  hello   world\t\n", " hello world "),
            ("Hello Café", "HELLO CAFÉ"),
            ("", ""),
        ] {
            let fast = utf16_offsets_map(src, laid);
            let slow = utf16_offsets(src, laid);
            for b in 0..=laid.len() {
                assert_eq!(fast.get(b), slow[b], "mismatch at byte {b} for ({src:?}, {laid:?})");
            }
        }
    }
}
