// Copyright 2024 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::util;
use anyrender::{Paint, PaintScene, Scene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use kurbo::{Affine, BezPath, Rect, Shape};
use peniko::{BlendMode, Blob, Color, Compose, Fill, ImageBrush, ImageData, Mix};
use usvg::{Node, Path};

/// pyro: what a render needs besides the scene.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ctx {
    /// The device-space area the output can show. Offscreen rasters (masks,
    /// pattern tiles) cover no more than it.
    pub(crate) cull: Rect,
}

/// pyro: the id of the group around the content of an SVG document blitz-dom makes for a CSS
/// box's reference to a `<mask>` or `<clipPath>` (`BaseDocument::svg_reference_document`).
pub(crate) const BOX_REFERENCE: &str = "__pyro_box_reference";

std::thread_local! {
    static TEXT_THRESHOLD: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    /// pyro: whether the render is inside a CSS box's reference content ([`BOX_REFERENCE`]),
    /// outside the offscreen rasters drawn for it ([`rasterize`]). Not a field of [`Ctx`], so
    /// that code building a `Ctx` from its `cull` alone stays as it is.
    static IN_BOX_REFERENCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// pyro: whether the direct paths of the current group use SVG 2 `vector-effect:
    /// non-scaling-stroke` (marked by a `<g id="__pyro_nss_...">` wrapper from blitz-dom `svg_css`).
    static NON_SCALING_STROKE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// pyro: optional `(host_transform, viewport_css)` decomposition of the outer SVG
    /// `global_transform` for `vector-effect: non-scaling-stroke`.
    static NSS_VIEWPORT: std::cell::Cell<Option<(Affine, Affine)>> = const { std::cell::Cell::new(None) };
}

pub fn with_text_threshold<R>(threshold: Option<u8>, draw: impl FnOnce() -> R) -> R {
    struct Restore(Option<u8>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEXT_THRESHOLD.set(self.0);
        }
    }
    let _restore = Restore(TEXT_THRESHOLD.replace(threshold));
    draw()
}

/// pyro: splits the SVG render's `global_transform` into `(host_transform, viewport_css)` for
/// `vector-effect: non-scaling-stroke`, where `viewport_css` maps `usvg::Tree` user space to
/// the `<svg>`'s CSS viewport (e.g. `viewBox` / `preserveAspectRatio`) and `host_transform` maps
/// the CSS viewport to scene device space (outer CSS transforms, `zoom`, DPR).
pub fn with_non_scaling_stroke_viewport<R>(
    host_transform: Affine,
    viewport_css: Affine,
    draw: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<(Affine, Affine)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            NSS_VIEWPORT.with(|cell| cell.set(self.0));
        }
    }
    let _restore =
        Restore(NSS_VIEWPORT.with(|cell| cell.replace(Some((host_transform, viewport_css)))));
    draw()
}

/// pyro: runs `f` with [`IN_BOX_REFERENCE`] set to `value`, restoring it after (on unwind too).
fn with_box_reference<R>(value: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_BOX_REFERENCE.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(IN_BOX_REFERENCE.with(|flag| flag.replace(value)));
    f()
}

/// pyro: runs `f` with [`NON_SCALING_STROKE`] set to `value`, restoring it after (on unwind too).
fn with_non_scaling_stroke<R>(value: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            NON_SCALING_STROKE.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(NON_SCALING_STROKE.with(|flag| flag.replace(value)));
    f()
}

/// pyro: the most device pixels an offscreen raster (a mask, a pattern tile)
/// gets; a larger one is rendered at a lower resolution and scaled up.
const MAX_RASTER_PIXELS: f64 = 4096.0 * 4096.0;

/// Renders `group`'s children. `transform` maps `group`'s user space to
/// the tree's user space, and `global_transform` that to the scene's.
pub(crate) fn render_group<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    group: &usvg::Group,
    transform: Affine,
    global_transform: Affine,
    error_handler: &mut F,
    ctx: &Ctx,
) {
    render_group_space(
        scene,
        group,
        transform,
        transform,
        false,
        global_transform,
        error_handler,
        ctx,
    );
}

fn render_group_space<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    group: &usvg::Group,
    subtree_base: Affine,
    base: Affine,
    use_abs: bool,
    global_transform: Affine,
    error_handler: &mut F,
    ctx: &Ctx,
) {
    if !pyro_raster::capture::charge(group.children().len()) { return; }
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => {
                // pyro: accumulate Group::transform() in f64 instead of reading usvg's
                // f32-concatenated abs_transform(), avoiding 1-ULP drift across `<use>`,
                // except inside flattened text subtrees where usvg writes transforms on nodes.
                let transform = if use_abs {
                    subtree_base * util::to_affine(&g.abs_transform())
                } else {
                    base * util::to_affine(&g.transform())
                };
                render_group_node(
                    scene,
                    g,
                    subtree_base,
                    transform,
                    transform,
                    use_abs,
                    global_transform,
                    error_handler,
                    ctx,
                );
            }
            usvg::Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }
                if !pyro_raster::capture::charge(path.data().len()) { return; }
                let local_path = util::to_bez_path(path);

                let local_transform = if use_abs {
                    subtree_base * util::to_affine(&path.abs_transform())
                } else {
                    base
                };
                let transform = global_transform * local_transform;
                let backdrop = backdrop_marker(path.id()).map(|(f, ea)| (std::sync::Arc::new(f), ea));
                if let Some((backdrop, elem_alpha)) = &backdrop {
                    scene.push_layer(
                        Fill::NonZero,
                        BlendMode::default(),
                        0.0,
                        transform,
                        &local_path,
                        None,
                        Some(backdrop.clone()),
                    );
                    scene.pop_layer();
                    scene.push_layer(
                        Fill::NonZero,
                        BlendMode::default(),
                        *elem_alpha,
                        transform,
                        &local_path,
                        None,
                        None,
                    );
                    scene.push_layer(
                        Fill::NonZero,
                        BlendMode::default(),
                        1.0,
                        transform,
                        &local_path,
                        None,
                        Some(backdrop.clone()),
                    );
                    scene.pop_layer();
                }
                match path.paint_order() {
                    usvg::PaintOrder::FillAndStroke => {
                        fill(
                            scene,
                            error_handler,
                            path,
                            transform,
                            &local_path,
                            node,
                            ctx,
                        );
                        stroke(
                            scene,
                            error_handler,
                            path,
                            local_transform,
                            global_transform,
                            &local_path,
                            node,
                            ctx,
                        );
                    }
                    usvg::PaintOrder::StrokeAndFill => {
                        stroke(
                            scene,
                            error_handler,
                            path,
                            local_transform,
                            global_transform,
                            &local_path,
                            node,
                            ctx,
                        );
                        fill(
                            scene,
                            error_handler,
                            path,
                            transform,
                            &local_path,
                            node,
                            ctx,
                        );
                    }
                }
                if backdrop.is_some() {
                    scene.pop_layer();
                }
            }
            usvg::Node::Image(img) => {
                let transform = subtree_base * util::to_affine(&img.abs_transform());
                // pyro: a `<foreignObject>`'s stand-in (blitz-dom `svg_css`): its painter draws
                // its content in the image's place, through the error handler. Even when the
                // `<foreignObject>` itself has `visibility: hidden`, descendants with
                // `visibility: visible` must still paint (SVG 2 / CSS Display).
                if let Some(id) = crate::foreign_object_id(img.kind()) {
                    let size = img.size();
                    crate::FOREIGN_OBJECT.with(|f| {
                        f.set(Some(crate::ForeignObject {
                            id,
                            transform: global_transform * transform,
                            size: (size.width() as f64, size.height() as f64),
                        }))
                    });
                    error_handler(scene, node);
                    crate::FOREIGN_OBJECT.with(|f| f.set(None));
                    continue;
                }
                if !img.is_visible() {
                    continue;
                }
                match img.kind() {
                    usvg::ImageKind::JPEG(_)
                    | usvg::ImageKind::PNG(_)
                    | usvg::ImageKind::GIF(_)
                    | usvg::ImageKind::WEBP(_) => {
                        #[cfg(feature = "image")]
                        {
                            let Ok(decoded_image) = util::decode_raw_raster_image(img.kind())
                            else {
                                continue;
                            };
                            let image = util::into_image(decoded_image, img.rendering_mode());
                            let image_ts = global_transform * transform;
                            scene.draw_image(image.as_ref(), image_ts);
                        }

                        #[cfg(not(feature = "image"))]
                        {
                            error_handler(scene, node);
                            continue;
                        }
                    }
                    usvg::ImageKind::SVG(svg) => {
                        fn is_single_raster_wrap(group: &usvg::Group) -> bool {
                            match group.children() {
                                [usvg::Node::Image(img)] => !matches!(img.kind(), usvg::ImageKind::SVG(_)),
                                [usvg::Node::Group(g)] => is_single_raster_wrap(g),
                                _ => false,
                            }
                        }
                        let size = svg.size();
                        let bbox = svg.root().abs_layer_bounding_box();
                        let needs_clip = !is_single_raster_wrap(svg.root())
                            && (bbox.left() < -1e-3
                                || bbox.top() < -1e-3
                                || bbox.right() > size.width() + 1e-3
                                || bbox.bottom() > size.height() + 1e-3);
                        if needs_clip {
                            let clip = Rect::new(0.0, 0.0, size.width() as f64, size.height() as f64);
                            scene.push_clip_layer(Fill::NonZero, global_transform * transform, &clip);
                        }
                        render_group_space(
                            scene,
                            svg.root(),
                            transform,
                            transform,
                            false,
                            global_transform,
                            error_handler,
                            ctx,
                        );
                        if needs_clip {
                            scene.pop_layer();
                        }
                    }
                }
            }
            usvg::Node::Text(text) => {
                scene.push_layer(Fill::NonZero, BlendMode::default(), 1.0, Affine::IDENTITY,
                    &ctx.cull, Some(anyrender_vello_cpu::TEXT_OUTLINE_GROUP.clone()), None);
                // The children of the flattened text group already carry the
                // text node's absolute transform (in this subtree's space), so
                // recurse with `use_abs = true` from `subtree_base`.
                render_group_space(
                    scene,
                    text.flattened(),
                    subtree_base,
                    subtree_base,
                    true,
                    global_transform,
                    error_handler,
                    ctx,
                );
                scene.pop_layer();
            }
        }
    }
}

