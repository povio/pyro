use blitz_traits::node_id::NodeId;
#[cfg(feature = "svg")]
use markup5ever::local_name;
use stylo_taffy::CopyStyleGetters;

use crate::net::ResourceHandler;
use crate::node::{LayoutStyles, Node, NodeFlags};
use crate::tree::NodeTree;
use crate::{
    BaseDocument, net::ImageHandler, node::ImageResourceData, node::Status, util::ImageLayerKind,
};
use style::matching::StyleChange;
use style::properties::ComputedValues;
use style::properties::generated::longhands::position::computed_value::T as Position;
use style::selector_parser::{PseudoElement, RestyleDamage};
use style::shared_lock::StylesheetGuards;
use style::url::ComputedUrl;
use style::values::generics::image::Image as StyloImage;
use style::values::computed::Display;
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::DisplayInside;
use style::values::specified::box_::DisplayOutside;

use thin_vec::ThinVec;

// Blitz-specific damage bits, in increasing order of severity above Servo's
// `RestyleDamage::RELAYOUT` (0b1111).

pub(crate) const ONLY_RELAYOUT: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0000_0000_1000);

/// The node's `order` changed: its flex/grid container must re-collect its
/// `layout_children` (which sorts them). Consumed by the container in
/// `propagate_damage_flags`, which marks itself `CONSTRUCT_FC` without
/// forwarding that further up. Deliberately not part of `ALL_DAMAGE`.
pub(crate) const REORDER_CHILDREN: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0000_0001_0000);

/// The node's own box changed (its style, attributes, or it is new): it is
/// reconstructed, and so is the box that contains it, whose layout children
/// it is one of.
pub(crate) const CONSTRUCT_BOX: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0000_0010_0000);
/// The node's children changed (inserted, removed, text edited, or a child's
/// own box changed): it re-collects its layout children. Unlike
/// `CONSTRUCT_BOX`, this stops at the node unless its children are laid out
/// by an ancestor (see `forwards_construction`); the mutator marks a parent
/// with it alone (`CHILDREN_CHANGED`).
pub(crate) const CONSTRUCT_FC: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0000_0100_0000);
/// Something below the node is reconstructed (a traversal hint only).
pub(crate) const CONSTRUCT_DESCENDENT: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0000_1000_0000);

/// The node's inline content changed: its text, the styles its text is shaped
/// with (`compute_layout_damage`), its children, or a box among them. An
/// inline root built again shapes its text again only when it or something
/// below it carries this bit (`collect_layout_children`); a box built again
/// for a change to its own box alone (`BOX_DAMAGE`: a table cell's padding,
/// a collapsed border's colour) keeps its inline layout. Part of `ALL_DAMAGE`
/// and `CHILDREN_CHANGED`; propagates to every ancestor with the rest.
pub(crate) const INLINE_CONTENT: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0010_0000_0000);

/// What the mutator marks a parent with when its child list or a child's
/// text changes: re-collect this node's layout children, nothing above.
/// `propagate_damage_flags` adds the relayout it implies.
pub(crate) const CHILDREN_CHANGED: RestyleDamage =
    RestyleDamage::from_bits_retain(CONSTRUCT_FC.bits() | INLINE_CONTENT.bits());

pub(crate) const ALL_DAMAGE: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0010_1110_1111);

/// `ALL_DAMAGE` without `INLINE_CONTENT`: the node's box is built again, its
/// inline content as it was.
pub(crate) const BOX_DAMAGE: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0000_1110_1111);

/// Whether `damage` reaches layout: relayout, construction or reordering, as
/// opposed to Stylo's paint bits alone (`REPAINT`, `REBUILD_STACKING_CONTEXT`,
/// `RECALCULATE_OVERFLOW`), which change what paints and where the paint tree
/// is built, but no box.
#[inline]
pub(crate) fn reaches_layout(damage: RestyleDamage) -> bool {
    damage.intersects(ONLY_RELAYOUT | REORDER_CHILDREN | CONSTRUCT_BOX | CONSTRUCT_FC | CONSTRUCT_DESCENDENT)
}

/// An out-of-flow box below the node needs relayout, but nothing the node's
/// own layout reads changed: the box's static position (computed by its
/// parent from the box's style) and its existence are the same, and an
/// out-of-flow box takes no part in its ancestors' in-flow layout or
/// intrinsic sizes. It is what such a box returns to its parent in place of
/// `RELAYOUT` (keeping `RECALCULATE_OVERFLOW`), so the ancestors keep their
/// layout caches and the box is relaid by the root positioning pass, which
/// runs whether or not the root's own layout comes from its cache.
///
/// Only the initial containing block is such a boundary: every ancestor that
/// could be the box's containing block (`is_containing_block_for_some`) turns
/// it back into `RELAYOUT`, since its out-of-flow pass runs inside its own
/// cached layout. Never stored on a node. Deliberately not part of
/// `ALL_DAMAGE`.
pub(crate) const POS_CHILD_RELAYOUT: RestyleDamage =
    RestyleDamage::from_bits_retain(0b_0000_0001_0000_0000);

impl BaseDocument {
    /// pyro: the anchor-positioning state a node's style implies: its `anchor-name`s, whether it
    /// queries anchors or has `position-try-fallbacks`, and the `@position-try` rules it depends on.
    /// `propagate_damage_flags` refreshes it for each damaged node, and box construction for a
    /// `::before` / `::after` it creates after that walk, so a pseudo-element anchors (and is
    /// anchored) on its first layout.
    pub(crate) fn refresh_anchor_state(&mut self, node_id: NodeId) {
        let (options,visibility,out_of_flow,queries) = self.nodes[node_id].primary_styles().map_or((false,false,false,false),|style| {
            let pos = style.get_position();
            let positioned = style.get_box().position.is_absolutely_positioned() && !style.get_box().display.is_none();
            (!pos.position_try_fallbacks.value.is_none(),pos.position_visibility.contains(style::values::computed::PositionVisibility::NO_OVERFLOW),positioned,positioned && Self::uses_anchor_queries(&style))
        });
        let node = &mut self.nodes[node_id];
        node.flags.set(NodeFlags::POSITION_TRY_OPTIONS, options);
        if !queries && !self.anchor_area_snapshots.get_mut().is_empty() { self.anchor_area_snapshots.get_mut().remove(&node_id); }
        node.flags.set(NodeFlags::ANCHOR_QUERIES, queries);
        node.flags.set(NodeFlags::POSITION_VISIBILITY_CHECK, visibility);
        if !visibility || !out_of_flow { node.set_anchor_hidden(false); }
        if !queries { node.set_anchor_scroll_axes((None, None)); node.set_anchor_visibility_target(None); node.set_anchor_invalid(false); }
        let names = self.nodes[node_id].primary_styles().and_then(|s| {
            let names = &s.get_box().anchor_name;
            (!names.value.0.is_empty()).then(|| {
                let scope = names.scope.get_shadow_root_for_scoped(&self.nodes[node_id]);
                (scope.map(|root| root.id), names.value.clone())
            })
        });
        self.update_anchor_names(node_id, names);
        let rules = (options && out_of_flow).then(|| self.nodes[node_id].primary_styles().unwrap().get_position().position_try_fallbacks.value.clone());
        self.update_anchor_rule_users(node_id, rules);
    }

    fn invalidate_match_parent_children(&mut self, node_id: NodeId) {
        use style::values::specified::position::PositionAnchorKeyword;
        let mut stack = vec![node_id];
        while let Some(cur) = stack.pop() {
            let children: Vec<NodeId> = {
                let node = &self.nodes[cur];
                node.children
                    .iter()
                    .copied()
                    .chain([node.before(), node.after()].into_iter().flatten())
                    .collect()
            };
            for cid in children {
                let is_match_parent = self.nodes[cid].primary_styles().is_some_and(|s| {
                    matches!(s.get_position().position_anchor.value, PositionAnchorKeyword::MatchParent)
                });
                if is_match_parent {
                    self.nodes[cid].clear_layout_cache();
                    if let Some(cb) = self.nodes[cid].containing_block() {
                        self.anchor_transform_dirty.insert(cb);
                    }
                    stack.push(cid);
                }
            }
        }
    }

