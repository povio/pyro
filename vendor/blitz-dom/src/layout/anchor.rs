use crate::{BaseDocument, Node};
use stylo_taffy::{CopyStyleGetters, WritingModeExt};
use euclid::default::{Point3D, Transform3D};

fn projected_bounds(matrix: &Transform3D<f64>, origin: taffy::Point<f32>, size: taffy::Size<f32>) -> Option<taffy::Rect<f32>> {
    let mut bounds = taffy::Rect { left: f32::INFINITY, right: f32::NEG_INFINITY, top: f32::INFINITY, bottom: f32::NEG_INFINITY };
    for x in [origin.x, origin.x + size.width] {
        for y in [origin.y, origin.y + size.height] {
            let point = matrix.transform_point3d(Point3D::new(x.into(), y.into(), 0.0))?;
            bounds.left = bounds.left.min(point.x as f32);
            bounds.right = bounds.right.max(point.x as f32);
            bounds.top = bounds.top.min(point.y as f32);
            bounds.bottom = bounds.bottom.max(point.y as f32);
        }
    }
    Some(bounds)
}

impl Node {
    /// Whether the box is hidden by `position-visibility` (a box whose anchor is clipped, or that
    /// overflows its containing block, or has no valid anchor): it and what is painted inside it
    /// are left out of paint and hit testing.
    pub fn hidden_by_anchor(&self) -> bool {
        self.hidden_alone(0)
    }

    /// Whether the box, or a box it is in, is hidden by `position-visibility`. A box painted outside
    /// its parent's paint (a positioned descendant with a `z-index`, hoisted to an ancestor
    /// stacking context) is hidden with that parent (css-anchor-position-1 § position-visibility;
    /// Chrome skips the hidden box's whole subtree: WPT
    /// `position-visibility-anchors-visible-stacked-child`). One atomic load on a page that never
    /// hid a box.
    pub fn hidden_by_anchor_in_ancestry(&self) -> bool {
        if !self.tree().anchor_hiding.load(std::sync::atomic::Ordering::Relaxed) { return false; }
        self.hidden_in_ancestry(0)
    }

    /// Whether the box, or a box it is in, is hidden by `position-visibility`.
    fn hidden_in_ancestry(&self, depth: u8) -> bool {
        if self.hidden_alone(depth) { return true; }
        let tree = self.tree();
        let mut cursor = self.parent;
        for _ in 0..tree.len() {
            let Some(parent) = cursor.and_then(|id| tree.get(id)) else { break };
            if parent.hides_by_position_visibility() && parent.hidden_alone(depth) { return true; }
            cursor = parent.parent;
        }
        false
    }

    /// Whether `position-visibility` can hide this box (it has a check, or a visibility anchor).
    fn hides_by_position_visibility(&self) -> bool {
        self.flags.contains(crate::node::NodeFlags::POSITION_VISIBILITY_CHECK)
            || self.anchor_visibility_target().is_some()
            || self.anchor_invalid()
    }

    /// Whether the box itself is hidden by `position-visibility`, not counting the boxes it is in.
    /// An `anchors-visible` box is hidden when its anchor is clipped by an ancestor's overflow, is
    /// not visible, is inside a hidden box, or is itself hidden (a chain of anchors), solved once
    /// per geometry generation. `depth` bounds the chains of anchors inside hidden boxes.
    fn hidden_alone(&self, depth: u8) -> bool {
        if self.anchor_visibility_target().is_none() {return self.anchor_hidden() || self.anchor_invalid();}
        let mut target = self;
        let tree = self.tree();
        let generation = tree.geometry_generation();
        {
            let mut cache = tree.anchor_visibility.lock().unwrap();
            if cache.0 != generation { cache.1.clear(); cache.0 = generation; }
        }
        let mut path = Vec::new();
        let hidden = 'chain: loop {
            if let Some(&cached) = tree.anchor_visibility.lock().unwrap().1.get(&target.id) { break cached; }
            if path.len() >= tree.len() { break false; }
            path.push(target.id);
            tree.anchor_clip_steps.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
            if target.anchor_hidden() || target.anchor_invalid() {
                break true;
            }
            let Some(anchor) = target.anchor_visibility_target().and_then(|id| tree.get(id)) else { break false };
            if anchor
                .primary_styles()
                .is_some_and(|s| s.clone_visibility() != style::computed_values::visibility::T::Visible)
            {
                break true;
            }
            let layout = anchor.final_layout();
            let sticky = anchor.sticky_offset();
            let (mut x, mut y) = (layout.location.x + sticky.x as f32, layout.location.y + sticky.y as f32);
            let mut right = x + layout.size.width;
            let mut bottom = y + layout.size.height;
            let mut cursor = anchor.containing_block().or_else(|| anchor.inline_root_ancestor().map(|n| n.id));
            for _ in 0..tree.len() {
                if cursor == target.containing_block() {
                    break;
                }
                let Some(parent) = cursor.and_then(|id| tree.get(id)) else { break };
                tree.anchor_clip_steps.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                let layout = parent.final_layout();
                let scroll = parent.scroll_offset();
                x -= scroll.x as f32;
                right -= scroll.x as f32;
                y -= scroll.y as f32;
                bottom -= scroll.y as f32;
                if let Some(style) = parent.primary_styles() {
                    use style::values::computed::Overflow;
                    if style.clone_overflow_x() != Overflow::Visible {
                        x = x.max(layout.border.left);
                        right = right.min(layout.size.width - layout.border.right);
                        if x >= right && anchor.final_layout().size.width > 0.0 {
                            break 'chain true;
                        }
                    }
                    if style.clone_overflow_y() != Overflow::Visible {
                        y = y.max(layout.border.top);
                        bottom = bottom.min(layout.size.height - layout.border.bottom);
                        if y >= bottom && anchor.final_layout().size.height > 0.0 {
                            break 'chain true;
                        }
                    }
                }
                let parent_sticky = parent.sticky_offset();
                x += layout.location.x + parent_sticky.x as f32;
                right += layout.location.x + parent_sticky.x as f32;
                y += layout.location.y + parent_sticky.y as f32;
                bottom += layout.location.y + parent_sticky.y as f32;
                cursor = parent.containing_block();
            }
            // An anchor inside a box that is hidden (a chained box's own child) is not shown
            // either (WPT `position-visibility-anchors-visible-chained-001`).
            if depth < 8 && anchor.hidden_in_ancestry(depth + 1) {
                break true;
            }
            target = anchor;
        };
        let mut cache = tree.anchor_visibility.lock().unwrap();
        for id in path { cache.1.insert(id,hidden); }
        hidden
    }
}