/// pyro: the Porter-Duff operator a group made for a CSS mask layer (blitz-dom `svg_css`) is
/// composited with onto the layers below it, which its id names (`__pyro_compose_srcout_1`).
pub(crate) fn compose_marker(id: &str) -> Option<Compose> {
    let rest = id.strip_prefix("__pyro_compose_")?;
    let operator = rest.split('_').next()?;
    Some(match operator {
        "srcover" => Compose::SrcOver,
        "srcout" => Compose::SrcOut,
        "srcin" => Compose::SrcIn,
        "xor" => Compose::Xor,
        "pluslighter" => Compose::PlusLighter,
        _ => return None,
    })
}

/// Parses a CSS `backdrop-filter` marker (`__pyro_backdrop_<ops>_<num>`) written by `blitz-dom`.
/// Returns `(filter, element_alpha)` where `element_alpha` comes from `+ea:<alpha>` when element opacity was hoisted.
pub(crate) fn backdrop_marker(id: &str) -> Option<(anyrender::filters::Filter, f32)> {
    use anyrender::filters::color_transformation::ColorMatrix;
    use anyrender::filters::{Filter, FilterEffect};
    let rest = id.strip_prefix("__pyro_backdrop_")?;
    let (ops, _) = rest.rsplit_once('_')?;
    let mut effects = Vec::new();
    let mut elem_alpha = 1.0f32;
    for part in ops.split('+') {
        let (kind, val) = part.split_once(':')?;
        let v: f32 = val.parse().ok()?;
        if kind == "ea" {
            elem_alpha = v.clamp(0.0, 1.0);
            continue;
        }
        let cm = |m: [f32; 20]| FilterEffect::ColorMatrix(ColorMatrix(m));
        let effect = match kind {
            "b" => FilterEffect::blur(v),
            "br" => cm([v, 0.0, 0.0, 0.0, 0.0, 0.0, v, 0.0, 0.0, 0.0, 0.0, 0.0, v, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            "c" => {
                let t = -0.5 * v + 0.5;
                cm([v, 0.0, 0.0, 0.0, t, 0.0, v, 0.0, 0.0, t, 0.0, 0.0, v, 0.0, t, 0.0, 0.0, 0.0, 1.0, 0.0])
            }
            "i" => {
                let s = 1.0 - 2.0 * v;
                cm([s, 0.0, 0.0, 0.0, v, 0.0, s, 0.0, 0.0, v, 0.0, 0.0, s, 0.0, v, 0.0, 0.0, 0.0, 1.0, 0.0])
            }
            "o" => cm([1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, v, 0.0]),
            _ => return None,
        };
        effects.push(effect);
    }
    (!effects.is_empty()).then(|| (Filter::linear_list(effects.into_iter()), elem_alpha))
}

/// pyro: a group with its clip path, mask, opacity and blend mode, applied in
/// that order (as resvg does) to its rendered children: a clip path with one
/// shape is a clip layer; any other clip path and every mask is a `DestIn`
/// layer over the children in an isolated layer. A CSS mask layer's group
/// ([`compose_marker`]) is composited with its operator, over all that the
/// output shows (an operator that clears what it does not cover must cover it).
fn render_group_node<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    g: &usvg::Group,
    subtree_base: Affine,
    base: Affine,
    transform: Affine,
    use_abs: bool,
    global_transform: Affine,
    error_handler: &mut F,
    ctx: &Ctx,
) {
    if g.id() == BOX_REFERENCE && !IN_BOX_REFERENCE.with(|flag| flag.get()) {
        return with_box_reference(true, || {
            render_group_node(scene, g, subtree_base, base, transform, use_abs, global_transform, error_handler, ctx)
        });
    }
    if g.id().starts_with("__pyro_nss_") && !NON_SCALING_STROKE.with(|flag| flag.get()) {
        return with_non_scaling_stroke(true, || {
            render_group_node(scene, g, subtree_base, base, transform, use_abs, global_transform, error_handler, ctx)
        });
    }
    if let Some((backdrop, elem_alpha)) = backdrop_marker(g.id()) {
        if let Some(clip) = g.bounding_box().to_non_zero_rect().map(to_rect) {
            let ts = global_transform * transform;
            let backdrop = std::sync::Arc::new(backdrop);
            scene.push_layer(
                Fill::NonZero,
                BlendMode::default(),
                0.0,
                ts,
                &clip,
                None,
                Some(backdrop.clone()),
            );
            scene.pop_layer();
            let draw = (ts, clip, backdrop, elem_alpha);
            if let [usvg::Node::Group(inner)] = g.children() {
                let inner_transform = if use_abs {
                    subtree_base * util::to_affine(&inner.abs_transform())
                } else {
                    transform * util::to_affine(&inner.transform())
                };
                render_group_node_inner(
                    scene,
                    inner,
                    subtree_base,
                    inner_transform,
                    inner_transform,
                    use_abs,
                    global_transform,
                    error_handler,
                    ctx,
                    Some(&draw),
                );
            } else {
                scene.push_layer(
                    Fill::NonZero,
                    BlendMode::default(),
                    elem_alpha,
                    draw.0,
                    &draw.1,
                    None,
                    None,
                );
                emit_backdrop_draw(scene, &(draw.0, draw.1, draw.2));
                render_group_node_inner(scene, g, subtree_base, base, transform, use_abs, global_transform, error_handler, ctx, None);
                scene.pop_layer();
            }
        } else {
            render_group_node_inner(scene, g, subtree_base, base, transform, use_abs, global_transform, error_handler, ctx, None);
        }
        return;
    }
    match compose_marker(g.id()) {
        Some(compose) if compose != Compose::SrcOver => {
            scene.push_layer(
                Fill::NonZero,
                BlendMode::new(Mix::Normal, compose),
                1.0,
                Affine::IDENTITY,
                &ctx.cull,
                None,
                None,
            );
            render_group_node_inner(scene, g, subtree_base, base, transform, use_abs, global_transform, error_handler, ctx, None);
            scene.pop_layer();
        }
        _ => render_group_node_inner(scene, g, subtree_base, base, transform, use_abs, global_transform, error_handler, ctx, None),
    }
}

fn emit_backdrop_draw<S: PaintScene>(scene: &mut S, draw: &(Affine, Rect, std::sync::Arc<anyrender::filters::Filter>)) {
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        draw.0,
        &draw.1,
        None,
        Some(draw.2.clone()),
    );
    scene.pop_layer();
}