    /// Union `RestyleDamage` up the tree and clear the layout caches of every
    /// node whose subtree needs relayout.
    ///
    /// Damage is stored on (styled) DOM nodes, so this pass walks the DOM tree
    /// (`children` + `::before`/`::after`): `display:contents` nodes and the
    /// inline descendants of inline roots carry damage but are not layout
    /// children. Owned anonymous boxes are refreshed through `anonymous_blocks`,
    /// without revisiting their DOM children. Damage inside an anonymous box
    /// also invalidates its cache by walking `layout_parent` upward.
    pub(crate) fn propagate_damage_flags(&mut self, node_id: NodeId) -> RestyleDamage {
        let own_damage = if let Some(data) = self.nodes[node_id]
            .try_stylo_element_data_mut()
            .and_then(|s| s.get_mut())
        {
            // `RestyleDamage::reconstruct()` sets every bit: the
            // `POS_CHILD_RELAYOUT` flag only ever comes from children.
            data.damage - POS_CHILD_RELAYOUT
        } else {
            return RestyleDamage::empty();
        };
        let mut damage = own_damage;
        if !self.anchor_transform_dirty.is_empty() && self.anchor_transform_dirty.remove(&node_id) {
            damage |= ONLY_RELAYOUT;
        }
        #[cfg(feature = "svg")]
        let own_effective_damage = damage;
        if !own_damage.is_empty() {
            if !self.anchor_transform_users.get_mut().is_empty()
                && let Some((old, blocks)) = self.anchor_transform_users.get_mut().get_mut(&node_id)
                && let Some(style) = self.nodes[node_id].primary_styles() {
                let (before, after) = (old.get_box(), style.get_box());
                if before.transform != after.transform || before.translate != after.translate || before.scale != after.scale || before.rotate != after.rotate || before.transform_origin != after.transform_origin || before.transform_box != after.transform_box || before.transform_style != after.transform_style || before.perspective != after.perspective || before.perspective_origin != after.perspective_origin {
                    self.anchor_transform_dirty.extend(blocks.iter().copied());
                }
                *old = style.clone();
            }
            self.refresh_anchor_state(node_id);
            self.invalidate_match_parent_children(node_id);
        }
        self.nodes[node_id].flags.set(NodeFlags::OWN_DAMAGE, !own_damage.is_empty());
        self.nodes[node_id].flags.set(NodeFlags::OWN_LAYOUT_DAMAGE, reaches_layout(own_damage));

        // Skip subtrees which contain no damage. Anonymous nodes are never
        // skipped themselves because damage marking walks the DOM parent
        // chain, which bypasses anonymous boxes: a damaged node's flagged
        // ancestors may reach it only through an unflagged anonymous wrapper.
        {
            let node = &self.nodes[node_id];
            if damage.is_empty() && !node.has_damaged_descendants() && !node.is_anonymous() {
                return RestyleDamage::empty();
            }
        }

        let mut damage_from_children = RestyleDamage::empty();
        let children = std::mem::take(&mut self.nodes[node_id].children);
        for child in children.iter() {
            // pyro: a child with no damage below it would return empty at the skip above
            // (`Node::has_no_damage_below`); it is not entered.
            if self.nodes[*child].has_no_damage_below() {
                continue;
            }
            damage_from_children |= crate::util::ensure_stack(|| self.propagate_damage_flags(*child));
        }
        for pseudo_id in [
            self.nodes[node_id].checkmark(),
            self.nodes[node_id].before(),
            self.nodes[node_id].select_label(),
            self.nodes[node_id].slider_track(),
            self.nodes[node_id].slider_fill(),
            self.nodes[node_id].after(),
            self.nodes[node_id].picker_icon(),
            self.nodes[node_id].picker(),
        ]
        .into_iter()
        .flatten()
        {
            damage_from_children |= crate::util::ensure_stack(|| self.propagate_damage_flags(pseudo_id));
        }
        // pyro: its scroll pseudo-element boxes (a group, with its markers, and buttons), which
        // only it reaches (`scroll_markers`).
        for pseudo_id in super::scroll_markers::owned_pseudo_nodes(&self.nodes[node_id]) {
            if self.nodes.get(pseudo_id).is_some() {
                damage_from_children |= crate::util::ensure_stack(|| self.propagate_damage_flags(pseudo_id));
            }
        }

        // A child's `order` changed: this container re-collects (and so re-sorts)
        // its layout children. Only the direct parent consumes the flag; like
        // any other change to its children, it reaches ancestors only as
        // `RELAYOUT` (always set alongside `REORDER_CHILDREN`) plus
        // `CONSTRUCT_DESCENDENT`.
        let reorder = damage_from_children.contains(REORDER_CHILDREN)
            && matches!(
                self.nodes[node_id].display_constructed_as().inside(),
                DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes
            );
        damage_from_children.remove(REORDER_CHILDREN);

        // An out-of-flow descendant is relaid by its containing block: if this
        // node can be one, it relays (its out-of-flow pass runs inside its
        // cached layout); otherwise the flag passes on to the root.
        let mut pos_child = false;
        if damage_from_children.contains(POS_CHILD_RELAYOUT) {
            damage_from_children.remove(POS_CHILD_RELAYOUT);
            if self.is_containing_block_for_some(node_id) {
                damage_from_children.insert(RestyleDamage::RELAYOUT);
            } else {
                pos_child = true;
            }
        }
        damage |= damage_from_children;

        // Put children back
        self.nodes[node_id].children = children;

        // An inline `<svg>` whose own style/attributes did not cause layout damage and whose
        // descendant damage involves no `<foreignObject>` keeps its CSS layout box and Taffy cache:
        // mark its `usvg::Tree` stale for lazy materialization (`dirty_inline_svgs`) and keep
        // damage to `REPAINT` (plus any own stacking-context rebuild).
        #[cfg(feature = "svg")]
        let is_svg = self.nodes[node_id]
            .data
            .is_element_with_tag_name(&local_name!("svg"));
        #[cfg(feature = "svg")]
        let mut svg_paint_only = false;
        #[cfg(feature = "svg")]
        if is_svg && (!damage.is_empty() || !damage_from_children.is_empty()) {
            let own_reaches_layout = reaches_layout(own_effective_damage)
                || own_effective_damage.intersects(RestyleDamage::RECALCULATE_OVERFLOW | REORDER_CHILDREN);
            let constructed = self.nodes[node_id].layout_children.borrow().is_some()
                && self.nodes[node_id].element_data().is_some_and(|e| {
                    matches!(
                        e.image_data(),
                        Some(crate::node::ImageData::Svg(_) | crate::node::ImageData::InlineSvgPending(_))
                    )
                });
            let fo_damage = !damage_from_children.is_empty()
                && self.svg_damage_involves_foreign_object(node_id);
            if !own_reaches_layout && constructed && !fo_damage {
                svg_paint_only = true;
                if !damage_from_children.is_empty()
                    || own_effective_damage.contains(RestyleDamage::REPAINT)
                {
                    self.dirty_inline_svgs.insert(node_id);
                    self.viewport_svgs.borrow_mut().remove(&node_id);
                    self.unfiltered_svgs.borrow_mut().remove(&node_id);
                }
                let mut kept = own_effective_damage;
                if !damage_from_children.is_empty() {
                    kept.insert(RestyleDamage::REPAINT);
                }
                damage = kept;
                pos_child = false;
            }
        }

        if reorder {
            damage.insert(CONSTRUCT_FC);
        }

        let reconstructs = damage.intersects(CONSTRUCT_BOX | CONSTRUCT_FC);
        if reconstructs {
            damage.insert(RestyleDamage::RELAYOUT);
        }

        // Compute damage to propagate to parent. Reconstruction stops at the
        // box that owns it: the parent re-collects its layout children only
        // when this box itself changed, or when this node's children are
        // laid out by the parent (or further up).
        let mut damage_for_parent = damage - (CONSTRUCT_BOX | CONSTRUCT_FC);
        if reconstructs {
            damage_for_parent.insert(CONSTRUCT_DESCENDENT);
            if own_damage.contains(CONSTRUCT_BOX) || forwards_construction(&self.nodes[node_id]) {
                damage_for_parent.insert(CONSTRUCT_FC);
            }
        }

        // An inline `<svg>` is rendered from a snapshot of its subtree (with
        // `currentColor` resolved) taken during box construction, so it must be
        // rebuilt whenever the style of the `<svg>` or any descendant changes
        // (unless handled via `svg_paint_only` above).
        #[cfg(feature = "svg")]
        if !damage.is_empty() && is_svg && !svg_paint_only {
            damage.insert(CONSTRUCT_BOX);
        }

        // Reconstruction replaces the anonymous boxes with freshly styled ones.
        if !own_damage.is_empty() && super::multicol::uses_anonymous_content_box(&self.nodes[node_id])
            && (super::multicol::has_multicol_content_box(&self.nodes[node_id])
                || self.nodes[node_id].anonymous_blocks.iter().any(|&id| self.nodes.get(id).is_some_and(super::multicol::is_multicol_node)))
        {
            damage.insert(CONSTRUCT_FC);
            damage_for_parent.insert(CONSTRUCT_DESCENDENT);
        }
        if !own_damage.is_empty() && !damage.intersects(CONSTRUCT_BOX | CONSTRUCT_FC) {
            let anonymous_damage = self.refresh_anonymous_block_styles(node_id) - POS_CHILD_RELAYOUT;
            damage |= anonymous_damage;
            damage_for_parent |= anonymous_damage;
        }

        // An out-of-flow box relaid only for what is inside it (its own style
        // and box are unchanged, so is its static position) is a relayout
        // boundary: its ancestors keep their layout (see `POS_CHILD_RELAYOUT`).
        if damage_for_parent.contains(ONLY_RELAYOUT)
            && !damage_for_parent.contains(CONSTRUCT_FC)
            && !own_damage.intersects(ONLY_RELAYOUT | CONSTRUCT_BOX)
            && self.is_relayout_boundary(node_id)
        {
            damage_for_parent.remove(ONLY_RELAYOUT);
            pos_child = true;
        }
        if pos_child {
            damage_for_parent.insert(POS_CHILD_RELAYOUT);
        }

        let node = &mut self.nodes[node_id];

        // If the node or any of it's children have been mutated or their layout styles
        // have changed, then we should clear it's layout cache.
        // (Read before `ONLY_RELAYOUT` is dropped below: a cell relaid out for a change inside
        // it, with no construction, is a changed cell too.)
        let damage_reaches_layout = reaches_layout(damage);
        let mut invalidate_anonymous_ancestors = false;
        if damage.intersects(ONLY_RELAYOUT | CONSTRUCT_BOX | CONSTRUCT_FC) {
            node.clear_layout_cache();
            invalidate_anonymous_ancestors = true;
            damage.remove(ONLY_RELAYOUT);
            // pyro: the anonymous tables, rows and cells the node owns (`table_fixup`) wrap DOM
            // nodes whose damage reaches their DOM parent, not them: their layouts go too.
            if !node.anonymous_blocks.is_empty() {
                self.clear_anonymous_table_box_caches(node_id);
            }
            if own_damage.intersects(ONLY_RELAYOUT | CONSTRUCT_BOX | CONSTRUCT_FC) {
                self.clear_stretch_wrapper_caches(node_id);
            }
        }
        let node = &mut self.nodes[node_id];

        // Store damage for current node
        node.set_damage(damage);

        // pyro: a table cell whose subtree changed is measured and laid out again
        // (`TableContext::changed_cells`); one whose paint alone changed is transformed and
        // visited in the paint tree again.
        if !damage.is_empty() {
            self.note_changed_table_cell(node_id, damage_reaches_layout);
        }

        // Anonymous boxes between this node and its nearest element ancestor
        // are not visited by the DOM walk, so invalidate them here by walking
        // `layout_parent`. Stop at the first non-anonymous node: elements are
        // DOM ancestors and clear themselves when RELAYOUT reaches them.
        //
        // The chain is always usable: anonymous blocks are only freed by the
        // reconstruct branch of `resolve_layout_children` (which immediately
        // re-collects and resets `layout_parent` for every child it visits,
        // recursing through the fresh anonymous blocks which are born with
        // `ALL_DAMAGE`) and by node removal (the subtree leaves the document).
        // So when this pass runs, a node's `layout_parent` chain is either
        // current or owned by a container which reconstructs this frame. A
        // stale key for a freed block yields `None` (slab keys are versioned).
        if invalidate_anonymous_ancestors {
            let mut current = self.nodes[node_id].layout_parent.get();
            while let Some(ancestor) = current.and_then(|id| self.nodes.get_mut(id)) {
                if !ancestor.is_anonymous() {
                    break;
                }
                ancestor.clear_layout_cache();
                current = ancestor.layout_parent.get();
            }
        }

        // let _is_fc_root = node
        //     .primary_styles()
        //     .map(|s| is_fc_root(&s))
        //     .unwrap_or(false);

        // if damage.contains(CONSTRUCT_BOX) {
        //     // damage_for_parent.insert(CONSTRUCT_FC | CONSTRUCT_DESCENDENT);
        //     damage_for_parent.insert(CONSTRUCT_BOX);
        // }

        // if damage.contains(CONSTRUCT_FC) {
        //     damage_for_parent.insert(CONSTRUCT_DESCENDENT);
        //     // if !is_fc_root {
        //     damage_for_parent.insert(CONSTRUCT_FC);
        //     // }
        // }

        // Propagate damage to parent
        damage_for_parent
    }