/// One axis of the position-area grid as `(start edge, end edge, alignment)`: the outer tracks reach
/// the containing block's edges (`low`, `high`), extended to the anchor (`start`, `end`) when it lies
/// (partly) outside (css-anchor-position-1 position-area).
pub(super) fn area_axis(track: style::values::specified::position::PositionAreaTrack, start: f32, end: f32, low: f32, high: f32) -> (f32, f32, taffy::AlignSelf) {
    use style::values::specified::position::PositionAreaTrack as Track;
    use taffy::AlignSelf as Align;
    let (low, high) = (low.min(start), high.max(end));
    match track {
        Track::Start => (low, start, Align::END),
        Track::End => (end, high, Align::START),
        Track::Center => (start, end, Align::CENTER),
        Track::SpanStart => (low, end, Align::END),
        Track::SpanEnd => (start, high, Align::START),
        Track::SpanAll => (low, high, Align::CENTER),
    }
}

impl BaseDocument {
    /// pyro: the position-area rectangle `[left, top, right, bottom]` of an out-of-flow box in the
    /// padding box of its containing block (the inset-modified containing block its `anchor()` insets
    /// measure from; getComputedStyle). `None` without a position-area or a valid anchor, and for a
    /// containing block with a vertical writing mode.
    pub(crate) fn anchor_area_rect(&self, node: &Node) -> Option<[f32; 4]> {
        let style = node.primary_styles()?;
        let pos = style.get_position();
        if pos.position_area.is_none() { return None; }
        let container = self.nodes.get(node.containing_block()?)?;
        let wm = container.primary_styles()?.writing_mode;
        if wm.swaps_axes() { return None; }
        let (_, point, extent) = self.default_anchor_rect(node, container, &style)?;
        let area = pos.position_area.to_physical(wm, style.writing_mode);
        let layout = container.final_layout();
        let (width, height) = (layout.size.width - layout.border.left - layout.border.right, layout.size.height - layout.border.top - layout.border.bottom);
        // The anchor's rect is in the container's border-box coordinates, the area in its padding box's.
        let (point_x, point_y) = (point.x - layout.border.left, point.y - layout.border.top);
        let (left, right, _) = area_axis(area.first.track()?, point_x, point_x + extent.width, 0.0, width);
        let (top, bottom, _) = area_axis(area.second.track()?, point_y, point_y + extent.height, 0.0, height);
        Some([left, top, right, bottom])
    }

    /// pyro: an out-of-flow box with a valid default anchor whose `position-area` is set, or whose
    /// self-alignment on the physical axis is `anchor-center`: its `auto` insets and margins on that
    /// axis resolve to 0 (css-anchor-position-1 § 3.1 position-area, § 4.1 anchor-center; WPT
    /// `auto-inset-margin-getComputedStyle`).
    pub(crate) fn anchor_zeroes_auto(&self, node: &Node, horizontal: bool) -> bool {
        use style::values::specified::align::AlignFlags;
        let Some(style) = node.primary_styles() else { return false };
        let Some(container) = node.containing_block().and_then(|id| self.nodes.get(id)) else { return false };
        let Some(container_style) = container.primary_styles() else { return false };
        let pos = style.get_position();
        let (inline, block) = (pos.justify_self.0.value(), pos.align_self.0.value());
        let (x, y) = if container_style.writing_mode.is_vertical() { (block, inline) } else { (inline, block) };
        let centered = (if horizontal { x } else { y }) == AlignFlags::ANCHOR_CENTER;
        (!pos.position_area.is_none() || centered) && self.default_anchor_rect(node, container, &style).is_some()
    }