fn render_group_node_inner<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    g: &usvg::Group,
    subtree_base: Affine,
    base: Affine,
    transform: Affine,
    use_abs: bool,
    global_transform: Affine,
    error_handler: &mut F,
    ctx: &Ctx,
    backdrop_draw: Option<&(Affine, Rect, std::sync::Arc<anyrender::filters::Filter>, f32)>,
) {
    let alpha = g.opacity().get() * backdrop_draw.map_or(1.0, |d| d.3);
    let mix = util::to_mix(g.blend_mode());
    // The group's user space (its own `transform` included) in the scene.
    let ts = global_transform * transform;
    if !g.filters().is_empty() {
        if !pyro_raster::capture::charge(g.filters().len()) { return; }
        for filter in g.filters() {
            let bounds = ts.transform_rect_bbox(to_rect(filter.rect()));
            if !pyro_raster::capture::surface(bounds.width().ceil() as u64, bounds.height().ceil() as u64, filter.primitives().len().max(1)) { return; }
        }
    }
    let filters = filter_layers(g, ts);

    let clip_shapes = g.clip_path().and_then(|clip| clip_shapes(clip, ts));
    let mut simple_clip = clip_shapes
        .as_ref()
        .filter(|shapes| shapes.len() == 1)
        .map(|shapes| shapes[0].clone());
    let complex_clip = g.clip_path().filter(|_| simple_clip.is_none());
    let mask = g.mask();
    if filters.is_empty()
        && let Some((_, clip_ts, clip_path)) = &simple_clip
        && let Some(clip_rect) = path_rect(clip_path)
        && clip_is_redundant(g, base, global_transform, *clip_ts, clip_rect)
    {
        simple_clip = None;
    }

    #[allow(deprecated)]
    let blends = mix != Mix::Normal || alpha < 1.0 || g.isolate();
    let needs_layer = blends || complex_clip.is_some() || mask.is_some();

    // The layer's extent: the group's layer bounding box (outset by 2px on
    // each side, like resvg, so anti-aliased pixels at its edge are kept),
    // within its clip path's and mask's bounds and what the output shows.
    let mut layer_rect = Rect::ZERO;
    if needs_layer {
        let rect = layer_bounds(g).unwrap_or(Rect::ZERO);
        layer_rect = ts.transform_rect_bbox(rect).inflate(2.0, 2.0);
        if let Some(clip) = complex_clip {
            layer_rect = layer_rect.intersect(clip_bounds(clip, ts).inflate(1.0, 1.0));
        }
        if let Some(mask) = mask {
            layer_rect = layer_rect.intersect(mask_bounds(mask, ts).inflate(1.0, 1.0));
        }
        if mask.is_some() {
            // A mask is rasterized over the layer: no more than can show.
            layer_rect = layer_rect.intersect(ctx.cull.inflate(2.0, 2.0));
        }
        // Whole device pixels, so a mask raster lines up with them.
        layer_rect = Rect::new(
            layer_rect.x0.floor(),
            layer_rect.y0.floor(),
            layer_rect.x1.ceil(),
            layer_rect.y1.ceil(),
        );
        if complex_clip.is_some() || mask.is_some() {
            if !(layer_rect.width() > 0.0 && layer_rect.height() > 0.0) {
                // Clipped or masked out entirely.
                return;
            }
        }
    }

    let direct_backdrop_layer = backdrop_draw.filter(|_| !needs_layer && simple_clip.is_none() && filters.is_empty());
    if let Some(draw) = direct_backdrop_layer {
        scene.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            draw.3,
            draw.0,
            &draw.1,
            None,
            None,
        );
    }

    // One filled rectangle clipped by one shape (a reftest's usual subject, a
    // background cut to a shape): the shape is filled with the rectangle's
    // paint, so its edges are a filled shape's (a clip layer's coverage rounds a
    // level apart from a fill's), as a reference drawing the shape has them.
    if backdrop_draw.is_none() {
        if let (Some(shapes), false, None, true) = (&clip_shapes, blends, mask, filters.is_empty()) {
            if fill_clip_shapes(scene, g, base, global_transform, shapes, ctx) {
                return;
            }
        }
    }

    // One shape clipping the group (with its opacity and blend mode): one
    // layer, as upstream (a clip layer composites a level apart).
    if let (Some((rule, clip_ts, path)), None, None) = (&simple_clip, complex_clip, mask) {
        scene.push_layer(
            *rule,
            BlendMode {
                mix,
                compose: Compose::SrcOver,
            },
            alpha,
            *clip_ts,
            path,
            None,
            None,
        );
        render_filtered(scene, g, subtree_base, base, use_abs, ts, &filters, global_transform, error_handler, ctx, backdrop_draw);
        scene.pop_layer();
        return;
    }

    if let Some((rule, clip_ts, path)) = &simple_clip {
        scene.push_layer(
            *rule,
            BlendMode::new(Mix::Normal, Compose::SrcOver),
            1.0,
            *clip_ts,
            path,
            None,
            None,
        );
    }
    if needs_layer {
        scene.push_layer(
            Fill::NonZero,
            BlendMode {
                mix,
                compose: Compose::SrcOver,
            },
            alpha,
            Affine::IDENTITY,
            &layer_rect,
            None,
            None,
        );
    }

    render_filtered(scene, g, subtree_base, base, use_abs, ts, &filters, global_transform, error_handler, ctx, backdrop_draw);

    if let Some(clip) = complex_clip {
        apply_clip(scene, clip, ts, layer_rect);
    }
    if let Some(mask) = mask {
        apply_mask(scene, mask, ts, layer_rect);
    }

    if needs_layer {
        scene.pop_layer();
    }
    if simple_clip.is_some() {
        scene.pop_layer();
    }
    if direct_backdrop_layer.is_some() {
        scene.pop_layer();
    }
}