    /// Returns `true` if any damaged descendant path under `svg_id` involves a `<foreignObject>`
    /// (existing `<foreignObject>` detached/removed/damaged, or newly added/revealed one).
    #[cfg(feature = "svg")]
    fn svg_damage_involves_foreign_object(&self, svg_id: NodeId) -> bool {
        if let Some(foreign_objects) = self.svg_foreign_objects.get(&svg_id) {
            for &fo in foreign_objects {
                let Some(mut cur) = self.nodes.get(fo) else {
                    return true;
                };
                if !cur.flags.is_in_document() || !cur.has_no_damage_below() {
                    return true;
                }
                loop {
                    let Some(pid) = cur.parent else {
                        return true;
                    };
                    if pid == svg_id {
                        break;
                    }
                    let Some(parent) = self.nodes.get(pid) else {
                        return true;
                    };
                    if parent.damage().is_some_and(|d| !d.is_empty()) {
                        return true;
                    }
                    cur = parent;
                }
            }
        }
        let mut stack: Vec<NodeId> = self.nodes[svg_id]
            .children
            .iter()
            .copied()
            .filter(|&cid| self.nodes.get(cid).is_some_and(|n| !n.has_no_damage_below()))
            .collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            if super::construct::is_foreign_object(node) {
                return true;
            }
            for &cid in &node.children {
                if self.nodes.get(cid).is_some_and(|n| !n.has_no_damage_below()) {
                    stack.push(cid);
                }
            }
        }
        false
    }

    /// Notes `node_id` in its table if it is a table cell: to transform and visit in the paint
    /// tree again, and, when its damage reaches `layout`, as a changed cell to measure and lay
    /// out again.
    pub(crate) fn note_changed_table_cell(&self, node_id: NodeId, layout: bool) {
        let node = &self.nodes[node_id];
        let index = node.layout_data().table_cell_index;
        if index == u32::MAX {
            return;
        }
        let Some(table) = node.layout_parent.get().and_then(|id| self.nodes.get(id)) else { return };
        let Some(element) = table.data.downcast_element() else { return };
        if let crate::node::SpecialElementData::TableRoot(ctx) = &element.special_data {
            if ctx.cells.get(index as usize).is_some_and(|cell| cell.node_id == node_id) {
                if layout {
                    let mut changed = ctx.changed_cells.borrow_mut();
                    changed.push(index as usize);
                    // (A table that is not laid out keeps them: no more than one per cell.)
                    if changed.len() > 2 * ctx.cells.len() {
                        changed.sort_unstable();
                        changed.dedup();
                    }
                    drop(changed);
                    ctx.widths.borrow_mut().changed(index as usize);
                }
                ctx.placed.borrow_mut().damaged(index as usize, ctx.cells.len());
            }
        }
    }

    /// Whether `node_id` is an out-of-flow box (with a box of its own, below
    /// the root element) whose relayout need not relayout its ancestors.
    fn is_relayout_boundary(&self, node_id: NodeId) -> bool {
        let node = &self.nodes[node_id];
        let Some(parent) = node.parent else { return false };
        // The root element is laid out by the root pass itself.
        if self.nodes[parent].parent.is_none() {
            return false;
        }
        node.is_out_of_flow()
            && node
                .display_style()
                .is_some_and(|d| d.inside() != DisplayInside::Contents && d != Display::None)
    }

    /// Whether the node, or an anonymous box it owns, can be the containing
    /// block of an out-of-flow box below it. A superset of what any Taffy
    /// layout claims, not narrowed by position kind: its style claims
    /// (`style_claims_out_of_flow`), or it or an anonymous inline root it owns
    /// claims for a span (`inline_root_claims_out_of_flow`; the spans
    /// themselves are DOM ancestors of the boxes inside them and claim by
    /// style).
    fn is_containing_block_for_some(&self, node_id: NodeId) -> bool {
        fn owns_claiming_inline_root(doc: &BaseDocument, node: &Node) -> bool {
            inline_root_claims_out_of_flow(node)
                || node.anonymous_blocks.iter().any(|&id| {
                    // Owners can list anonymous boxes freed by construction.
                    doc.nodes.get(id).is_some_and(|anon| owns_claiming_inline_root(doc, anon))
                })
        }
        let node = &self.nodes[node_id];
        style_claims_out_of_flow(node) || owns_claiming_inline_root(self, node)
    }

    /// pyro: clears the layout caches of the anonymous tables, rows and cells `node_id` owns, and of
    /// those they own in turn.
    fn clear_anonymous_table_box_caches(&mut self, node_id: NodeId) {
        let owned = std::mem::take(&mut self.nodes[node_id].anonymous_blocks);
        for &id in &owned {
            let Some(node) = self.nodes.get_mut(id) else { continue };
            if !super::table_fixup::is_anonymous_table_box(node) {
                continue;
            }
            node.clear_layout_cache();
            let nested = !node.anonymous_blocks.is_empty();
            // An anonymous cell is a changed cell of its table: what it wraps changed (its
            // widths are measured again).
            self.note_changed_table_cell(id, true);
            if nested {
                crate::util::ensure_stack(|| self.clear_anonymous_table_box_caches(id));
            }
        }
        self.nodes[node_id].anonymous_blocks = owned;
    }

    /// pyro: clears the layout caches of wrapper boxes (`is_split_inline`,
    /// `is_inline_with_only_block_children`, anonymous) directly below `node_id`, since
    /// `block_container_stretch_margins_adjoin` reads `node_id`'s border, padding, and BFC state.
    fn clear_stretch_wrapper_caches(&mut self, node_id: NodeId) {
        let mut to_clear = Vec::new();
        let mut stack = vec![node_id];
        while let Some(cur) = stack.pop() {
            let Some(node) = self.nodes.get(cur) else { continue };
            let child_iter = if node.is_anonymous() { None } else { Some(node.children.iter()) };
            let pseudo_iter = [node.before(), node.after()].into_iter().flatten();
            for child in node
                .anonymous_blocks
                .iter()
                .copied()
                .chain(child_iter.into_iter().flatten().copied())
                .chain(pseudo_iter)
            {
                let Some(cnode) = self.nodes.get(child) else { continue };
                if cnode.is_split_inline()
                    || cnode.is_inline_with_only_block_children()
                    || cnode.is_anonymous()
                {
                    to_clear.push(child);
                    stack.push(child);
                } else if cnode
                    .display_style()
                    .is_some_and(|d| d.inside() == DisplayInside::Contents)
                {
                    stack.push(child);
                }
            }
        }
        for id in to_clear {
            if let Some(node) = self.nodes.get_mut(id) {
                node.clear_layout_cache();
            }
        }
    }

    /// Refresh owned anonymous boxes without revisiting their DOM children.
    fn refresh_anonymous_block_styles(&mut self, node_id: NodeId) -> RestyleDamage {
        // Skip owners with no anonymous boxes to refresh.
        if self.nodes[node_id].anonymous_blocks.is_empty() {
            return RestyleDamage::empty();
        }

        // Cascade once from the owner, sharing the result across its anonymous boxes.
        let style = {
            let Some(parent_style) = self.nodes[node_id].primary_styles() else {
                return RestyleDamage::empty();
            };
            let read_guard = self.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            self.stylist.style_for_anonymous::<&Node>(
                &guards,
                &PseudoElement::ServoAnonymousBox,
                &parent_style,
            )
        };

        // Take the ownership list so we can mutate nodes without copying it.
        let anonymous_blocks = std::mem::take(&mut self.nodes[node_id].anonymous_blocks);
        let mut damage_for_parent = RestyleDamage::empty();
        for &anonymous_id in &anonymous_blocks {
            // pyro: an anonymous table, row or cell (`table_fixup`) is styled as one, from the box
            // it is in (a row the owning table built an anonymous cell in, say).
            let table_box_style = self.nodes.get(anonymous_id).and_then(|node| {
                let old = node.primary_styles()?;
                let pseudo = super::table_fixup::anonymous_box_pseudo(&old);
                if pseudo == PseudoElement::ServoAnonymousBox {
                    return None;
                }
                let parent_style = self.nodes[node.parent?].primary_styles()?;
                let read_guard = self.guard.read();
                let guards = StylesheetGuards::same(&read_guard);
                Some(self.stylist.style_for_anonymous::<&Node>(&guards, &pseudo, &parent_style))
            });
            let style = table_box_style.as_ref().unwrap_or(&style);
            let (mut damage, changed, layout_changed) = {
                // Skip boxes whose node, style data, or previous style is unavailable.
                let Some(node) = self.nodes.get_mut(anonymous_id) else {
                    continue;
                };
                let Some(mut data) = node.try_stylo_element_data_mut().and_then(|s| s.get_mut())
                else {
                    continue;
                };
                let Some(old_style) = data.styles.primary.as_ref() else {
                    continue;
                };

                // Compute precise damage, retaining the old style allocation if unchanged.
                let diff = RestyleDamage::compute_style_difference::<&Node>(old_style, style);
                let changed = matches!(diff.change, StyleChange::Changed { .. });
                if changed {
                    data.styles.primary = Some(style.clone());
                    data.set_restyled();
                }
                let layout_changed = changed && LayoutStyles::affected_by(diff.damage);
                (data.damage | diff.damage, changed, layout_changed)
            };
            if changed {
                self.note_tracked_style(anonymous_id, style);
            }
            // A paint-only change keeps the layout styles derived from the old style.
            if layout_changed {
                self.nodes[anonymous_id].update_layout_styles();
            } else if changed {
                #[cfg(debug_assertions)]
                self.nodes[anonymous_id].assert_layout_styles_are_current();
            }

            // Refresh nested owned boxes unless reconstruction will replace them.
            if changed && !damage.intersects(CONSTRUCT_BOX | CONSTRUCT_FC) {
                damage |= crate::util::ensure_stack(|| self.refresh_anonymous_block_styles(anonymous_id));
            }

            // Reconstruction also requires relayout; propagate all damage to the owner.
            if damage.contains(CONSTRUCT_BOX) {
                damage.insert(RestyleDamage::RELAYOUT);
            }
            damage_for_parent |= damage;

            // Invalidate cached layout and consume only the relayout bit.
            let node = &mut self.nodes[anonymous_id];
            if damage.intersects(ONLY_RELAYOUT | CONSTRUCT_BOX) {
                node.clear_layout_cache();
                damage.remove(ONLY_RELAYOUT);
            }

            // Store remaining damage and mark the ancestor path when needed.
            node.set_damage(damage);
            if !damage.is_empty() {
                node.mark_damaged();
            }
        }

        // Restore the ownership list and return the combined damage.
        self.nodes[node_id].anonymous_blocks = anonymous_blocks;
        damage_for_parent
    }

    /// Mark every node in the document with `ALL_DAMAGE` (non-incremental
    /// mode). Iterates the node slotmap directly rather than walking the tree,
    /// which is cheaper and also reaches pseudo-elements and anonymous boxes
    /// without special-casing them. Detached nodes get marked too, which is
    /// harmless: they are reconstructed on re-attachment anyway.
    pub(crate) fn mark_all_damaged(&mut self) {
        for (_, node) in self.nodes.iter_mut() {
            node.insert_damage(ALL_DAMAGE);
        }
    }

    /// Clear damage and the `damaged_descendants`/`dirty_descendants` flags
    /// on all nodes which may carry them, using the `damaged_descendants`
    /// flags to skip clean subtrees (mirroring `propagate_damage_flags`).
    ///
    /// Every node is visited exactly once: DOM nodes through their parent's
    /// `children`, pseudo-elements through their owner's `before`/`after`,
    /// anonymous boxes through their owner's `anonymous_blocks`. An anonymous
    /// box's `children` are DOM nodes already reached through its owner, so
    /// they are not recursed into.
    /// pyro: clears the flags of the boxes a pseudo-element box's content generated (images: text
    /// has none), which no other walk reaches.
    fn clear_generated_children_flags(&mut self, pseudo_id: NodeId) {
        let mut index = 0;
        while let Some(&child) = self.nodes.get(pseudo_id).and_then(|pseudo| pseudo.children.get(index)) {
            if !self.nodes[child].is_text_node() && self.nodes[child].scroll_pseudo().is_none() {
                self.clear_damage_and_dirty_flags(child);
            }
            index += 1;
        }
    }

    pub(crate) fn clear_damage_and_dirty_flags(&mut self, node_id: NodeId) {
        // Anonymous boxes can be freed during construction while still
        // listed in their owner's `anonymous_blocks`.
        let Some(node) = self.nodes.get_mut(node_id) else {
            return;
        };
        let is_anonymous = node.is_anonymous();
        let has_damage = node.damage().is_some_and(|d| !d.is_empty());
        if !has_damage && !node.has_damaged_descendants() && !is_anonymous {
            return;
        }
        let anonymous_blocks = std::mem::take(&mut node.anonymous_blocks);
        let children = std::mem::take(&mut node.children);
        let (checkmark, before, select_label, slider_track, slider_fill, after, picker_icon, picker) = (
            node.checkmark(),
            node.before(),
            node.select_label(),
            node.slider_track(),
            node.slider_fill(),
            node.after(),
            node.picker_icon(),
            node.picker(),
        );
        // pyro: its scroll pseudo-element boxes, and a group's markers (`scroll_markers`).
        let scroll_pseudos = super::scroll_markers::owned_pseudo_nodes(node);
        let is_scroll_group = node
            .scroll_pseudo()
            .is_some_and(|(pseudo, _)| pseudo == style::selector_parser::PseudoElement::ScrollMarkerGroup);

        for anon_id in anonymous_blocks.iter() {
            crate::util::ensure_stack(|| self.clear_damage_and_dirty_flags(*anon_id));
        }
        if !is_anonymous {
            for child in children.iter() {
                // pyro: a child with no damage below it would return at the skip above
                // (`Node::has_no_damage_below`); it is not entered.
                if self.nodes.get(*child).is_none_or(|child| child.has_no_damage_below()) {
                    continue;
                }
                crate::util::ensure_stack(|| self.clear_damage_and_dirty_flags(*child));
            }
        }
        for pseudo_id in [checkmark, before, select_label, slider_track, slider_fill, after, picker_icon, picker].into_iter().flatten() {
            crate::util::ensure_stack(|| self.clear_damage_and_dirty_flags(pseudo_id));
            // pyro: a pseudo-element's children are what its content generates (text, the box
            // of a `content: url()` image), which no other walk reaches: an image's flags are
            // cleared here, or the `mark_damaged` of its load would stop at its stale flag.
            let mut index = 0;
            while let Some(&child) = self.nodes.get(pseudo_id).and_then(|pseudo| pseudo.children.get(index)) {
                if !self.nodes[child].is_text_node() {
                    self.clear_damage_and_dirty_flags(child);
                }
                index += 1;
            }
        }

        for pseudo_id in scroll_pseudos {
            crate::util::ensure_stack(|| self.clear_damage_and_dirty_flags(pseudo_id));
            self.clear_generated_children_flags(pseudo_id);
        }
        if is_scroll_group {
            for &marker in children.iter() {
                crate::util::ensure_stack(|| self.clear_damage_and_dirty_flags(marker));
                self.clear_generated_children_flags(marker);
            }
        }

        let node = &mut self.nodes[node_id];
        node.anonymous_blocks = anonymous_blocks;
        node.children = children;
        // The paint tree is built lazily (`ensure_paint_tree`), possibly after
        // several resolves: remember that this resolve's damage may have
        // changed the node's paint lists before the damage is dropped.
        if node
            .damage()
            .is_some_and(|d| d.contains(RestyleDamage::REBUILD_STACKING_CONTEXT))
        {
            node.flags.insert(NodeFlags::PAINT_TREE_DIRTY);
            // (A table keeps its paint children only across changes inside its
            // cells: whether it changed itself is kept with the flag.)
            if node.flags.contains(NodeFlags::OWN_DAMAGE) {
                node.flags.insert(NodeFlags::PAINT_TREE_OWN_DAMAGE);
            }
        }
        node.clear_damage_mut();
        node.flags.remove(NodeFlags::OWN_DAMAGE | NodeFlags::OWN_LAYOUT_DAMAGE);
        node.unset_damaged_descendants();
        node.unset_dirty_descendants();
    }
}

