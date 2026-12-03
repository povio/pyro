use anyrender::{Filter, PaintScene};
use blitz_dom::{BaseDocument, NodeId};
use kurbo::{Affine, Shape};
use peniko::{BlendMode, Fill};
use std::{cell::Cell, collections::HashSet, sync::Arc};
use style::computed_values::mix_blend_mode::T as MixBlendMode;
use style::values::specified::box_::{DisplayInside, WillChange};

const LAYER_LIMIT: u32 = 1024;

#[derive(Default)]
pub(crate) struct LayerManager {
    layers_used: Cell<u32>,
    layer_depth: Cell<u32>,
    layers_wanted: Cell<u32>,

    #[allow(unused)] // Only used for debugging. Enabled as required.
    layer_depth_used: Cell<u32>,
}

impl LayerManager {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn maybe_with_layer<S: PaintScene, F: FnOnce(&mut S)>(
        &self,
        scene: &mut S,
        condition: bool,
        blend_mode: BlendMode,
        opacity: f32,
        transform: Affine,
        shape: &impl Shape,
        filter: Option<Arc<Filter>>,
        backdrop_filter: Option<Arc<Filter>>,
        paint_layer: F,
    ) {
        let layer_used = self.maybe_push_layer(
            scene,
            condition,
            blend_mode,
            opacity,
            transform,
            shape,
            filter,
            backdrop_filter,
        );
        paint_layer(scene);
        self.maybe_pop_layer(scene, layer_used);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn maybe_push_layer(
        &self,
        scene: &mut impl PaintScene,
        condition: bool,
        blend_mode: BlendMode,
        opacity: f32,
        transform: Affine,
        shape: &impl Shape,
        filter: Option<Arc<Filter>>,
        backdrop_filter: Option<Arc<Filter>>,
    ) -> bool {
        if !condition {
            return false;
        }
        self.layers_wanted.update(|x| x + 1);

        // Check if clips are above limit
        let layers_available = self.layers_used.get() <= LAYER_LIMIT;
        if !layers_available {
            return false;
        }

        // Actually push the layer
        if blend_mode == BlendMode::default()
            && opacity == 1.0
            && filter.is_none()
            && backdrop_filter.is_none()
        {
            scene.push_clip_layer(Fill::NonZero, transform, shape);
        } else {
            scene.push_layer(
                Fill::NonZero,
                blend_mode,
                opacity,
                transform,
                shape,
                filter,
                backdrop_filter,
            );
        };

        // Update accounting
        self.layers_used.update(|x| x + 1);
        self.layer_depth.update(|x| x + 1);
        self.layer_depth.update(|x| x.max(self.layer_depth.get()));

        true
    }

    pub(crate) fn maybe_pop_layer(&self, scene: &mut impl PaintScene, condition: bool) {
        if condition {
            scene.pop_layer();
            self.layer_depth.update(|x| x - 1);
        }
    }
}

/// pyro: what painting a document needs to know before it starts, from one pass over its nodes'
/// styles (usually nothing).
pub(crate) struct DocumentEffects {
    /// The stacking contexts that an element with a `mix-blend-mode` blends in (its nearest
    /// ancestor that is one: the root element's at the latest). Each is painted as an isolated
    /// group, as Chromium isolates a stacking context with blending descendants: the element
    /// blends with what that context painted, never with what lies under it (the canvas under the
    /// root element's). Without one, a `difference` box over its parent's box blended with the
    /// page behind too.
    pub(crate) blend_isolated: HashSet<NodeId>,
    /// The ancestors of elements with a `backdrop-filter`: only these can be a backdrop root that
    /// matters, and are marked as one ([`backdrop_root`]; the layer that marks one costs a
    /// composite, which vello_cpu's u8 math rounds).
    pub(crate) backdrop_ancestors: HashSet<NodeId>,
    /// Whether any element in the document has a `backdrop-filter`.
    pub(crate) has_backdrop_filter: bool,
}

pub(crate) fn document_effects(dom: &BaseDocument) -> DocumentEffects {
    let effect_nodes = dom.effect_nodes();
    if effect_nodes.is_empty() {
        return DocumentEffects {
            blend_isolated: HashSet::new(),
            backdrop_ancestors: HashSet::new(),
            has_backdrop_filter: false,
        };
    }
    let tree = dom.tree();
    let mut contexts = HashSet::new();
    let mut backdrop_ancestors = HashSet::new();
    let mut has_backdrop_filter = false;
    for &node_id in effect_nodes {
        let Some(node) = tree.get(node_id) else {
            continue;
        };
        let Some(style) = node.primary_styles() else {
            continue;
        };
        let effects = style.get_effects();
        if !effects.backdrop_filter.0.is_empty() {
            has_backdrop_filter = true;
            let mut ancestor = node.parent;
            while let Some(id) = ancestor
                && backdrop_ancestors.insert(id)
            {
                ancestor = tree[id].parent;
            }
        }
        if effects.mix_blend_mode == MixBlendMode::Normal {
            continue;
        }
        let mut ancestor = node.parent;
        while let Some(id) = ancestor {
            let candidate = &tree[id];
            let flex_or_grid_item = candidate
                .parent
                .and_then(|parent| tree[parent].primary_styles())
                .is_some_and(|style| {
                    matches!(
                        style.get_box().display.inside(),
                        DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes
                    )
                });
            if candidate.is_root_element() || candidate.is_stacking_context_root(flex_or_grid_item)
            {
                contexts.insert(id);
                break;
            }
            ancestor = candidate.parent;
        }
    }
    DocumentEffects { blend_isolated: contexts, backdrop_ancestors, has_backdrop_filter }
}

/// pyro: whether an element is a backdrop root (Filter Effects 2) that none of its own layers marks
/// as one for anyrender_vello_cpu's `backdrop` (its opacity, filter, blend mode and backdrop filter
/// push layers it tells apart): a `clip-path`, a mask, or `will-change` of a property that makes
/// one. Such an element is painted in a layer with an empty filter, which marks it.
pub(crate) fn backdrop_root(has_clip_path: bool, has_mask: bool, will_change: &WillChange) -> bool {
    use style::values::specified::box_::WillChangeBits;
    has_clip_path
        || has_mask
        || will_change.bits.contains(WillChangeBits::BACKDROP_ROOT)
        // stylo leaves masks out of `BACKDROP_ROOT`, and the property names are private (their
        // debug form has them).
        || (will_change.bits.contains(WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL)
            && format!("{will_change:?}").contains("mask"))
}

/// pyro: the filter that marks a backdrop root's layer ([`backdrop_root`]): it filters nothing.
pub(crate) fn backdrop_root_marker() -> Arc<Filter> {
    Arc::new(Filter::empty())
}

/// pyro: the filter that marks the layer of a flat element with a 3D transform (blitz-dom's
/// `NodeFlags::FLATTENS_3D`): an offset by negative zero, which moves nothing. anyrender_vello_cpu
/// rasterizes such a layer's content in the plane the layer's transform maps to the frame and
/// draws the result through it, as Chromium composites the element; a backend that does not know
/// the marker draws the content as it is.
pub(crate) fn local_raster_marker() -> Arc<Filter> {
    Arc::new(Filter::single(anyrender::filters::FilterEffect::Offset(kurbo::Vec2::new(-0.0, -0.0))))
}

/// pyro: how far `filter`'s output can lie from its input, in the frame's pixels under
/// `transform` (the element's): a rect around the origin, as `Filter::expansion_rect`, but the sum
/// of its primitives' reaches (a chain's offsets and blurs add up). A drop shadow's offset moves
/// content the element's box or a clip leaves out of view into view, and the other way round:
/// culling must not drop such an element or its content (WPT `drop-shadow-clipped-001`,
/// `filters-drop-shadow-003`).
pub(crate) fn filter_reach(filter: &Filter, transform: Affine) -> kurbo::Rect {
    let reach = filter.nodes().iter().fold(kurbo::Rect::ZERO, |sum, node| {
        let reach = node.effect.expansion_rect();
        kurbo::Rect::new(sum.x0 + reach.x0, sum.y0 + reach.y0, sum.x1 + reach.x1, sum.y1 + reach.y1)
    });
    let [a, b, c, d, _, _] = transform.as_coeffs();
    Affine::new([a, b, c, d, 0.0, 0.0]).transform_rect_bbox(reach)
}

/// pyro: `rect` grown by what a filter of `reach` ([`filter_reach`]) can move into it: the area
/// whose content the filter can draw inside `rect`.
pub(crate) fn filter_source_area(rect: kurbo::Rect, reach: kurbo::Rect) -> kurbo::Rect {
    kurbo::Rect::new(rect.x0 - reach.x1, rect.y0 - reach.y1, rect.x1 - reach.x0, rect.y1 - reach.y0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyrender::{Scene, recording::RenderCommand};
    use kurbo::Rect;
    use peniko::{Compose, Mix};

    #[test]
    fn blend_layers_are_not_replaced_by_clips() {
        for blend in [
            Mix::Multiply.into(),
            BlendMode::new(Mix::Normal, Compose::PlusLighter),
        ] {
            let manager = LayerManager::default();
            let mut scene = Scene::new();
            manager.maybe_with_layer(
                &mut scene,
                true,
                blend,
                1.0,
                Affine::IDENTITY,
                &Rect::ZERO,
                None,
                None,
                |_| {},
            );
            assert!(
                matches!(&scene.commands[0], RenderCommand::PushLayer(layer) if layer.blend == blend)
            );
            assert!(matches!(scene.commands[1], RenderCommand::PopLayer));
        }
    }

    #[test]
    fn normal_layers_clip_unless_isolation_is_forced() {
        for (opacity, isolated) in [(1.0, false), (1.0 - f32::EPSILON, true)] {
            let manager = LayerManager::default();
            let mut scene = Scene::new();
            manager.maybe_with_layer(
                &mut scene,
                true,
                BlendMode::default(),
                opacity,
                Affine::IDENTITY,
                &Rect::ZERO,
                None,
                None,
                |_| {},
            );
            assert_eq!(
                matches!(scene.commands[0], RenderCommand::PushLayer(_)),
                isolated
            );
            assert!(matches!(scene.commands[1], RenderCommand::PopLayer));
        }
    }

    #[test]
    fn disabled_or_exhausted_layers_do_not_pop() {
        let manager = LayerManager::default();
        let mut scene = Scene::new();
        for condition in [false, true] {
            manager.layers_used.set(LAYER_LIMIT + 1);
            manager.maybe_with_layer(
                &mut scene,
                condition,
                Mix::Multiply.into(),
                1.0,
                Affine::IDENTITY,
                &Rect::ZERO,
                None,
                None,
                |_| {},
            );
        }
        assert!(scene.commands.is_empty());
    }
}