/// pyro: the group's filters as graphs, each with its layer's region ([`filter_regions`]:
/// `FilterGraph::region` and `bounded`), the first applied first (a tainted result taints the
/// source of the next); none when one has a primitive anyrender_vello_cpu does not do (the group
/// is then drawn unfiltered, as before; see `crate::filter`).
fn filter_layers(g: &usvg::Group, ts: Affine) -> Vec<crate::filter::FilterGraph> {
    // pyro: the source graphic is what the group's content draws, tainted when that is
    // (`filter::group_tainted`: a nested group's filter, an `feImage`, a mask, a pattern).
    let mut tainted = g.mask().is_some_and(|mask| crate::filter::group_tainted(mask.root()))
        || g.children().iter().any(crate::filter::node_tainted);
    g.filters()
        .iter()
        .zip(filter_regions(g, ts))
        .map(|(filter, (region, bounded))| {
            let notes = |index| crate::filter::notes(filter.id(), index);
            let mut graph = crate::filter::FilterGraph::new(filter, &notes, tainted, Some(g.bounding_box()))?;
            tainted = graph.tainted;
            graph.region = region;
            graph.bounded = bounded;
            // CSS filter functions have no filter region (`bounded == false`): expose single-primitive
            // functions as unbounded chains (`inputs.primary = None`) so `anyrender_vello_cpu` does
            // not clip their source region to the output bounds.
            if !bounded
                && let [node] = graph.filter.nodes()
                && node.inputs.primary
                    == Some(anyrender::filters::FilterInput::Source(
                        anyrender::filters::FilterSource::SourceGraphic,
                    ))
                && node.inputs.secondary.is_none()
                && matches!(node.effect, anyrender::filters::FilterEffect::DropShadow(_))
            {
                graph.filter = std::sync::Arc::new(anyrender::Filter::single(node.effect.clone()));
            }
            Some(graph)
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// pyro: where each of the group's filters draws, the first applied first: its layer's region
/// (in the group's user space), and whether that is a `<filter>`'s filter region (`true`: the
/// source graphic stops there too) rather than the reach of a CSS filter function
/// (`drop-shadow()`, `blur()`, ...: [`function_kind`]), which has no region. Its layer reaches as
/// far as its effect does on what the filters before it made, from what the children draw and
/// two device pixels around it (`ts` maps the group's user space to the scene): a layer clipped
/// at the content's edge would cut its anti-aliased pixels, and usvg's stand-in region (the
/// bounding box widened by half) cut a `drop-shadow(50px 0)` of a 50 px wide shape at 25 px.
fn filter_regions(g: &usvg::Group, ts: Affine) -> Vec<(Rect, bool)> {
    if g.filters().is_empty() {
        return Vec::new();
    }
    let scale = ts.determinant().abs().sqrt();
    let margin = if scale > 1e-6 { 2.0 / scale } else { 0.0 };
    let mut reach = children_bounds(g).map(|r| r.inflate(margin, margin));
    g.filters()
        .iter()
        .map(|filter| match function_kind(g, filter) {
            Some(kind) => {
                reach = reach.map(|r| function_reach(kind, r));
                (reach.unwrap_or(Rect::ZERO), false)
            }
            None => {
                let region = to_rect(filter.rect());
                reach = Some(region);
                (region, true)
            }
        })
        .collect()
}

fn to_rect(r: usvg::NonZeroRect) -> Rect {
    Rect::new(r.left() as f64, r.top() as f64, r.right() as f64, r.bottom() as f64)
}

/// pyro: the primitive of `filter` when usvg made it for a CSS filter function on `g`
/// (`filter="drop-shadow(...)"`, `filter: blur(...)`) rather than from a `<filter>`, as usvg
/// makes those (usvg keeps no mark of it): an id it generated (`filter1`, `filter2`, ...; a
/// `<filter>` keeps its own, unless it is read again for another bounding box), one primitive
/// whose result is named `result` (a `<filter>`'s unnamed results are `result1`, `result2`,
/// ...), over the whole filter region, which is `g`'s bounding box widened by half on each side
/// (a blur, a drop shadow) or by a tenth (the others), usvg's stand-in for the region a filter
/// function does not have. A `<filter>` with all of these (an author's `result="result"` and
/// that region) is taken for a function, which only changes where its layer ends.
fn function_kind<'a>(g: &usvg::Group, filter: &'a usvg::filter::Filter) -> Option<&'a usvg::filter::Kind> {
    use usvg::filter::Kind;
    let generated = filter
        .id()
        .strip_prefix("filter")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !generated {
        return None;
    }
    let [primitive] = filter.primitives() else {
        return None;
    };
    if primitive.result() != "result" || primitive.rect() != filter.rect() {
        return None;
    }
    let bbox = g.bounding_box();
    let (w, h) = (bbox.width() as f64, bbox.height() as f64);
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    let widen = match primitive.kind() {
        Kind::DropShadow(_) | Kind::GaussianBlur(_) => 0.5,
        Kind::ColorMatrix(_) | Kind::ComponentTransfer(_) => 0.1,
        _ => return None,
    };
    let expected = Rect::new(
        bbox.left() as f64 - w * widen,
        bbox.top() as f64 - h * widen,
        bbox.right() as f64 + w * widen,
        bbox.bottom() as f64 + h * widen,
    );
    let region = to_rect(filter.rect());
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-3 * (1.0 + a.abs().max(b.abs()));
    (near(region.x0, expected.x0)
        && near(region.y0, expected.y0)
        && near(region.x1, expected.x1)
        && near(region.y1, expected.y1))
    .then(|| primitive.kind())
}

/// pyro: where a CSS filter function draws, given where its input does: a drop shadow adds the
/// input moved by its offset, a blur spreads it by three standard deviations (and a pixel), a
/// colour function keeps it.
fn function_reach(kind: &usvg::filter::Kind, input: Rect) -> Rect {
    use usvg::filter::Kind;
    match kind {
        Kind::DropShadow(shadow) => {
            let (sx, sy) = (shadow.std_dev_x().get() as f64, shadow.std_dev_y().get() as f64);
            let shadow_rect = (input + kurbo::Vec2::new(shadow.dx() as f64, shadow.dy() as f64))
                .inflate(3.0 * sx + 1.0, 3.0 * sy + 1.0);
            input.union(shadow_rect)
        }
        Kind::GaussianBlur(blur) => input.inflate(
            3.0 * blur.std_dev_x().get() as f64 + 1.0,
            3.0 * blur.std_dev_y().get() as f64 + 1.0,
        ),
        _ => input,
    }
}

/// pyro: whether a CSS filter function filters `g` or a group in it (see [`function_kind`]).
fn has_function_filter(g: &usvg::Group) -> bool {
    g.filters().iter().any(|filter| function_kind(g, filter).is_some())
        || g.children().iter().any(|node| match node {
            Node::Group(child) => has_function_filter(child),
            _ => false,
        })
}

/// pyro: the bounds of what `g`'s children draw (their layers, as usvg's layer bounding box
/// has them), in `g`'s user space; `None` when they draw nothing.
fn children_bounds(g: &usvg::Group) -> Option<Rect> {
    let mut bounds: Option<Rect> = None;
    for node in g.children() {
        let rect = match node {
            Node::Group(child) => {
                let Some(rect) = layer_bounds(child) else {
                    continue;
                };
                util::to_affine(&child.transform()).transform_rect_bbox(rect)
            }
            node => {
                let r = node.stroke_bounding_box();
                Rect::new(r.left() as f64, r.top() as f64, r.right() as f64, r.bottom() as f64)
            }
        };
        bounds = Some(bounds.map_or(rect, |b| b.union(rect)));
    }
    bounds
}

/// pyro: `g`'s layer bounding box in its own user space: usvg's, except that a CSS filter
/// function in it reaches as far as its effect does (usvg gives it the bounding box widened by
/// half: a `drop-shadow(50px 0)` on a 50 px wide shape was cut off at 25 px).
fn layer_bounds(g: &usvg::Group) -> Option<Rect> {
    // pyro: a `<foreignObject>`'s HTML content reaches past its stand-in image when its
    // `overflow` is visible (blitz-paint cuts it at the box otherwise): a layer of the group
    // (its mask's, its clip path's) does not cut it at the image (WPT css-masking `mask-clip-6`).
    if holds_foreign_object(g) {
        return Some(Rect::new(-1e9, -1e9, 1e9, 1e9));
    }
    if !has_function_filter(g) {
        return Some(to_rect(g.layer_bounding_box()));
    }
    let mut bounds = children_bounds(g);
    for filter in g.filters() {
        bounds = match function_kind(g, filter) {
            Some(kind) => bounds.map(|r| function_reach(kind, r)),
            None => Some(to_rect(filter.rect())),
        };
    }
    bounds
}

/// pyro: whether `g` holds a `<foreignObject>`'s stand-in image (blitz-dom `svg_css`).
fn holds_foreign_object(g: &usvg::Group) -> bool {
    g.children().iter().any(|node| match node {
        usvg::Node::Image(image) => crate::foreign_object_id(image.kind()).is_some(),
        usvg::Node::Group(group) => holds_foreign_object(group),
        _ => false,
    })
}

/// pyro: `g`'s children in its filters' layers (`ts` maps the group's user space to the scene),
/// the first filter innermost, clipped to its filter region when they reach past it (SVG's
/// source graphic stops there; a CSS filter function has no region).
#[allow(clippy::too_many_arguments)]
fn render_filtered<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    g: &usvg::Group,
    subtree_base: Affine,
    base: Affine,
    use_abs: bool,
    ts: Affine,
    filters: &[crate::filter::FilterGraph],
    global_transform: Affine,
    error_handler: &mut F,
    ctx: &Ctx,
    backdrop_draw: Option<&(Affine, Rect, std::sync::Arc<anyrender::filters::Filter>, f32)>,
) {
    for graph in filters.iter().rev() {
        graph.push_layer_with(scene, ts, error_handler);
    }
    let clip = filters.first().filter(|graph| graph.bounded).map(|graph| graph.region).filter(|region| {
        let content = g.stroke_bounding_box();
        let content = Rect::new(
            content.left() as f64,
            content.top() as f64,
            content.right() as f64,
            content.bottom() as f64,
        );
        content.union(*region) != *region
    });
    if let Some(region) = clip {
        scene.push_clip_layer(Fill::NonZero, ts, &region);
    }
    if let Some(draw) = backdrop_draw {
        emit_backdrop_draw(scene, &(draw.0, draw.1, draw.2.clone()));
    }
    render_group_space(scene, g, subtree_base, base, use_abs, global_transform, error_handler, ctx);
    if clip.is_some() {
        scene.pop_layer();
    }
    for _ in filters {
        scene.pop_layer();
    }
}