/// Whether the node's layout children are collected by an ancestor's
/// construction rather than (only) its own, so that construction damage on it
/// must reconstruct its parent too:
/// - `display: inline` boxes: a non-atomic one's content is part of the
///   inline root's inline layout (`find_inline_layout_embedded_boxes`), and a
///   block among any one's children (replaced elements included) changes how
///   the container partitions its children (`is_or_contains_block`);
/// - `display: contents`: its children are hoisted into the parent's box;
/// - table rows, row groups, columns and column groups: they are never layout
///   children; the table collects their cells into its `TableContext` (a
///   part whose own style change reaches layout carries `CONSTRUCT_BOX`
///   from `compute_layout_damage`, so it reaches the table this way too);
/// - list items: their markers are numbered by the list's construction
///   (`collect_list_item_children`).
///
/// Forwarding repeats at each such ancestor, so damage reaches the first box
/// that owns the content (the inline root, the table, the first non-contents
/// ancestor).
fn forwards_construction(node: &Node) -> bool {
    let Some(display) = node.display_style() else {
        return false;
    };
    if display.is_list_item() {
        return true;
    }
    match display.inside() {
        DisplayInside::Contents => true,
        // Replaced inline elements (`<canvas>`, `<svg>`, ...) included, though
        // they are atomic in the inline layout and `is_or_contains_block` does
        // not look through them (pyro): an `<object>` is one only while it
        // shows an image, and its fallback children partition its parent's
        // otherwise.
        DisplayInside::Flow => display.outside() == DisplayOutside::Inline,
        inside => is_table_part_inside(inside),
    }
}