    /// pyro: the nearest ancestor of `id` that skips its contents (`content-visibility: hidden`,
    /// or `auto` while not relevant to the user): `id` is in its skipped contents.
    pub(crate) fn skipping_ancestor(&self, id: crate::NodeId) -> Option<crate::NodeId> {
        let mut at = self.nodes.get(id)?.parent;
        while let Some(n) = at {
            let node = &self.nodes[n];
            if node.primary_styles().is_some_and(|s| crate::resolve::skips_contents(node, &s)) {
                return Some(n);
            }
            at = node.parent;
        }
        None
    }

    /// pyro: whether `ancestor` is `id` or one of its ancestors.
    fn is_inclusive_ancestor(&self, ancestor: crate::NodeId, id: crate::NodeId) -> bool {
        let mut at = Some(id);
        while let Some(n) = at {
            if n == ancestor {
                return true;
            }
            at = self.nodes.get(n).and_then(|node| node.parent);
        }
        false
    }

    /// pyro: `node`, an absolutely positioned box with anchor queries, is laid out by this layout
    /// pass: the anchors an earlier pass resolved for it are forgotten (it records the ones it
    /// resolves now, `record_cv_anchor_use`).
    pub(crate) fn touch_cv_anchor_uses(&self, node: crate::NodeId) {
        let pass = self.cv_layout_pass.get();
        let mut uses = self.cv_anchor_uses.borrow_mut();
        if let Some(entry) = uses.get_mut(&node).filter(|entry| entry.0 != pass) {
            *entry = (pass, Vec::new());
        }
    }

    /// pyro: `node`, outside skipped contents, resolved `anchor`: the anchor keeps its
    /// `content-visibility: auto` ancestors relevant to the user (CSS Contain 2 § 4.1, as Chrome),
    /// from the next rendering frame (`commit_cv_anchor_frame`).
    fn record_cv_anchor_use(&self, node: crate::NodeId, anchor: crate::NodeId) {
        if self.skipping_ancestor(node).is_some() {
            return;
        }
        let pass = self.cv_layout_pass.get();
        let mut uses = self.cv_anchor_uses.borrow_mut();
        let entry = uses.entry(node).or_insert_with(|| (pass, Vec::new()));
        if entry.0 != pass {
            *entry = (pass, Vec::new());
        }
        if !entry.1.contains(&anchor) {
            entry.1.push(anchor);
        }
    }

    /// pyro: a rendering frame starts: the anchors positioned boxes (in the document, with anchor
    /// queries, outside skipped contents) resolved at their last layouts hold their ancestors
    /// relevant to the user until the next frame (`update_content_visibility`). Whether that
    /// changed what is held while some `content-visibility: auto` element is tracked (relevance
    /// is then determined again).
    pub fn commit_cv_anchor_frame(&mut self) -> bool {
        use crate::node::NodeFlags;
        use std::collections::HashSet;
        if self.cv_anchor_uses.get_mut().is_empty() && self.cv_anchor_frame.is_empty() {
            return false;
        }
        let nodes = &self.nodes;
        self.cv_anchor_uses.get_mut().retain(|&id, _| {
            nodes.get(id).is_some_and(|n| n.flags.is_in_document() && n.flags.contains(NodeFlags::ANCHOR_QUERIES))
        });
        let mut frame: HashSet<(crate::NodeId, crate::NodeId)> = HashSet::new();
        {
            let uses = self.cv_anchor_uses.borrow();
            for (&positioned, (_, anchors)) in uses.iter() {
                if self.skipping_ancestor(positioned).is_some() {
                    continue;
                }
                for &anchor in anchors {
                    if self.nodes.get(anchor).is_some_and(|n| n.flags.is_in_document()) {
                        frame.insert((anchor, positioned));
                    }
                }
            }
        }
        let changed = frame != self.cv_anchor_frame;
        self.cv_anchor_frame = frame;
        changed && !self.cv_auto.is_empty()
    }

    pub(super) fn anchor_placer_mode(&self, node: &Node) -> stylo_taffy::WritingMode {
        node.containing_block().and_then(|id| self.nodes[id].primary_styles()).map_or(stylo_taffy::WritingMode::empty(), |style| style.writing_mode)
    }

    pub(super) fn anchor_physical_size(&self, node: &Node) -> taffy::Size<f32> {
        self.anchor_placer_mode(node).logical_size(node.unrounded_layout().size)
    }