/// pyro: `g`, one filled axis-aligned rectangle whose scene bounds hold those
/// of its clip path's shapes, drawn as the shapes filled with the rectangle's
/// paint, in order (several only with an opaque colour, whose overlaps then
/// look as the union's). `false` (nothing drawn) for any other group.
/// pyro: unwraps single-child plain group wrappers to find a single path (e.g. a `<marker>`'s
/// viewBox transform group inside its clip group).
fn single_clippable_path(g: &usvg::Group) -> Option<(Affine, &Path)> {
    let mut cur = g;
    let mut ts = Affine::IDENTITY;
    loop {
        match cur.children() {
            [Node::Path(path)] => return Some((ts, path)),
            [Node::Group(child)]
                if child.clip_path().is_none()
                    && child.mask().is_none()
                    && child.filters().is_empty()
                    && child.opacity().get() == 1.0
                    && child.blend_mode() == usvg::BlendMode::Normal
                    && !child.isolate() =>
            {
                ts *= util::to_affine(&child.transform());
                cur = child;
            }
            _ => return None,
        }
    }
}

/// pyro: whether every visible leaf path inside `g` has no stroke and lies completely within
/// `clip_rect` in `clip_ts` space, making the clip layer a geometric no-op (avoids double-AA).
fn clip_is_redundant(
    g: &usvg::Group,
    base: Affine,
    global_transform: Affine,
    clip_ts: Affine,
    clip_rect: Rect,
) -> bool {
    if clip_ts.determinant().abs() < 1e-12 {
        return false;
    }
    let to_clip = clip_ts.inverse() * global_transform * base;
    fn check(group: &usvg::Group, to_clip: Affine, clip_rect: Rect) -> bool {
        for node in group.children() {
            match node {
                Node::Path(path) => {
                    if !path.is_visible() {
                        continue;
                    }
                    if path.stroke().is_some() {
                        return false;
                    }
                    let bb = path.bounding_box();
                    let r = Rect::new(bb.left() as f64, bb.top() as f64, bb.right() as f64, bb.bottom() as f64);
                    let mapped = to_clip.transform_rect_bbox(r);
                    if mapped.x0 < clip_rect.x0 - 1e-4
                        || mapped.y0 < clip_rect.y0 - 1e-4
                        || mapped.x1 > clip_rect.x1 + 1e-4
                        || mapped.y1 > clip_rect.y1 + 1e-4
                    {
                        return false;
                    }
                }
                Node::Group(sub) => {
                    if !sub.filters().is_empty()
                        || sub.mask().is_some()
                        || sub.clip_path().is_some()
                        || holds_foreign_object(sub)
                        || !check(sub, to_clip * util::to_affine(&sub.transform()), clip_rect)
                    {
                        return false;
                    }
                }
                Node::Text(_) | Node::Image(_) => return false,
            }
        }
        true
    }
    check(g, to_clip, clip_rect)
}

fn fill_clip_shapes<S: PaintScene>(
    scene: &mut S,
    g: &usvg::Group,
    base: Affine,
    global_transform: Affine,
    shapes: &[(Fill, Affine, BezPath)],
    ctx: &Ctx,
) -> bool {
    let Some((sub_ts, path)) = single_clippable_path(g) else {
        return false;
    };
    let Some(fill) = path.fill() else {
        return false;
    };
    if !path.is_visible() || path.stroke().is_some() || shapes.is_empty() {
        return false;
    }
    if shapes.len() > 1 {
        let usvg::Paint::Color(_) = fill.paint() else {
            return false;
        };
        if fill.opacity().get() < 1.0 {
            return false;
        }
    }
    if shapes
        .iter()
        .any(|(_, clip_ts, _)| clip_ts.determinant().abs() < 1e-12)
    {
        return false;
    }
    let content_ts = global_transform * base * sub_ts;
    let [_, b, c, _, _, _] = content_ts.as_coeffs();
    let content = util::to_bez_path(path);
    let Some(rect) = (b == 0.0 && c == 0.0)
        .then(|| path_rect(&content))
        .flatten()
    else {
        return false;
    };
    let content_rect = content_ts.transform_rect_bbox(rect);
    // Within a hundredth of a pixel: usvg's geometry is f32.
    let holds = shapes.iter().all(|(_, clip_ts, clip_path)| {
        let bounds = clip_ts.transform_rect_bbox(clip_path.bounding_box());
        content_rect.x0 <= bounds.x0 + 0.01
            && content_rect.y0 <= bounds.y0 + 0.01
            && content_rect.x1 >= bounds.x1 - 0.01
            && content_rect.y1 >= bounds.y1 - 0.01
    });
    if !holds {
        return false;
    }
    let Some((paint, brush_ts)) =
        brush(fill.paint(), fill.opacity(), content_ts, content_rect, ctx)
    else {
        return false;
    };
    for (rule, clip_ts, clip_path) in shapes {
        // The brush, from the rectangle's space to the clip shape's.
        let shape_brush_ts = clip_ts.inverse() * content_ts * brush_ts;
        scene.fill(
            *rule,
            *clip_ts,
            paint.as_ref(),
            Some(shape_brush_ts),
            clip_path,
        );
    }
    true
}

/// pyro: whether `path` (in the space `ts` maps to the scene) is a filled axis-aligned rectangle
/// without a stroke whose scene bounds hold those of the clip shape `clip` (under `clip_ts`).
fn rect_holds(path: &Path, ts: Affine, clip_ts: Affine, clip: &BezPath) -> bool {
    if path.fill().is_none() || path.stroke().is_some() {
        return false;
    }
    let path_ts = ts * util::to_affine(&path.abs_transform());
    let [_, b, c, _, _, _] = path_ts.as_coeffs();
    let Some(rect) = (b == 0.0 && c == 0.0).then(|| path_rect(&util::to_bez_path(path))).flatten() else {
        return false;
    };
    let rect = path_ts.transform_rect_bbox(rect);
    let bounds = clip_ts.transform_rect_bbox(clip.bounding_box());
    rect.x0 <= bounds.x0 + 0.01 && rect.y0 <= bounds.y0 + 0.01 && rect.x1 >= bounds.x1 - 0.01 && rect.y1 >= bounds.y1 - 0.01
}

/// pyro: the rectangle `path` is (four axis-aligned sides, closed), if it is one.
fn path_rect(path: &BezPath) -> Option<Rect> {
    use kurbo::PathEl;
    let mut points = Vec::with_capacity(5);
    let mut closed = false;
    for el in path.elements() {
        match el {
            PathEl::MoveTo(p) if points.is_empty() => points.push(*p),
            PathEl::LineTo(p) if !closed => points.push(*p),
            PathEl::ClosePath if !closed => closed = true,
            // A move after the close (`to_bez_path` writes one), nothing drawn.
            PathEl::MoveTo(_) if closed => {}
            _ => return None,
        }
    }
    if points.len() == 5 && points[4] == points[0] {
        points.pop();
    }
    if !closed || points.len() != 4 {
        return None;
    }
    for i in 0..4 {
        let (p, q) = (points[i], points[(i + 1) % 4]);
        if p.x != q.x && p.y != q.y {
            return None;
        }
    }
    let rect = Rect::from_points(points[0], points[2]);
    (rect.width() > 0.0 && rect.height() > 0.0).then_some(rect)
}

/// pyro: the shapes of a clip path that has no clip path of its own and whose
/// shapes have none either (groups and text hold paths), each with its clip
/// rule and its transform to the scene; `ts` is the referencing element's user
/// space in the scene. One shape clips with a clip layer.
fn clip_shapes(clip: &usvg::ClipPath, ts: Affine) -> Option<Vec<(Fill, Affine, BezPath)>> {
    fn collect(
        group: &usvg::Group,
        clip_ts: Affine,
        out: &mut Vec<(Fill, Affine, BezPath)>,
    ) -> Option<()> {
        for node in group.children() {
            match node {
                Node::Path(path) => {
                    if !path.is_visible() {
                        continue;
                    }
                    let rule = match path.fill().map(|fill| fill.rule()) {
                        Some(usvg::FillRule::EvenOdd) => Fill::EvenOdd,
                        _ => Fill::NonZero,
                    };
                    out.push((
                        rule,
                        clip_ts * util::to_affine(&path.abs_transform()),
                        util::to_bez_path(path),
                    ));
                }
                Node::Group(g) if g.clip_path().is_none() => collect(g, clip_ts, out)?,
                Node::Text(text) => collect(text.flattened(), clip_ts, out)?,
                Node::Group(_) => return None,
                Node::Image(_) => {}
            }
        }
        Some(())
    }
    if clip.clip_path().is_some() {
        return None;
    }
    let mut out = Vec::new();
    collect(
        clip.root(),
        ts * util::to_affine(&clip.transform()),
        &mut out,
    )?;
    (!out.is_empty()).then_some(out)
}