/// Whether the node's style makes it the containing block of out-of-flow
/// boxes below it: positioned, or establishing one for `absolute` or `fixed`
/// boxes (transforms, filters, containment, `will-change`, size containers).
fn style_claims_out_of_flow(node: &Node) -> bool {
    node.primary_styles().is_some_and(|style| {
        let claims = stylo_taffy::convert::containing_block_claims(&style);
        claims.absolute || claims.fixed
    })
}

/// Whether the node is an inline root that claims the out-of-flow boxes of its
/// subtree for a positioned (or filtered) span with an inline box below it
/// (`TextLayout::span_cb_flags`, set by its last layout and added to its
/// layout style). The claim covers every out-of-flow box of the inline root,
/// also those outside the span, whose DOM ancestors may claim nothing.
fn inline_root_claims_out_of_flow(node: &Node) -> bool {
    node.element_data()
        .and_then(|element| element.inline_layout_data.as_deref())
        .is_some_and(|layout| !layout.span_cb_flags.is_empty())
}

/// Table-internal boxes which are not layout children: the table reads them
/// (and their cells) directly.
fn is_table_part_inside(inside: DisplayInside) -> bool {
    matches!(
        inside,
        DisplayInside::TableRow
            | DisplayInside::TableRowGroup
            | DisplayInside::TableHeaderGroup
            | DisplayInside::TableFooterGroup
            | DisplayInside::TableColumn
            | DisplayInside::TableColumnGroup
    )
}

// fn is_fc_root(style: &ComputedValues) -> bool {
//     let display = style.clone_display();
//     let display_inside = display.inside();

//     match display_inside {
//         DisplayInside::Flow => {
//             // Depends on parent context
//             false
//         }

//         DisplayInside::None => true,
//         DisplayInside::FlowRoot => true,
//         DisplayInside::Flex => true,
//         DisplayInside::Grid => true,
//         DisplayInside::Table => true,
//         DisplayInside::TableCell => true,

//         DisplayInside::Contents => false,
//         DisplayInside::TableRowGroup => false,
//         DisplayInside::TableColumn => false,
//         DisplayInside::TableColumnGroup => false,
//         DisplayInside::TableHeaderGroup => false,
//         DisplayInside::TableFooterGroup => false,
//         DisplayInside::TableRow => false,
//     }
// }

pub(crate) fn compute_layout_damage(old: &ComputedValues, new: &ComputedValues) -> RestyleDamage {
    let box_tree_needs_rebuild = || {
        let old_box = old.get_box();
        let new_box = new.get_box();

        // (`visibility` is paint: hit testing and paint read it from the style. Servo's box
        // tree needed it; Blitz's does not, and Stylo gives it `REPAINT` damage.)
        if old_box.display != new_box.display
            || old_box.float != new_box.float
            || old_box.position != new_box.position
            || old_box.used_containment() != new_box.used_containment()
        {
            return true;
        }

        if old.get_font() != new.get_font() {
            return true;
        }

        // pyro: a table is built in its writing mode (vertical ones without anonymous boxes:
        // `table_fixup`), as are the anonymous tables of a box's table parts.
        if old.writing_mode != new.writing_mode {
            return true;
        }

        if new_box.display.outside() == DisplayOutside::Block
            && new_box.display.inside() == DisplayInside::Flow
        {
            let alignment_establishes_new_block_formatting_context = |style: &ComputedValues| {
                style.get_position().align_content.primary() != AlignFlags::NORMAL
            };

            let old_column = old.get_column();
            let new_column = new.get_column();
            if old_box.overflow_x.is_scrollable() != new_box.overflow_x.is_scrollable()
                || old_column.is_multicol() != new_column.is_multicol()
                || old_column.column_span != new_column.column_span
                || alignment_establishes_new_block_formatting_context(old)
                    != alignment_establishes_new_block_formatting_context(new)
            {
                return true;
            }
        }

        if old_box.display.is_list_item() {
            let old_list = old.get_list();
            let new_list = new.get_list();
            if old_list.list_style_position != new_list.list_style_position
                || old_list.list_style_image != new_list.list_style_image
                || (new_list.list_style_image == StyloImage::None
                    && old_list.list_style_type != new_list.list_style_type)
            {
                return true;
            }
        }

        if new.is_pseudo_style() && old.get_counters().content != new.get_counters().content {
            return true;
        }

        false
    };

    // Everything `stylo_to_parley::style` and the inline build read besides the font struct
    // (checked above): parley shapes the text with them.
    let text_shaping_needs_recollect = || {
        if old.clone_direction() != new.clone_direction()
            || old.clone_unicode_bidi() != new.clone_unicode_bidi()
        {
            return true;
        }

        let old_text = old.get_inherited_text();
        let new_text = new.get_inherited_text();
        if !std::ptr::eq(old_text, new_text)
            && (old_text.white_space_collapse != new_text.white_space_collapse
                || old_text.text_wrap_mode != new_text.text_wrap_mode
                || old_text.text_transform != new_text.text_transform
                || old_text.word_break != new_text.word_break
                || old_text.line_break != new_text.line_break
                || old_text.overflow_wrap != new_text.overflow_wrap
                || old_text.letter_spacing != new_text.letter_spacing
                || old_text.word_spacing != new_text.word_spacing
                || old_text.text_rendering != new_text.text_rendering
                // pyro: ruby annotations and emphasis marks are laid out with the text.
                || old_text.text_emphasis_style != new_text.text_emphasis_style
                || old_text.text_emphasis_position != new_text.text_emphasis_position
                || old_text.ruby_position != new_text.ruby_position
                || old_text.ruby_overhang != new_text.ruby_overhang
                || old_text.ruby_align != new_text.ruby_align
                || old_text.hyphenate_limit_lines != new_text.hyphenate_limit_lines)
        {
            return true;
        }

        // `vertical-align` (its longhands) is a span's vertical alignment in parley.
        let old_box = old.get_box();
        let new_box = new.get_box();
        if !std::ptr::eq(old_box, new_box)
            && (old_box.alignment_baseline != new_box.alignment_baseline
                || old_box.baseline_shift != new_box.baseline_shift
                || old_box.baseline_source != new_box.baseline_source)
        {
            return true;
        }

        // pyro: an inline box's inline-axis margin, border and padding are edge boxes in the
        // inline layout it is part of.
        let display = new_box.display;
        if display.outside() == DisplayOutside::Inline
            && display.inside() == DisplayInside::Flow
            && crate::layout::inline::span_edge_widths(old)
                != crate::layout::inline::span_edge_widths(new)
        {
            return true;
        }

        false
    };

    // pyro: a table keeps the layout styles of its parts in its `TableContext`, built
    // with its box: a part's (or the table's) layout change builds it again, as a mutation does
    // (with the text in it shaped as it was: `BOX_DAMAGE`).
    let table_needs_rebuild = || {
        let display = new.get_box().display;
        display.outside() == DisplayOutside::InternalTable || display.inside() == DisplayInside::Table
    };

    #[allow(
        clippy::if_same_then_else,
        reason = "these branches will soon be different"
    )]
    if box_tree_needs_rebuild() {
        ALL_DAMAGE
    } else if text_shaping_needs_recollect() {
        ALL_DAMAGE
    } else if table_needs_rebuild() {
        BOX_DAMAGE
    } else if old.get_position().order != new.get_position().order
        // `position` is unchanged here (else the box tree would be rebuilt), so
        // checking the new style suffices. Out-of-flow children are not flex/grid
        // items: `Node::order()` keys them as 0 regardless of `order`.
        && !matches!(
            new.get_box().position,
            Position::Absolute | Position::Fixed
        )
    {
        RestyleDamage::RELAYOUT | REORDER_CHILDREN
    } else {
        // This element needs to be laid out again, but does not have any damage to
        // its box. In the future, we will distinguish between types of damage to the
        // fragment as well.
        RestyleDamage::RELAYOUT
    }
}