    fn anchor_physical_layout(&self, node: &Node, placer: &Node) -> taffy::Layout {
        let raw = node.unrounded_layout();
        let Some(style) = placer.primary_styles() else { return *raw };
        let wm = style.writing_mode;
        if !wm.swaps_axes() { return *raw; }
        let x = if wm.is_vertical_lr() { raw.location.y } else { self.anchor_physical_size(placer).width - raw.location.y - raw.size.height };
        taffy::Layout { location: taffy::Point { x, y: raw.location.x }, size: raw.size.transpose(), border: wm.physical_rect(raw.border), padding: wm.physical_rect(raw.padding), ..*raw }
    }

    pub(super) fn uses_anchor_queries(style: &style::properties::ComputedValues) -> bool {
        use style::values::computed::length::{Margin, MaxSize, Size};
        use style::values::computed::position::Inset;
        use style::values::specified::align::AlignFlags;
        let pos = style.get_position();
        let margin = style.get_margin();
        !pos.position_area.is_none()
            || matches!(
                pos.position_anchor.value,
                style::values::specified::position::PositionAnchorKeyword::Ident(_)
                    | style::values::specified::position::PositionAnchorKeyword::MatchParent
            )
            || !pos.position_try_fallbacks.value.is_none()
            || [pos.justify_self.0, pos.align_self.0].iter().any(|v| v.value() == AlignFlags::ANCHOR_CENTER)
            || [&pos.left, &pos.top, &pos.right, &pos.bottom].iter().any(|v| {
                matches!(
                    v,
                    Inset::AnchorFunction(_) | Inset::AnchorSizeFunction(_) | Inset::AnchorContainingCalcFunction(_)
                )
            })
            || [&pos.width, &pos.height, &pos.min_width, &pos.min_height]
                .iter()
                .any(|v| matches!(v, Size::AnchorSizeFunction(_) | Size::AnchorContainingCalcFunction(_)))
            || [&pos.max_width, &pos.max_height]
                .iter()
                .any(|v| matches!(v, MaxSize::AnchorSizeFunction(_) | MaxSize::AnchorContainingCalcFunction(_)))
            || [&margin.margin_top, &margin.margin_right, &margin.margin_bottom, &margin.margin_left]
                .iter()
                .any(|v| matches!(v, Margin::AnchorSizeFunction(_) | Margin::AnchorContainingCalcFunction(_)))
    }
    pub(crate) fn anchor_calc_size(
        &self,
        value: &style::values::computed::LengthPercentage,
        node: &Node,
        container: &Node,
        horizontal: bool,
        style: &style::properties::ComputedValues,
    ) -> Option<style::values::computed::LengthPercentage> {
        use style::values::computed::length_percentage::{CalcNode, Unpacked};
        let Unpacked::Calc(calc) = value.unpack() else { return Some(value.clone()) };
        calc.substitute_anchors(|term| match term {
            CalcNode::AnchorSize(func) => self.anchor_dimension(func, node, container, horizontal, style),
            _ => None,
        })
    }

    pub(crate) fn anchor_dimension<Fallback>(
        &self,
        func: &style::values::generics::length::GenericAnchorSizeFunction<Fallback>,
        node: &Node,
        container: &Node,
        horizontal: bool,
        style: &style::properties::ComputedValues,
    ) -> Option<f32> {
        use style::values::generics::length::AnchorSizeKeyword as Axis;
        let (_, _, extent) = if func.target_element.value.0.is_empty() {
            self.default_anchor_rect(node, container, style)
        } else {
            self.anchor_rect(node, container, &func.target_element.value, func.target_element.scope)
        }?;
        let width = match func.size {
            Axis::None => horizontal,
            Axis::Width => true,
            Axis::Height => false,
            Axis::Block => container.primary_styles()?.writing_mode.is_vertical(),
            Axis::Inline => !container.primary_styles()?.writing_mode.is_vertical(),
            Axis::SelfBlock => style.writing_mode.is_vertical(),
            Axis::SelfInline => !style.writing_mode.is_vertical(),
        };
        Some(if width { extent.width } else { extent.height })
    }
    pub(super) fn default_anchor_rect(&self, node: &Node, container: &Node, style: &style::properties::ComputedValues) -> Option<(crate::NodeId, taffy::Point<f32>, taffy::Size<f32>)> {
        self.default_anchor_rect_depth(node, container, style, 0)
    }