/// pyro: the scene-space bounds of what a clip path lets through.
fn clip_bounds(clip: &usvg::ClipPath, ts: Affine) -> Rect {
    let clip_ts = ts * util::to_affine(&clip.transform());
    let bbox = clip.root().bounding_box();
    let rect = Rect::new(
        bbox.left() as f64,
        bbox.top() as f64,
        bbox.right() as f64,
        bbox.bottom() as f64,
    );
    let mut bounds = clip_ts.transform_rect_bbox(rect);
    if let Some(nested) = clip.clip_path() {
        bounds = bounds.intersect(clip_bounds(nested, ts));
    }
    bounds
}

/// pyro: the scene-space bounds of what a mask lets through.
fn mask_bounds(mask: &usvg::Mask, ts: Affine) -> Rect {
    let rect = mask.rect();
    let rect = Rect::new(
        rect.left() as f64,
        rect.top() as f64,
        rect.right() as f64,
        rect.bottom() as f64,
    );
    let mut bounds = ts.transform_rect_bbox(rect);
    if let Some(nested) = mask.mask() {
        bounds = bounds.intersect(mask_bounds(nested, ts));
    }
    bounds
}

/// pyro: multiplies what was drawn in the current (isolated) layer by the
/// coverage of `clip`: the union of its shapes (each with its clip rule and
/// clipped by its own clip path), within its own clip path. `rect` is the
/// isolated layer's extent; the `DestIn` layer must cover all of it, since
/// what it leaves out is not cleared.
fn apply_clip<S: PaintScene>(scene: &mut S, clip: &usvg::ClipPath, ts: Affine, rect: Rect) {
    scene.push_layer(
        Fill::NonZero,
        BlendMode::new(Mix::Normal, Compose::DestIn),
        1.0,
        Affine::IDENTITY,
        &rect,
        None,
        None,
    );
    draw_clip_shapes(
        scene,
        clip.root(),
        ts * util::to_affine(&clip.transform()),
        rect,
    );
    scene.pop_layer();
    if let Some(nested) = clip.clip_path() {
        apply_clip(scene, nested, ts, rect);
    }
}

/// pyro: fills each shape in a clip path's `group` opaque. `clip_ts` maps the
/// clip path's root space to the scene.
fn draw_clip_shapes<S: PaintScene>(
    scene: &mut S,
    group: &usvg::Group,
    clip_ts: Affine,
    rect: Rect,
) {
    for node in group.children() {
        match node {
            Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }
                let rule = match path.fill().map(|fill| fill.rule()) {
                    Some(usvg::FillRule::EvenOdd) => Fill::EvenOdd,
                    _ => Fill::NonZero,
                };
                scene.fill(
                    rule,
                    clip_ts * util::to_affine(&path.abs_transform()),
                    Color::BLACK,
                    None,
                    &util::to_bez_path(path),
                );
            }
            Node::Text(text) => draw_clip_shapes(scene, text.flattened(), clip_ts, rect),
            Node::Group(g) => match g.clip_path() {
                // A shape clipped by its own clip path is drawn in a layer of
                // its own and clipped there.
                Some(own_clip) => {
                    scene.push_layer(
                        Fill::NonZero,
                        Mix::Normal,
                        1.0,
                        Affine::IDENTITY,
                        &rect,
                        None,
                        None,
                    );
                    draw_clip_shapes(scene, g, clip_ts, rect);
                    let g_ts = clip_ts * util::to_affine(&g.abs_transform());
                    apply_clip(scene, own_clip, g_ts, rect);
                    scene.pop_layer();
                }
                None => draw_clip_shapes(scene, g, clip_ts, rect),
            },
            Node::Image(_) => {}
        }
    }
}

/// pyro: multiplies what was drawn in the current (isolated) layer by `mask`:
/// its content (within its rectangle) is rendered offscreen at the scene's
/// resolution over `rect`, turned into coverage by luminance or alpha, and
/// drawn into a `DestIn` layer covering `rect`. A mask on the mask element
/// multiplies the content too (as in resvg). A CSS box's mask ([`IN_BOX_REFERENCE`])
/// of opaque shapes is drawn as the shapes instead ([`fill_mask_shapes`]): a box's
/// reference is compared with the shapes a page draws (WPT `mask-image-3a`), where
/// SVG content's masks are compared with masks of other descriptions of a shape,
/// whose edges the raster's supersampling brings within their tolerance (WPT
/// `mask-*-content-clip-transform`: a circle as `r="25"` scaled by 2 and as
/// `r="5000"` by 0.01 are up to 39 levels apart drawn directly).
fn apply_mask<S: PaintScene>(scene: &mut S, mask: &usvg::Mask, ts: Affine, rect: Rect) {
    if let Some(nested) = mask.mask() {
        apply_mask(scene, nested, ts, rect);
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::new(Mix::Normal, Compose::DestIn),
        1.0,
        Affine::IDENTITY,
        &rect,
        None,
        None,
    );
    let box_reference = IN_BOX_REFERENCE.with(|flag| flag.get());
    if !(box_reference && fill_mask_shapes(scene, mask, ts, rect)) {
        if let Some((image, image_ts)) = mask_image(mask, ts, rect) {
            scene.draw_image(image.as_ref(), image_ts);
        }
    }
    scene.pop_layer();
}