/// Stable-sort a flex/grid container's freshly constructed `layout_children`
/// (in document order) by `order`. Skips the sort when every child has the
/// default `order` (0).
pub(crate) fn sort_layout_children_by_order(
    nodes: &NodeTree,
    layout_children: &mut ThinVec<NodeId>,
) {
    if layout_children.iter().all(|id| nodes[*id].order() == 0) {
        return;
    }
    layout_children.sort_by_cached_key(|id| nodes[*id].order());
}

impl BaseDocument {
    pub(crate) fn invalidate_inline_contexts(&mut self) {
        let scale = self.viewport.scale();
        // Fonts or the scale changed: layouts built before are stale.
        self.layout_ctx.clear_build_cache();
        self.thread_layout_contexts.clear();
        self.thread_font_contexts.clear();

        let font_ctx = &self.font_ctx;
        let layout_ctx = &mut self.layout_ctx;

        let mut anon_nodes = Vec::new();

        for (_, node) in self.nodes.iter_mut() {
            if !(node.flags.contains(NodeFlags::IS_IN_DOCUMENT)) {
                continue;
            }

            let Some(element) = node.data.downcast_element_mut() else {
                continue;
            };

            if element.inline_layout_data.is_some() {
                if node.is_anonymous() {
                    anon_nodes.push(node.id);
                } else {
                    node.insert_damage(ALL_DAMAGE);
                }
            } else if let Some(input) = element.text_input_data_mut() {
                input.editor.set_scale(scale);
                let mut font_ctx = font_ctx.lock().unwrap();
                input.editor.refresh_layout(&mut font_ctx, layout_ctx);
                input.layout_dirty = false;
                // pyro: the placeholder is shaped again too (a textarea's is broken into
                // lines again by the relayout).
                if let Some(placeholder) = input.placeholder.as_deref_mut() {
                    placeholder.relayout(&mut font_ctx, layout_ctx, scale, None);
                }
                node.insert_damage(ONLY_RELAYOUT);
            }
        }

        for node_id in anon_nodes {
            if let Some(parent_id) = *(self.nodes[node_id].layout_parent.get_mut()) {
                self.nodes[parent_id].insert_damage(ALL_DAMAGE);
            }
        }
    }

    /// pyro: an element whose own `content` is one image (`content: url(a.png)`, or an
    /// `image-set()`) shows that image in place of its children, laid out as an `<img>` of it
    /// (CSS Content 3 §2: the element is replaced). Elements that are something else already
    /// (an `<img>`, a canvas, an input) keep being that; when the style no longer says so, the
    /// element is built from its children again.
    fn flush_content_image(&mut self, node_id: NodeId) {
        use crate::node::SpecialElementData;
        use style::values::computed::{Content, ContentItem};
        let node = &self.nodes[node_id];
        if node.is_anonymous() {
            return;
        }
        let Some(element) = node.element_data() else { return };
        let wanted = node.primary_styles().and_then(|style| {
            let Content::Items(items) = &style.get_counters().content else { return None };
            let [ContentItem::Image(image)] = &items.items[..] else { return None };
            match crate::util::unfiltered_image(image) {
                StyloImage::Url(ComputedUrl::Valid(url, modifiers)) => {
                    // pyro: requested as its `url()` says: the style sheet it was written in as
                    // referrer under that sheet's policy (`net::url_fetch_options`).
                    let options = self.request_options(crate::net::url_fetch_options(
                        modifiers.as_deref(),
                        Some(&self.inline_urls),
                        Some(&self.sheet_policies),
                    ));
                    Some((url.as_str().to_string(), crate::util::image_resolution(image), options))
                }
                _ => None,
            }
        });
        let wanted_options = wanted.as_ref().map(|(_, _, options)| options.clone()).unwrap_or_default();
        let wanted = wanted.map(|(url, density, _)| (url, density));
        // pyro: one gradient or `cross-fade()`: the element shows it.
        let gradient = node.primary_styles().is_some_and(|style| crate::util::content_gradient(&style).is_some())
            && matches!(element.special_data, SpecialElementData::None)
            && !crate::layout::replaced::is_replaced_element(&element.name.local);
        let cross_fade = node.primary_styles().is_some_and(|style| crate::util::content_cross_fade(&style).is_some())
            && matches!(element.special_data, SpecialElementData::None)
            && !crate::layout::replaced::is_replaced_element(&element.name.local);
        if element.content_gradient() != gradient || element.content_cross_fade() != cross_fade {
            let node = &mut self.nodes[node_id];
            let element = node.element_data_mut().unwrap();
            element.set_content_gradient(gradient);
            element.set_content_cross_fade(cross_fade);
            node.clear_layout_cache();
            node.insert_damage(ALL_DAMAGE);
            node.mark_damaged();
            return;
        }
        let same_content_image = match element.rare() {
            Some(r) => r.content_image == wanted && r.content_image_options == wanted_options,
            None => wanted.is_none() && wanted_options == Default::default(),
        };
        if same_content_image {
            return;
        }
        let had = element.content_image().is_some();
        // pyro: an `<img>` or a `<video>` shows the image of its `content: url()` in place of its own
        // (Blink; WPT css-content `element-replacement-image-src.tentative`,
        // `element-replacement-on-replaced-element.tentative`).
        let own_image = matches!(element.name.local.as_ref(), "img" | "video")
            && matches!(element.special_data, SpecialElementData::Image(_));
        if !had && !own_image && !matches!(element.special_data, SpecialElementData::None) {
            return;
        }
        let node = &mut self.nodes[node_id];
        let element = node.element_data_mut().unwrap();
        element.special_data = SpecialElementData::None;
        let had_content_image = had;
        let rare = element.rare_mut();
        rare.content_image = wanted.clone();
        rare.content_image_options = wanted_options.clone();
        node.clear_layout_cache();
        node.insert_damage(ALL_DAMAGE);
        node.mark_damaged();
        if wanted.is_some() || had_content_image {
            self.record_image_owner_with_parent(node_id);
        }
        if let Some((url, _)) = wanted {
            self.load_generated_image(node_id, &url, &wanted_options);
        }
    }

    /// Flush the image layers of nodes whose style changed during the last
    /// style traversal (or whose pseudo-element boxes were (re)constructed).
    pub(crate) fn flush_pending_style_images(&mut self) {
        let mut pending = std::mem::take(&mut self.pending_style_image_nodes);
        pending.sort_unstable();
        pending.dedup();
        for node_id in pending {
            // Anonymous boxes (including pseudo-elements) can be removed from
            // the slab between queueing and flushing; skip stale IDs.
            if !self.nodes.contains_key(node_id) {
                continue;
            }
            self.flush_image_layers_from_style(node_id, ImageLayerKind::Background);
            self.flush_image_layers_from_style(node_id, ImageLayerKind::Mask);
            self.flush_image_layers_from_style(node_id, ImageLayerKind::BorderImage);
            self.flush_image_layers_from_style(node_id, ImageLayerKind::ListStyle);
            self.flush_image_layers_from_style(node_id, ImageLayerKind::Shape);
            self.flush_image_layers_from_style(node_id, ImageLayerKind::Cursor);
            self.flush_image_layers_from_style(node_id, ImageLayerKind::ContentCrossFade);
            self.flush_content_image(node_id);
            #[cfg(feature = "svg")]
            self.flush_svg_references_from_style(node_id);
        }
    }