    fn default_anchor_rect_depth(&self, node: &Node, container: &Node, style: &style::properties::ComputedValues, depth: u8) -> Option<(crate::NodeId, taffy::Point<f32>, taffy::Size<f32>)> {
        use style::values::specified::position::PositionAnchorKeyword;
        let pos = style.get_position();
        match &pos.position_anchor.value {
            PositionAnchorKeyword::Ident(name) => self.anchor_rect(node,container,name,pos.position_anchor.scope),
            PositionAnchorKeyword::MatchParent => {
                if depth >= 32 { return None; }
                let mut parent = node.parent.and_then(|id| self.nodes.get(id))?;
                while parent.element_data().is_none() {
                    parent = parent.parent.and_then(|id| self.nodes.get(id))?;
                }
                let parent_style = parent.primary_styles()?;
                if !parent_style.get_box().position.is_absolutely_positioned() {
                    return None;
                }
                let parent_cb = parent
                    .containing_block()
                    .and_then(|id| self.nodes.get(id))
                    .unwrap_or(container);
                let (source, _, _) = self.default_anchor_rect_depth(parent, parent_cb, &parent_style, depth + 1)?;
                // The resolved anchor must be acceptable for `node` in `container` (i.e. inside
                // `container`'s containing block subtree).
                let mut at = Some(source);
                let mut acceptable = false;
                for _ in 0..self.nodes.len() {
                    let Some(cur) = at.and_then(|id| self.nodes.get(id)) else { break };
                    if cur.id == container.id {
                        acceptable = true;
                        break;
                    }
                    at = if cur.is_out_of_flow() {
                        self.unhoisted_containing_block(cur, container).or_else(|| cur.containing_block())
                    } else {
                        cur.layout_parent.get()
                    };
                }
                if !acceptable { return None; }
                self.anchor_geometry(node, container, source, Some(node.id))
            }
            PositionAnchorKeyword::Auto | PositionAnchorKeyword::Normal if !pos.position_area.is_none() || matches!(pos.position_anchor.value,PositionAnchorKeyword::Auto) => {
                // pyro: the implicit anchor of a `::before` / `::after` is its originating element
                // (css-anchor-position-1 § 2.3 implicit anchor element), of a popover its invoker.
                let originating = node.parent.filter(|&p| {
                    self.nodes.get(p).is_some_and(|host| {
                        host.before() == Some(node.id)
                            || host.after() == Some(node.id)
                            || host.picker() == Some(node.id)
                            || host.interest_button() == Some(node.id)
                    })
                });
                let source = self.popover_anchors.get(&node.id).copied().or(originating)?;
                self.nodes.get(source)?;
                self.anchor_lookup_visits.set(self.anchor_lookup_visits.get().saturating_add(1));
                self.anchor_geometry(node,container,source,Some(node.id))
            }
            _ => None,
        }
    }

    pub(super) fn anchor_rect(
        &self,
        node: &Node,
        container: &Node,
        name: &style::values::DashedIdent,
        level: style::rule_tree::CascadeLevel,
    ) -> Option<(crate::NodeId, taffy::Point<f32>, taffy::Size<f32>)> {
        let origin = node.scroll_pseudo().map_or(node.id, |(_, id)| id);
        let scope = level.get_shadow_root_for_scoped(&self.nodes[origin]).map(|root| root.id);
        let key = (scope, name.clone());
        let candidates = self.named_anchor_nodes.get(&key)?;
        let visit = || self.anchor_lookup_visits.set(self.anchor_lookup_visits.get().saturating_add(1));
        let is_boundary = |id: crate::NodeId| {
                let current = &self.nodes[id];
                current.primary_styles().is_some_and(|s| {
                    let boundary = &s.get_box().anchor_scope;
                    boundary.value.includes(name)
                        && boundary.scope.get_shadow_root_for_scoped(current).map(|root| root.id) == scope
                })
        };
        let indexed = candidates.len() > 1;
        let id = if indexed {
            let id = self.anchor_index.borrow_mut().lookup(self, key, origin, node.id, container.id)?;
            visit();
            id
        } else {
            let id = *candidates.iter().next()?;
            visit();
            let boundary = |start| std::iter::successors(Some(start), |&id| self.nodes[id].parent)
                .take(self.nodes.len()).find(|&id| is_boundary(id));
            if boundary(id) != boundary(origin) { return None; }
            id
        };
        self.anchor_geometry(node, container, id, (!indexed).then_some(origin))
    }

    /// pyro: the containing block of an out-of-flow box that no pass has hoisted yet. A box's
    /// `oof_containing_block` is recorded once its claimer's whole out-of-flow pass has run
    /// (`add_hoisted_children`), but an `anchor()` in that same pass reads the anchor's geometry
    /// while the pass is running: the first layout of a `position: absolute` anchor nested in a
    /// box (a `::before`, or a child of an in-flow div) found no containing block and walked its
    /// parent chain instead, adding the in-flow parent's offset. A box that `container` claims and
    /// that sits in its layout subtree is laid out relative to `container` (css-position-3 §3).
    fn unhoisted_containing_block(&self, current: &Node, container: &Node) -> Option<crate::NodeId> {
        if current.oof_containing_block().is_some() { return None; }
        // The root's own pass is the initial containing block's: it claims every absolute and fixed box left
        // over, whatever the root element's own `position` (taffy `perform_oof_layout`, `ContainingBlockClaims::ALL`).
        // Without this, an anchor of the root pass that sits below an in-flow `body` was measured through
        // `body`'s offset (its margin) on the first layout: `left: anchor(right)` came out 8px too far (WPT
        // `at-position-try-cssom`, `anchor-position-top-layer-007`).
        let claims = taffy::CoreStyle::is_containing_block(&container.layout_style());
        if !claims.for_position(current.taffy_position()) && container.parent != Some(self.root_node().id) { return None; }
        let mut at = current.layout_parent.get();
        for _ in 0..self.nodes.len() {
            let id = at?;
            if id == container.id { return Some(id); }
            at = self.nodes[id].layout_parent.get();
        }
        None
    }