/// pyro: what a mask of opaque shapes draws (see [`fill_mask_shapes`]): a shape, or shapes in a
/// group clipped by a clip path of one shape (its rule, its transform to the scene, its path).
enum MaskItem<'a> {
    Path(&'a Path),
    Clipped((Fill, Affine, BezPath), Vec<MaskItem<'a>>),
}

/// pyro: a mask whose content is shapes in one opaque colour, all inside the mask's rectangle (in
/// groups without effects, or clipped by a clip path of one shape), drawn into the current
/// (`DestIn`) layer as those shapes filled and stroked opaque, in a layer of the colour's mask
/// value (its luminance, or 1 for `mask-type: alpha`), and so with the coverage the same shapes
/// have when a page draws them (a reference's `<circle>` for a masked box): a raster of the mask
/// flattens curves at its own resolution, up to 52 levels apart at a circle's edge. `false`
/// (nothing drawn) for any other mask. `ts` maps the mask's user space to the scene.
fn fill_mask_shapes<S: PaintScene>(
    scene: &mut S,
    mask: &usvg::Mask,
    ts: Affine,
    rect: Rect,
) -> bool {
    fn collect<'a>(
        group: &'a usvg::Group,
        ts: Affine,
        out: &mut Vec<MaskItem<'a>>,
        paths: &mut Vec<&'a Path>,
    ) -> bool {
        for node in group.children() {
            match node {
                Node::Path(path) => {
                    if path.is_visible() && (path.fill().is_some() || path.stroke().is_some()) {
                        out.push(MaskItem::Path(path));
                        paths.push(path);
                    }
                }
                Node::Group(g) => {
                    #[allow(deprecated)]
                    let plain = g.opacity().get() == 1.0
                        && g.mask().is_none()
                        && g.filters().is_empty()
                        && g.blend_mode() == usvg::BlendMode::Normal
                        && !g.isolate()
                        && compose_marker(g.id()).is_none()
                        && backdrop_marker(g.id()).is_none();
                    if !plain {
                        return false;
                    }
                    match g.clip_path() {
                        None => {
                            if !collect(g, ts, out, paths) {
                                return false;
                            }
                        }
                        Some(clip) => {
                            let g_ts = ts * util::to_affine(&g.abs_transform());
                            let Some(mut shapes) = clip_shapes(clip, g_ts).filter(|s| s.len() == 1)
                            else {
                                return false;
                            };
                            let mut inner = Vec::new();
                            if !collect(g, ts, &mut inner, paths) {
                                return false;
                            }
                            out.push(MaskItem::Clipped(shapes.remove(0), inner));
                        }
                    }
                }
                Node::Text(text) => {
                    if !collect(text.flattened(), ts, out, paths) {
                        return false;
                    }
                }
                Node::Image(_) => return false,
            }
        }
        true
    }
    // Fills are given in scene coordinates: the rasterizer flattens a path in its own
    // coordinates, so one shape described at two scales (`r="25"` scaled by 2, `r="5000"` by
    // 0.01) came out up to 39 levels apart at its edge (WPT `mask-*-content-clip-transform`).
    fn draw<S: PaintScene>(scene: &mut S, items: &[MaskItem<'_>], ts: Affine) {
        for item in items {
            match item {
                MaskItem::Path(path) => {
                    let path_ts = ts * util::to_affine(&path.abs_transform());
                    let shape = util::to_bez_path(path);
                    if let Some(fill) = path.fill() {
                        let rule = match fill.rule() {
                            usvg::FillRule::NonZero => Fill::NonZero,
                            usvg::FillRule::EvenOdd => Fill::EvenOdd,
                        };
                        scene.fill(rule, Affine::IDENTITY, Color::BLACK, None, &(path_ts * shape.clone()));
                    }
                    if let Some(stroke) = path.stroke() {
                        scene.stroke(&util::to_stroke(stroke), path_ts, Color::BLACK, None, &shape);
                    }
                }
                MaskItem::Clipped((rule, clip_ts, clip), inner) => {
                    // A filled rectangle holding the clip shape: the shape filled (a fill's edge,
                    // as a reference drawing the shape has it; a clip layer's is its own).
                    if let [MaskItem::Path(path)] = &inner[..] {
                        if rect_holds(path, ts, *clip_ts, clip) {
                            scene.fill(*rule, Affine::IDENTITY, Color::BLACK, None, &(*clip_ts * clip.clone()));
                            continue;
                        }
                    }
                    let clip = *clip_ts * clip.clone();
                    scene.push_layer(*rule, BlendMode::default(), 1.0, Affine::IDENTITY, &clip, None, None);
                    draw(scene, inner, ts);
                    scene.pop_layer();
                }
            }
        }
    }
    let mut items = Vec::new();
    let mut paths = Vec::new();
    if !collect(mask.root(), ts, &mut items, &mut paths) || paths.is_empty() {
        return false;
    }
    // One opaque colour for every fill and stroke.
    let mut color = None;
    for path in &paths {
        let paints = [
            path.fill().map(|f| (f.paint(), f.opacity())),
            path.stroke().map(|s| (s.paint(), s.opacity())),
        ];
        for (paint, opacity) in paints.into_iter().flatten() {
            let usvg::Paint::Color(c) = paint else {
                return false;
            };
            if opacity.get() < 1.0 || color.is_some_and(|known| known != *c) {
                return false;
            }
            color = Some(*c);
        }
    }
    let Some(color) = color else {
        return false;
    };
    // Inside the mask's rectangle, which would clip them.
    let mask_rect = to_rect(mask.rect());
    let inside = paths.iter().all(|path| {
        let b = path.abs_stroke_bounding_box();
        b.left() as f64 >= mask_rect.x0 - 1e-3
            && b.top() as f64 >= mask_rect.y0 - 1e-3
            && b.right() as f64 <= mask_rect.x1 + 1e-3
            && b.bottom() as f64 <= mask_rect.y1 + 1e-3
    });
    if !inside {
        return false;
    }
    // The raster's mask value of the colour (see `mask_image`).
    let value = if mask.kind() == usvg::MaskType::Luminance {
        (2125 * color.red as u32 + 7154 * color.green as u32 + 721 * color.blue as u32 + 5000) / 10000
    } else {
        255
    };
    if value == 0 {
        return true;
    }
    if value < 255 {
        scene.push_layer(
            Fill::NonZero,
            Mix::Normal,
            value as f32 / 255.0,
            Affine::IDENTITY,
            &rect,
            None,
            None,
        );
    }
    draw(scene, &items, ts);
    if value < 255 {
        scene.pop_layer();
    }
    true
}

/// pyro: `mask` rendered over the whole-pixel scene rectangle `rect`, as a
/// premultiplied image whose alpha is the mask's coverage, and the transform
/// that draws it there. `None` when the mask lets nothing through.
fn mask_image(mask: &usvg::Mask, ts: Affine, rect: Rect) -> Option<(ImageBrush, Affine)> {
    if !mask.root().has_children() {
        return None;
    }
    let (width, height, scale) = raster_size(rect.width(), rect.height())?;
    // A mask of up to a megapixel is rendered at twice that and averaged down:
    // vello flattens curves to a quarter pixel, which an image of the mask keeps
    // (two descriptions of one circle came out up to 39 levels apart at its edge).
    // pyro: at the scene's resolution: with curves flattened finely (anyrender_vello_cpu
    // `device_path`) a mask's shapes cover each pixel as the same shapes drawn directly do (WPT
    // css-masking `mask-image-3i`: a circle in a mask against a `<circle>`, 52 levels apart
    // averaged at twice the resolution).
    let ss: u32 = 1;
    // Scene space to the raster's pixels.
    let to_raster = Affine::scale(scale * ss as f64) * Affine::translate((-rect.x0, -rect.y0));
    let mask_rect = mask.rect();
    let mask_rect = Rect::new(
        mask_rect.left() as f64,
        mask_rect.top() as f64,
        mask_rect.right() as f64,
        mask_rect.bottom() as f64,
    );
    let (rw, rh) = (width * ss, height * ss);
    if !pyro_raster::capture::surface(rw.into(), rh.into(), 3) { return None; }
    let raster_ctx = Ctx {
        cull: Rect::new(0.0, 0.0, rw as f64, rh as f64),
    };
    let pixels = rasterize(rw, rh, TEXT_THRESHOLD.get(), |painter| {
        painter.push_clip_layer(Fill::NonZero, to_raster * ts, &mask_rect);
        let mut no_errors: fn(&mut Scene, &Node) = |_, _| {};
        render_group(
            painter,
            mask.root(),
            Affine::IDENTITY,
            to_raster * ts,
            &mut no_errors,
            &raster_ctx,
        );
        painter.pop_layer();
    });
    let luminance = mask.kind() == usvg::MaskType::Luminance;
    // Premultiplied, so luminance already carries the alpha.
    let coverage = |px: &[u8]| -> u32 {
        if luminance {
            (2125 * px[0] as u32 + 7154 * px[1] as u32 + 721 * px[2] as u32 + 5000) / 10000
        } else {
            px[3] as u32
        }
    };
    let mut out = vec![0u8; width as usize * height as usize * 4];
    let n = ss * ss;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let mut sum = 0;
            for dy in 0..ss as usize {
                let row = (y * ss as usize + dy) * rw as usize;
                for dx in 0..ss as usize {
                    let i = (row + x * ss as usize + dx) * 4;
                    sum += coverage(&pixels[i..i + 4]).min(255);
                }
            }
            out[(y * width as usize + x) * 4 + 3] = ((sum + n / 2) / n) as u8;
        }
    }
    let image = premultiplied_image(out, width, height);
    Some((
        image,
        Affine::translate((rect.x0, rect.y0)) * Affine::scale(1.0 / scale),
    ))
}

/// pyro: the pixel size of an offscreen raster of a `width` x `height` scene
/// area, and the scale from scene to raster pixels (below 1 for an area of
/// more than `MAX_RASTER_PIXELS`).
fn raster_size(width: f64, height: f64) -> Option<(u32, u32, f64)> {
    if !(width >= 1.0 && height >= 1.0) || !width.is_finite() || !height.is_finite() {
        return None;
    }
    let scale = (MAX_RASTER_PIXELS / (width * height)).sqrt().min(1.0);
    let w = (width * scale).ceil().clamp(1.0, 16384.0) as u32;
    let h = (height * scale).ceil().clamp(1.0, 16384.0) as u32;
    Some((w, h, scale))
}

/// pyro: renders `draw` offscreen into a `width` x `height` premultiplied
/// RGBA8 raster, with the same rasterizer as the page. The commands are
/// recorded and replayed (`append_scene`), as the page's are: the replay is
/// what applies filter layers.
fn rasterize(width: u32, height: u32, text_threshold: Option<u8>, draw: impl FnOnce(&mut Scene)) -> Vec<u8> {
    use anyrender::ImageRenderer;
    let mut scene = Scene::new();
    // pyro: an offscreen raster is drawn as SVG content draws it, in a box's reference too.
    with_box_reference(false, || draw(&mut scene));
    let mut renderer = VelloCpuImageRenderer::with_threads(width, height, 0);
    renderer.set_text_aliasing_threshold(text_threshold);
    let mut pixels = Vec::new();
    renderer.render_to_vec(|painter| painter.append_scene(scene, Affine::IDENTITY), &mut pixels);
    pixels
}