    /// pyro: the SVG documents an element's `clip-path`, `filter` (and, on an SVG element, its
    /// `filter` and `mask` attributes) reference elements of (`url(shapes.svg#clip)`,
    /// `node::reference_candidates`), into `ElementData::reference_images`, fetched as images
    /// are (an SVG image keeps its source): blitz-paint and the inline SVG serializer take the
    /// referenced element from that source. A reference into this document gets an entry
    /// without an image.
    #[cfg(feature = "svg")]
    fn flush_svg_references_from_style(&mut self, node_id: NodeId) {
        use crate::node::{ImageData, ReferenceCandidate, reference_candidates};
        use crate::util::ImageType;
        use style::servo_arc::Arc as ServoArc;
        let doc_id = self.id();
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        let style = {
            let stylo_element_data = node.try_stylo_element_data().and_then(|s| s.get());
            let primary_styles = stylo_element_data.as_ref().and_then(|data| data.styles.get_primary());
            let Some(style) = primary_styles else {
                return;
            };
            style.clone()
        };
        let Some(elem) = node.data.downcast_element() else {
            return;
        };
        let candidates = reference_candidates(elem, &style);
        if candidates.is_empty() && elem.reference_images().is_empty() {
            return;
        }
        // pyro: a `url()` with request URL modifiers is fetched as they say (CSS Values 5 § 4.5.4).
        let urls: Vec<Option<(ServoArc<url::Url>, blitz_traits::net::FetchOptions)>> = candidates
            .into_iter()
            .map(|candidate| match candidate {
                ReferenceCandidate::Url(url, modifiers) => {
                    Some((url.clone(), crate::net::url_fetch_options(modifiers, Some(&self.inline_urls), Some(&self.sheet_policies))))
                }
                ReferenceCandidate::Attr(raw) => {
                    self.resolve_url(raw).map(|url| (ServoArc::new(url), Default::default()))
                }
            })
            .collect();
        let old: ThinVec<Option<ImageResourceData>> = elem.reference_images().into();
        let mut new: ThinVec<Option<ImageResourceData>> = ThinVec::with_capacity(urls.len());
        for (idx, url) in urls.into_iter().enumerate() {
            let Some((url, options)) = url else {
                new.push(None);
                continue;
            };
            // pyro: SVG 2 § 17.2.1 URL processing requires CORS mode for external SVG resource
            // documents, unless a CSS `cross-origin()` modifier already specifies otherwise;
            // kept only for the same request (URL, mode, integrity, referrer policy, client).
            let mut options = self.request_options(options);
            if options.cors.is_none() {
                options.cors = Some(blitz_traits::net::CorsCredentials::SameOrigin);
            }
            if let Some(kept) = old.get(idx).and_then(Option::as_ref).filter(|kept| kept.is_request(&url, &options)) {
                new.push(Some(kept.clone()));
                continue;
            }
            // An element of this document: nothing to load.
            if self.is_document_url(&url) {
                new.push(Some(
                    ImageResourceData { url, status: Status::Ok, image: ImageData::None, options: Default::default() }
                        .with_options(options),
                ));
                continue;
            }
            let key = options.cache_key(url.as_str());
            let url_str = key.as_str();
            let kind = ImageType::Reference(idx);
            if let Some(cached_image) = self.image_cache.get(url_str) {
                new.push(Some(ImageResourceData {
                    url: url.clone(),
                    status: Status::Ok,
                    image: cached_image.clone(),
                    options: options.clone(),
                }));
            } else if let Some(waiting_list) = self.pending_images.get_mut(url_str) {
                waiting_list.push((node_id, kind));
                new.push(Some(ImageResourceData::new(url.clone()).with_options(options.clone())));
            } else {
                self.pending_images.insert(url_str.to_string(), vec![(node_id, kind)]);
                let mut request = crate::net::stamped_request((*url).clone(), self.abort_signal.as_ref());
                request.options = options.clone().for_destination(blitz_traits::net::Destination::Image);
                self.net_provider.fetch(
                    doc_id,
                    request,
                    ResourceHandler::boxed(
                        self.tx.clone(),
                        doc_id,
                        None,
                        self.shell_provider.clone(),
                        ImageHandler::new(kind, &self.raster_budget).options(options.clone()).document(&self.url),
                    ),
                );
                new.push(Some(ImageResourceData::new(url.clone()).with_options(options)));
            }
        }
        let loaded = new.iter().flatten().any(|data| !matches!(data.image, ImageData::None));
        let has_refs = !new.is_empty();
        let mut had_refs = false;
        if let Some(elem) = self.nodes.get_mut(node_id).and_then(|node| node.data.downcast_element_mut()) {
            let rare = elem.rare_mut();
            had_refs = !rare.reference_images.is_empty();
            rare.reference_images = new;
        }
        if has_refs || had_refs {
            self.record_image_owner_with_parent(node_id);
        }
        // From the cache: an inline `<svg>` is written again with the document.
        if loaded {
            self.damage_inline_svg_root(node_id);
        }
    }

    /// Flush a CSS image layer list (`background-image` or `mask-image`) from style
    /// to dedicated storage on the node, fetching any images which are not yet loaded.
    pub(crate) fn flush_image_layers_from_style(&mut self, node_id: NodeId, kind: ImageLayerKind) {
        // pyro: a list item's `::marker` whose `content` is one image shows that image instead of
        // its `list-style-image` (CSS Lists 3 § 3.2): it loads in the list-style slot.
        let marker_image = match kind {
            ImageLayerKind::ListStyle => super::list::marker_content_image(self, node_id),
            _ => None,
        };
        let doc_id = self.id();
        // pyro: requests made with other than the defaults are this (frame) document's
        // (`BaseDocument::request_options`).
        let client_options = self.request_options(blitz_traits::net::FetchOptions {
            cors: Some(blitz_traits::net::CorsCredentials::SameOrigin),
            ..Default::default()
        });
        let document_url: url::Url = self.url().clone();
        let node = self.nodes.get_mut(node_id).unwrap();
        // Clone the primary style `Arc` into an owned value so the immutable
        // borrow of `node` (held by the stylo element data guard) is released
        // before we take a mutable borrow of `node.data` below.
        let style = {
            let stylo_element_data = node.try_stylo_element_data().and_then(|s| s.get());
            let primary_styles = stylo_element_data
                .as_ref()
                .and_then(|data| data.styles.get_primary());
            let Some(style) = primary_styles else {
                return;
            };
            style.clone()
        };
        let Some(elem) = node.data.downcast_element_mut() else {
            return;
        };

        let border_sources = border_image_sources(&style);
        let cursor_sources = cursor_images(&style);
        let cross_fade_sources = crate::util::content_cross_fade(&style)
            .map(std::slice::from_ref)
            .unwrap_or(&[]);
        let style_images: &[style::values::computed::Image] = match kind {
            ImageLayerKind::Background => &style.get_background().background_image.0,
            ImageLayerKind::Mask => &style.get_svg().mask_image.0,
            // pyro: `mask-border-source` loads as the second border image.
            ImageLayerKind::BorderImage => &border_sources[..],
            ImageLayerKind::ListStyle => {
                std::slice::from_ref(marker_image.as_ref().unwrap_or(&style.get_list().list_style_image))
            }
            ImageLayerKind::Shape => shape_image(&style),
            ImageLayerKind::Cursor => &cursor_sources[..],
            ImageLayerKind::ContentCrossFade => cross_fade_sources,
        };

        // pyro: the layers' images, then the `url()`s of their `cross-fade()`s (`image_slots`); a
        // `filter()` image loads the image it filters.
        let slots = match kind {
            ImageLayerKind::Background | ImageLayerKind::Mask | ImageLayerKind::ContentCrossFade => {
                crate::util::image_slots(style_images)
            }
            _ => style_images.iter().map(crate::util::unfiltered_image).collect(),
        };
        let len = slots.len();
        if len == 0 && elem.rare().is_none() {
            return;
        }
        let rare = elem.rare_mut();
        let elem_images = match kind {
            ImageLayerKind::Background => &mut rare.background_images,
            ImageLayerKind::Mask => &mut rare.mask_images,
            ImageLayerKind::BorderImage => &mut rare.border_images,
            ImageLayerKind::ListStyle => &mut rare.list_style_images,
            ImageLayerKind::Shape => &mut rare.shape_images,
            ImageLayerKind::Cursor => &mut rare.cursor_images,
            ImageLayerKind::ContentCrossFade => &mut rare.content_cross_fade_images,
        };
        let prev_len = elem_images.len();
        elem_images.resize(len, None);

        for idx in 0..len {
            let style_image = slots[idx];
            let new_image = match style_image {
                StyloImage::Url(ComputedUrl::Valid(new_url, modifiers)) => {

                    // pyro: a `shape-outside` image is fetched with CORS (anonymous), and a
                    // cross-origin one kept apart from the same URL fetched without (CSS Shapes 1
                    // § 4.1): one that fails the CORS check is no shape (`none`), and one loaded
                    // for an `<img>` never stands in for it. The mode holds for the whole fetch,
                    // redirects included (a same-origin URL may redirect to another origin without
                    // CORS permission), so a same-origin one is kept apart too; only a `data:` URL,
                    // which cannot redirect, is the same response either way. So is a `mask-image`
                    // (CSS Masking 1 § 6.2: a potentially CORS-enabled fetch in "Anonymous" mode):
                    // a cross-origin mask the CORS check does not pass is no mask image.
                    //
                    // pyro: a `url()` with request URL modifiers is fetched as they say (CSS Values 5
                    // § 4.5.4), its response kept apart from the same URL fetched otherwise.
                    // (An inline sheet's referrer is the document: by its identity, `url_fetch_options`.)
                    let mut options =
                        crate::net::url_fetch_options(modifiers.as_deref(), Some(&self.inline_urls), Some(&self.sheet_policies));
                    if matches!(kind, ImageLayerKind::Shape | ImageLayerKind::Mask)
                        && options.cors.is_none()
                        && new_url.scheme() != "data"
                    {
                        options.cors = Some(blitz_traits::net::CorsCredentials::SameOrigin);
                    }
                    if !options.is_default() {
                        options.client = client_options.client.clone();
                    }
                    // pyro: kept only for the same request (URL, mode, integrity, referrer policy,
                    // client): a changed `integrity()` asks again, and its response alone goes in.
                    if elem_images[idx].as_ref().is_some_and(|data| data.is_request(new_url, &options)) {
                        continue;
                    }
                    // A fragment-only mask refers to an SVG element in this document.
                    // Keep its slot in sync without issuing an image request.
                    if matches!(kind, ImageLayerKind::Mask)
                        && modifiers.as_ref().is_some_and(|m| m.is_local_fragment())
                    {
                        elem_images[idx] = Some(ImageResourceData {
                            url: new_url.clone(), status: Status::Ok, image: crate::node::ImageData::None, options,
                        });
                        continue;
                    }
                    let key = options.cache_key(new_url.as_str());
                    // Check cache first
                    let url_str = key.as_str();
                    if let Some(cached_image) = self.image_cache.get(url_str) {
                        #[cfg(feature = "tracing")]
                        tracing::info!("Loading image {url_str} from cache");
                        Some(ImageResourceData {
                            url: new_url.clone(),
                            status: Status::Ok,
                            image: cached_image.clone(),
                            options: options.clone(),
                        })
                    } else if let Some(waiting_list) = self.pending_images.get_mut(url_str) {
                        // Image is already being fetched, queue this node
                        #[cfg(feature = "tracing")]
                        tracing::info!("Image {url_str} already pending, queueing node {node_id}");
                        waiting_list.push((node_id, kind.image_type(idx)));
                        Some(ImageResourceData::new(new_url.clone()).with_options(options.clone()))
                    } else {
                        // Start fetch and track as pending
                        #[cfg(feature = "tracing")]
                        tracing::info!("Fetching image {url_str}");
                        self.pending_images
                            .insert(url_str.to_string(), vec![(node_id, kind.image_type(idx))]);

                        let mut request =
                            crate::net::stamped_request((**new_url).clone(), self.abort_signal.as_ref());
                        request.options = options.clone().for_destination(blitz_traits::net::Destination::Image);
                        self.net_provider.fetch(
                            doc_id,
                            request,
                            ResourceHandler::boxed(
                                self.tx.clone(),
                                doc_id,
                                None, // Don't pass node_id, we'll handle via pending_images
                                self.shell_provider.clone(),
                                ImageHandler::new(kind.image_type(idx), &self.raster_budget).options(options.clone()).document(&document_url),
                            ),
                        );

                        Some(ImageResourceData::new(new_url.clone()).with_options(options))
                    }
                }
                _ => None,
            };

            // Element will always exist due to resize_with above
            elem_images[idx] = new_image;
        }
        if len > 0 || prev_len > 0 {
            self.record_image_owner_with_parent(node_id);
        }
    }
}