    fn anchor_geometry(&self, node: &Node, container: &Node, id: crate::NodeId, mut check_order: Option<crate::NodeId>) -> Option<(crate::NodeId, taffy::Point<f32>, taffy::Size<f32>)> {
        let anchor = &self.nodes[id];
        if id == node.id || (!anchor.flags.is_in_document() && !anchor.is_anonymous()) {
            return None;
        }
        let anchor_style = anchor.primary_styles()?;
        if anchor_style.get_box().display.is_none() {
            return None;
        }
        // pyro: a top-layer box is laid out after non-top-layer boxes and earlier top-layer boxes
        // (css-anchor-position-1 § 2.2 acceptable anchor element; WPT `anchor-position-top-layer-005`, `-006`).
        if !self.top_layer.is_empty() {
            let top_layer_order = |mut at: Option<crate::NodeId>| -> Option<usize> {
                for _ in 0..self.nodes.len() {
                    let cur = at?;
                    if let Some(pos) = self.top_layer.iter().position(|t| t == cur) {
                        return Some(pos);
                    }
                    at = self.nodes.get(cur).and_then(|n| n.parent);
                }
                None
            };
            if let Some(anchor_tl) = top_layer_order(Some(id)) {
                match top_layer_order(Some(node.id)) {
                    None => return None,
                    Some(node_tl) if anchor_tl > node_tl => return None,
                    _ => {}
                }
            }
        }
        // pyro: an anchor in skipped contents is not acceptable (CSS Anchor Positioning 1 § 2.2,
        // as Chrome), unless the positioned box is in the same skipped subtree (WPT css-contain
        // `content-visibility-anchor-positioning-001` to `-003`).
        if let Some(skipper) = self.skipping_ancestor(id) && !self.is_inclusive_ancestor(skipper, node.id) {
            return None;
        }
        #[derive(Clone)]
        struct AnchorPiece {
            point: taffy::Point<f32>,
            extent: taffy::Size<f32>,
            strip: taffy::Point<f32>,
            matrix: Transform3D<f64>,
            own_anchor_transform: Option<taffy::Point<f32>>,
        }
        let mut cursor = id;
        let mut pieces: Vec<AnchorPiece> = Vec::new();
        if anchor.is_split_inline() {
            let parent = anchor.layout_parent.get()?;
            let parent_node = &self.nodes[parent];
            let children = parent_node.layout_children.borrow();
            let children = children.as_ref()?;
            let at = children.iter().position(|&c| c == id)?;
            let own = self.anchor_physical_layout(anchor, parent_node);
            pieces.push(AnchorPiece {
                point: own.location,
                extent: own.size,
                strip: own.location,
                matrix: Transform3D::identity(),
                own_anchor_transform: None,
            });
            let mut include_anon = |anon_id: crate::NodeId| {
                let anon = &self.nodes[anon_id];
                if !anon.is_anonymous() {
                    return;
                }
                let anon_layout = self.anchor_physical_layout(anon, parent_node);
                if let Some(fragments) = anchor.inline_anchor_fragment_boxes_in(anon, anon_layout.size) {
                    for f in fragments {
                        let pt = taffy::Point { x: anon_layout.location.x + f.left, y: anon_layout.location.y + f.top };
                        pieces.push(AnchorPiece {
                            point: pt,
                            extent: taffy::Size { width: f.right - f.left, height: f.bottom - f.top },
                            strip: pt,
                            matrix: Transform3D::identity(),
                            own_anchor_transform: None,
                        });
                    }
                }
            };
            if let Some(before) = at.checked_sub(1) {
                include_anon(children[before]);
            }
            if let Some(&after) = children.get(at + 1) {
                include_anon(after);
            }
            cursor = parent;
        } else if anchor.is_non_atomic_inline() {
            let inline_root = anchor.inline_root_ancestor()?;
            let root_phys = self.anchor_physical_size(inline_root);
            if let Some(fragments) = anchor.inline_anchor_fragment_boxes(root_phys) {
                for f in fragments {
                    let pt = taffy::Point { x: f.left, y: f.top };
                    pieces.push(AnchorPiece {
                        point: pt,
                        extent: taffy::Size { width: f.right - f.left, height: f.bottom - f.top },
                        strip: pt,
                        matrix: Transform3D::identity(),
                        own_anchor_transform: None,
                    });
                }
                if pieces.is_empty() {
                    return None;
                }
                cursor = inline_root.id;
            }
        }
        if pieces.is_empty() {
            pieces.push(AnchorPiece {
                point: taffy::Point::ZERO,
                extent: self.anchor_physical_size(anchor),
                strip: taffy::Point::ZERO,
                matrix: Transform3D::identity(),
                own_anchor_transform: None,
            });
        }
        if let Some(&(canvas_id, [a, b, c, d, e, f])) = self.canvas_drawn_transforms.get(&id) {
            if let Some(canvas) = self.nodes.get(canvas_id) {
                let cl = canvas.unrounded_layout();
                let cx = (cl.border.left + cl.padding.left) as f64;
                let cy = (cl.border.top + cl.padding.top) as f64;
                let m = Transform3D::new(a, b, 0., 0., c, d, 0., 0., 0., 0., 1., 0., e + cx, f + cy, 0., 1.);
                for p in &mut pieces {
                    p.matrix = m;
                    p.point = taffy::Point::ZERO;
                    p.strip = taffy::Point::ZERO;
                }
                cursor = canvas_id;
            }
        }
        for _ in 0..self.nodes.len() {
            if cursor == container.id || cursor == node.id {
                break;
            }
            let current = &self.nodes[cursor];
            if !current.is_out_of_flow()
                && self.column_span_styles
                && current
                    .primary_styles()
                    .is_some_and(|s| s.get_column().column_span == style::values::computed::ColumnSpan::All)
            {
                // A column spanner's containing block is its multicol container, skipping any
                // positioned ancestors between them.
                let mut up = current.layout_parent.get();
                let mut between = false;
                while let Some(m) = up {
                    if m == container.id {
                        between = true;
                    } else if self.is_column_spanner_of(m, cursor) && super::multicol::is_multicol_node(&self.nodes[m]) {
                        if between {
                            return None;
                        }
                        break;
                    }
                    up = self.nodes[m].layout_parent.get();
                }
            }
            let parent = if current.is_out_of_flow() { self.unhoisted_containing_block(current, container).or_else(|| current.containing_block()) } else { current.layout_parent.get() };
            let Some(parent) = parent else { break };
            if current.is_out_of_flow() && parent == container.id && let Some(origin) = check_order.take() && !self.compare_document_order(cursor, origin).is_lt() { return None; }
            self.anchor_geometry_steps.set(self.anchor_geometry_steps.get().saturating_add(1));
            let layout = &self.anchor_physical_layout(current, &self.nodes[parent]);
            if self.anchor_transform_sources.borrow_mut().entry(container.id).or_default().insert(cursor)
                && let Some(style) = current.primary_styles() {
                self.anchor_transform_users.borrow_mut().entry(cursor).or_insert_with(|| (style.clone(), Default::default())).1.insert(container.id);
            }
            use crate::stylo_to_kurbo::{ResolvedTransform, resolve_transform_zoomed};
            let own_transform = if current.has_transform_style() {
                let style = current.primary_styles()?;
                let box_style = style.get_box();
                let reference = Node::layout_transform_reference_box(layout, box_style.transform_box);
                Some(resolve_transform_zoomed(box_style, reference, style.effective_zoom.value()))
            } else {
                None
            };
            let parent_node = &self.nodes[parent];
            let parent_perspective = parent_node.primary_styles().and_then(|style| {
                let box_style = style.get_box();
                if matches!(box_style.perspective, style::values::generics::box_::GenericPerspective::None) {
                    return None;
                }
                let reference = Node::layout_transform_reference_box(parent_node.unrounded_layout(), box_style.transform_box);
                crate::stylo_to_kurbo::resolve_perspective_matrix(box_style, reference)
            });
            let flatten = !parent_node.is_preserve_3d();
            for p in &mut pieces {
                match &own_transform {
                    Some(ResolvedTransform::Spatial(own)) => p.matrix = p.matrix.then(own),
                    Some(ResolvedTransform::Flat(Some(own))) => {
                        if cursor == id && p.matrix == Transform3D::identity() {
                            p.own_anchor_transform = Some(taffy::Point::ZERO);
                        }
                        let [a, b, c, d, e, f] = own.as_coeffs();
                        p.matrix = p.matrix.then(&Transform3D::new(a,b,0.,0.,c,d,0.,0.,0.,0.,1.,0.,e,f,0.,1.));
                    }
                    Some(ResolvedTransform::Flat(None)) => (),
                    None => {
                        if let Some(ref mut acc) = p.own_anchor_transform {
                            acc.x += layout.location.x;
                            acc.y += layout.location.y;
                        }
                    }
                }
                if cursor == id && let Some(ref mut acc) = p.own_anchor_transform {
                    acc.x += layout.location.x;
                    acc.y += layout.location.y;
                }
                p.matrix = p.matrix.then_translate(euclid::vec3(layout.location.x.into(), layout.location.y.into(), 0.));
                if let Some(ref perspective) = parent_perspective {
                    p.matrix = p.matrix.then(perspective);
                }
                if flatten {
                    p.matrix = p.matrix.then_scale(1.,1.,0.);
                }
                p.strip.x += layout.location.x;
                p.strip.y += layout.location.y;
            }
            if (parent != container.id || !current.is_out_of_flow())
                && let Some(columns) = self.nodes[parent].column_fragments()
            {
                let mut next = Vec::new();
                for p in &pieces {
                    let bottom = p.strip.y + p.extent.height;
                    let make_frag = |fragment: &super::multicol::ColumnFragment| -> Option<AnchorPiece> {
                        let start = p.strip.y.max(fragment.start);
                        let end = bottom.min(fragment.end);
                        let frag_h = (end - start).max(0.0);
                        let frag_matrix = if let Some(acc) = p.own_anchor_transform
                            && (start > p.strip.y + 0.01 || end < bottom - 0.01)
                            && let Some(style) = self.nodes[id].primary_styles()
                            && let Some(t) = crate::stylo_to_kurbo::resolve_2d_transform_for_size(style.get_box(), p.extent.width, frag_h)
                        {
                            let shift = (start - p.strip.y) as f64;
                            let moved = kurbo::Affine::translate((acc.x as f64, acc.y as f64 + shift))
                                * t
                                * kurbo::Affine::translate((0.0, -shift));
                            let [a, b, c, d, e, f] = moved.as_coeffs();
                            Transform3D::new(a, b, 0., 0., c, d, 0., 0., 0., 0., 1., 0., e, f, 0., 1.)
                        } else {
                            p.matrix
                        };
                        let rect = projected_bounds(&frag_matrix, taffy::Point { x: p.point.x, y: p.point.y + (start - p.strip.y) }, taffy::Size { width: p.extent.width, height: frag_h })?;
                        let pt = taffy::Point { x: rect.left + fragment.offset.x, y: rect.top + fragment.offset.y };
                        Some(AnchorPiece {
                            point: pt,
                            extent: taffy::Size { width: rect.right - rect.left, height: rect.bottom - rect.top },
                            strip: pt,
                            matrix: Transform3D::identity(),
                            own_anchor_transform: None,
                        })
                    };
                    let mut pushed = false;
                    for fragment in columns.hoisted_columns(p.strip.y, bottom) {
                        if let Some(piece) = make_frag(fragment) {
                            next.push(piece);
                            pushed = true;
                        }
                    }
                    if !pushed {
                        for fragment in columns.anchor_fragments(p.strip.y, bottom) {
                            if let Some(piece) = make_frag(fragment) {
                                next.push(piece);
                            }
                        }
                    }
                }
                if !next.is_empty() {
                    pieces = next;
                }
            } else if (parent != container.id || !current.is_out_of_flow())
                && let Some((columns, rtl)) = self.nodes[parent].vertical_column_fragments()
            {
                let parent_w = self.anchor_physical_size(&self.nodes[parent]).width;
                let (sign, origin) = if rtl { (-1.0f64, f64::from(parent_w)) } else { (1.0f64, 0.0f64) };
                let axes = kurbo::Affine::new([0.0, 1.0, sign, 0.0, origin, 0.0]);
                let mut next = Vec::new();
                for p in &pieces {
                    let Some(phys_rect) = projected_bounds(&p.matrix, p.point, p.extent) else { continue };
                    let logical = axes.inverse().transform_rect_bbox(kurbo::Rect::new(
                        phys_rect.left as f64,
                        phys_rect.top as f64,
                        phys_rect.right as f64,
                        phys_rect.bottom as f64,
                    ));
                    let (ly0, ly1) = (logical.y0 as f32, logical.y1 as f32);
                    for fragment in columns.hoisted_columns(ly0, ly1) {
                        let start = ly0.max(fragment.start);
                        let end = ly1.min(fragment.end);
                        let frag_logical = kurbo::Rect::new(
                            logical.x0 + fragment.offset.x as f64,
                            (start + fragment.offset.y) as f64,
                            logical.x1 + fragment.offset.x as f64,
                            (end + fragment.offset.y) as f64,
                        );
                        let r = axes.transform_rect_bbox(frag_logical);
                        let pt = taffy::Point { x: r.x0 as f32, y: r.y0 as f32 };
                        next.push(AnchorPiece {
                            point: pt,
                            extent: taffy::Size { width: (r.x1 - r.x0) as f32, height: (r.y1 - r.y0) as f32 },
                            strip: pt,
                            matrix: Transform3D::identity(),
                            own_anchor_transform: None,
                        });
                    }
                }
                if !next.is_empty() {
                    pieces = next;
                }
            }
            cursor = parent;
        }
        if cursor != container.id {
            return None;
        }
        let rect = pieces
            .into_iter()
            .filter_map(|p| projected_bounds(&p.matrix, p.point, p.extent))
            .reduce(|a, b| taffy::Rect {
                left: a.left.min(b.left),
                right: a.right.max(b.right),
                top: a.top.min(b.top),
                bottom: a.bottom.max(b.bottom),
            })?;
        self.record_cv_anchor_use(node.id, id);
        Some((id, taffy::Point { x: rect.left, y: rect.top }, taffy::Size { width: rect.right - rect.left, height: rect.bottom - rect.top }))
    }
}