fn premultiplied_image(pixels: Vec<u8>, width: u32, height: u32) -> ImageBrush {
    ImageBrush::new(ImageData {
        data: Blob::new(std::sync::Arc::new(pixels)),
        format: peniko::ImageFormat::Rgba8,
        alpha_type: peniko::ImageAlphaType::AlphaPremultiplied,
        width,
        height,
    })
}

/// pyro: a pattern as a brush: its tile rendered offscreen at the scene's
/// resolution, repeated. `ts` maps the painted path's user space to the scene;
/// the returned transform maps the tile's pixels to that user space.
fn pattern_brush(
    pattern: &usvg::Pattern,
    opacity: usvg::Opacity,
    ts: Affine,
    bounds: Rect,
    ctx: &Ctx,
) -> Option<(ImageBrush, Affine)> {
    let rect = pattern.rect();
    let pattern_ts = util::to_affine(&pattern.transform());
    let [a, b, c, d, _, _] = (ts * pattern_ts).as_coeffs();
    let (sx, sy) = (a.hypot(b), c.hypot(d));
    let (tile_w, tile_h) = (rect.width() as f64, rect.height() as f64);
    if !(sx > 0.0 && sy > 0.0 && sx.is_finite() && sy.is_finite()) {
        return None;
    }
    // An empty shape needs no tile.
    if !(bounds.width() > 0.0 && bounds.height() > 0.0) {
        return None;
    }
    let _ = ctx;
    let (width, height, _) = raster_size(
        (tile_w * sx).round().max(1.0),
        (tile_h * sy).round().max(1.0),
    )?;
    // The tile's content space to its pixels: whole pixels across the tile.
    let content_ts = Affine::scale_non_uniform(width as f64 / tile_w, height as f64 / tile_h);
    if !pyro_raster::capture::surface(width.into(), height.into(), 2) { return None; }
    let raster_ctx = Ctx {
        cull: Rect::new(0.0, 0.0, width as f64, height as f64),
    };
    // pyro: usvg's `push_pattern_transform` wraps `pattern.root()` in an anonymous group
    // for `patternContentUnits="objectBoundingBox"` / `viewBox` without updating descendants'
    // `abs_transform` (usvg TODO in paint_server.rs). Unwrap those wrapper groups and fold
    // their transforms into `content_ts`.
    let mut pattern_group = pattern.root();
    let mut extra_ts = Affine::IDENTITY;
    while pattern_group.children().len() == 1 {
        if let usvg::Node::Group(g) = &pattern_group.children()[0]
            && g.id().is_empty()
            && g.opacity().get() == 1.0
            && g.blend_mode() == usvg::BlendMode::Normal
            && !g.isolate()
            && g.clip_path().is_none()
            && g.mask().is_none()
            && g.filters().is_empty()
            && !g.transform().is_identity()
            && g.children().iter().all(|c| {
                c.abs_transform() == usvg::Transform::identity()
                    || matches!(c, usvg::Node::Group(cg) if cg.abs_transform() == cg.transform())
            })
        {
            extra_ts *= util::to_affine(&g.transform());
            pattern_group = g;
            continue;
        }
        break;
    }
    let mut pixels = rasterize(width, height, TEXT_THRESHOLD.get(), |painter| {
        let mut no_errors: fn(&mut Scene, &Node) = |_, _| {};
        render_group(
            painter,
            pattern_group,
            Affine::IDENTITY,
            content_ts * extra_ts,
            &mut no_errors,
            &raster_ctx,
        );
    });
    let alpha = opacity.get();
    if alpha < 1.0 {
        for c in &mut pixels {
            *c = ((*c as f32) * alpha).round().clamp(0.0, 255.0) as u8;
        }
    }
    let brush_ts = pattern_ts
        * Affine::translate((rect.x() as f64, rect.y() as f64))
        * Affine::scale_non_uniform(tile_w / width as f64, tile_h / height as f64);
    let [ta, tb, tc, td, te, tf] = (ts * brush_ts).as_coeffs();
    let pixel_aligned = (ta - 1.0).abs() < 1e-4
        && tb.abs() < 1e-4
        && tc.abs() < 1e-4
        && (td - 1.0).abs() < 1e-4
        && (te - te.round()).abs() < 1e-4
        && (tf - tf.round()).abs() < 1e-4;
    let quality = if pixel_aligned {
        peniko::ImageQuality::Low
    } else {
        peniko::ImageQuality::Medium
    };
    let image = premultiplied_image(pixels, width, height)
        .with_extend(peniko::Extend::Repeat)
        .with_quality(quality);
    Some((image, brush_ts))
}

/// The brush of a fill or stroke paint, with its transform; patterns are
/// rendered here (pyro), other paints in `util::to_brush`.
fn brush(
    paint: &usvg::Paint,
    opacity: usvg::Opacity,
    transform: Affine,
    bounds: Rect,
    ctx: &Ctx,
) -> Option<(Paint, Affine)> {
    match paint {
        usvg::Paint::Pattern(pattern) => pattern_brush(pattern, opacity, transform, bounds, ctx)
            .map(|(image, ts)| (Paint::Image(image), ts)),
        paint => util::to_brush(paint, opacity),
    }
}

fn fill<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    error_handler: &mut F,
    path: &Path,
    transform: Affine,
    local_path: &BezPath,
    node: &Node,
    ctx: &Ctx,
) {
    if let Some(fill) = &path.fill() {
        let bounds = transform.transform_rect_bbox(local_path.bounding_box());
        if let Some((paint, brush_transform)) =
            brush(fill.paint(), fill.opacity(), transform, bounds, ctx)
        {
            scene.fill(
                match fill.rule() {
                    usvg::FillRule::NonZero => Fill::NonZero,
                    usvg::FillRule::EvenOdd => Fill::EvenOdd,
                },
                transform,
                paint.as_ref(),
                Some(brush_transform),
                local_path,
            );
        } else if !matches!(fill.paint(), usvg::Paint::Pattern(_)) {
            error_handler(scene, node);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    error_handler: &mut F,
    path: &Path,
    local_transform: Affine,
    global_transform: Affine,
    local_path: &BezPath,
    node: &Node,
    ctx: &Ctx,
) {
    if let Some(stroke) = &path.stroke() {
        let nss = NON_SCALING_STROKE.with(|flag| flag.get());
        let transform = global_transform * local_transform;
        let width = stroke.width().get() as f64;
        let bounds = if nss {
            global_transform.transform_rect_bbox(
                local_transform.transform_rect_bbox(local_path.bounding_box()).inflate(width, width),
            )
        } else {
            transform.transform_rect_bbox(local_path.bounding_box().inflate(width, width))
        };
        if let Some((paint, brush_transform)) =
            brush(stroke.paint(), stroke.opacity(), transform, bounds, ctx)
        {
            let conv_stroke = util::to_stroke(stroke);
            if nss {
                // pyro: SVG 2 `vector-effect: non-scaling-stroke` computes the
                // stroke outline in the `<svg>`'s CSS viewport coordinate system
                // (after `viewport_css * local_transform`, before outer CSS
                // transforms / `zoom` / DPR in `host_transform`).
                let (stroke_transform, path_to_viewport) = match NSS_VIEWPORT.with(|cell| cell.get())
                {
                    Some((host, _)) if host.determinant().abs() > 1e-12 => {
                        (host, host.inverse() * global_transform * local_transform)
                    }
                    _ => (global_transform, local_transform),
                };
                let mut viewport_path = local_path.clone();
                viewport_path.apply_affine(path_to_viewport);
                scene.stroke(
                    &conv_stroke,
                    stroke_transform,
                    paint.as_ref(),
                    Some(path_to_viewport * brush_transform),
                    &viewport_path,
                );
            } else {
                scene.stroke(
                    &conv_stroke,
                    transform,
                    paint.as_ref(),
                    Some(brush_transform),
                    local_path,
                );
            }
        } else if !matches!(stroke.paint(), usvg::Paint::Pattern(_)) {
            error_handler(scene, node);
        }
    }
}