/// pyro: the image a float's `shape-outside` names (none or one; none for an element that is not
/// a float, which `shape-outside` does not apply to: nothing is fetched for it).
/// pyro: the `cursor: url(...)` images of `style`.
pub(crate) fn cursor_images(style: &style::properties::ComputedValues) -> Vec<style::values::computed::Image> {
    style.get_cursor().images.iter().map(|c| c.image.clone()).collect()
}

pub(crate) fn shape_image(style: &style::properties::ComputedValues) -> &[style::values::computed::Image] {
    match &style.get_box().shape_outside {
        style::values::computed::basic_shape::ShapeOutside::Image(image) => std::slice::from_ref(image),
        _ => &[],
    }
}

/// pyro: the images an element's `border_images` load: `border-image-source`, then
/// `mask-border-source` when it has one (else just the first).
pub(crate) fn border_image_sources(
    style: &style::properties::ComputedValues,
) -> smallvec::SmallVec<[style::values::computed::Image; 2]> {
    let mut sources = smallvec::smallvec![style.get_border().border_image_source.clone()];
    let mask = &style.get_svg().mask_border_source;
    if !matches!(mask, style::values::computed::Image::None) {
        sources.push(mask.clone());
    }
    sources
}

#[cfg(test)]
mod shape_image_tests {
    use crate::node::{ImageData, Status};
    use crate::{Attribute, BaseDocument, DocumentConfig, qual_name};
    use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
    use std::sync::{Arc, Mutex};

    /// Records each request (URL, CORS mode) and keeps its handler to answer later.
    #[derive(Default)]
    struct Recorder {
        requests: Mutex<Vec<(String, bool, Option<Box<dyn NetHandler>>)>>,
    }
    impl NetProvider for Recorder {
        fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
            let cors = crate::net::is_cors_request(&request);
            self.requests.lock().unwrap().push((request.url.to_string(), cors, Some(handler)));
        }
    }
    impl Recorder {
        fn requests(&self) -> Vec<(String, bool)> {
            self.requests.lock().unwrap().iter().map(|(u, c, _)| (u.clone(), *c)).collect()
        }
        /// Answers the request for `url` with `body` (empty: a failure, as a failed CORS check).
        fn answer(&self, url: &str, body: &str) {
            let handler = {
                let mut requests = self.requests.lock().unwrap();
                requests.iter_mut().find(|(u, _, h)| u == url && h.is_some()).and_then(|(_, _, h)| h.take())
            };
            handler.expect("a pending request").bytes(url.to_string(), Bytes::from(body.to_string()));
        }
    }

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="5" height="10"/></svg>"#;

    fn doc_with(css: &str) -> (BaseDocument, Arc<Recorder>, crate::NodeId) {
        doc_cached(css, None)
    }

    /// With an image already loaded without CORS (an `<img>`'s) at `cached`, the document at
    /// `http://page.test/`.
    fn doc_cached(css: &str, cached: Option<&str>) -> (BaseDocument, Arc<Recorder>, crate::NodeId) {
        let net = Arc::new(Recorder::default());
        let mut doc = BaseDocument::new(DocumentConfig {
            net_provider: Some(net.clone()),
            base_url: Some("http://page.test/".into()),
            ..Default::default()
        });
        if let Some(url) = cached {
            let svg = crate::util::parse_svg_image(SVG.as_bytes()).expect("svg");
            doc.image_cache.insert(url.into(), ImageData::Svg(svg.into()));
        }
        let root = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        let div = mutator.create_element(qual_name!("div"), vec![Attribute { name: qual_name!("style"), value: css.into() }]);
        mutator.append_children(body, &[div]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root, &[html]);
        drop(mutator);
        doc.resolve(0.0);
        (doc, net, div)
    }

    /// The shape image slot: (URL, loaded OK, has an image).
    fn shape(doc: &BaseDocument, div: crate::NodeId) -> Option<(String, bool, bool)> {
        let el = doc.nodes[div].element_data()?;
        el.shape_images()
            .first()?
            .as_ref()
            .map(|s| (s.url.to_string(), matches!(s.status, Status::Ok), !matches!(s.image, ImageData::None)))
    }

    #[test]
    fn shape_images_load_with_cors_apart_from_other_images() {
        // Even when not a float, shape-outside: url(...) fetches in CORS mode (WPT fetch-request-css-images).
        let (_, net, _) = doc_with("shape-outside: url(http://other.test/a.svg)");
        assert_eq!(net.requests(), vec![("http://other.test/a.svg".to_string(), true)]);

        // An image of that URL already loaded without CORS (an `<img>`'s) does not stand in.
        let url = Some("http://other.test/a.svg");
        let (_, net, _) = doc_cached("float: left; shape-outside: url(http://other.test/a.svg)", url);
        assert_eq!(net.requests(), vec![("http://other.test/a.svg".to_string(), true)]);
        // A same-origin one is fetched in CORS mode too: its URL may redirect to another origin
        // that grants no CORS permission (security review finding 2), so an image of it loaded
        // without CORS does not stand in either.
        let (_, net, _) = doc_cached("float: left; shape-outside: url(http://page.test/a.svg)", Some("http://page.test/a.svg"));
        assert_eq!(net.requests(), vec![("http://page.test/a.svg".to_string(), true)]);
        let (mut doc, net, div) = doc_cached("float: left; shape-outside: url(http://other.test/a.svg)", url);
        // The CORS check fails (an empty body): no shape (as `none`).
        net.answer("http://other.test/a.svg", "");
        doc.handle_messages();
        let (_, ok, loaded) = shape(&doc, div).expect("a slot");
        assert!(!loaded && !ok);
    }

    #[test]
    fn a_late_image_the_shape_no_longer_names_is_not_its_shape() {
        let (mut doc, net, div) = doc_with("float: left; shape-outside: url(http://x.test/a.svg)");
        let mut mutator = doc.mutate();
        mutator.set_attribute(div, qual_name!("style"), "float: left; shape-outside: url(http://x.test/b.svg)");
        drop(mutator);
        doc.resolve(0.0);
        assert_eq!(net.requests().len(), 2, "{:?}", net.requests());
        // B first, then A late: B stays.
        net.answer("http://x.test/b.svg", SVG);
        doc.handle_messages();
        net.answer("http://x.test/a.svg", SVG);
        doc.handle_messages();
        let (url, ok, loaded) = shape(&doc, div).expect("a slot");
        assert_eq!(url, "http://x.test/b.svg");
        assert!(loaded && ok);
        // A only: the slot names B, still loading.
        let (mut doc, net, div) = doc_with("float: left; shape-outside: url(http://x.test/a.svg)");
        let mut mutator = doc.mutate();
        mutator.set_attribute(div, qual_name!("style"), "float: left; shape-outside: url(http://x.test/b.svg)");
        drop(mutator);
        doc.resolve(0.0);
        net.answer("http://x.test/a.svg", SVG);
        doc.handle_messages();
        let (url, _, loaded) = shape(&doc, div).expect("a slot");
        assert_eq!(url, "http://x.test/b.svg");
        assert!(!loaded, "A's image went into B's slot");
    }
}
