//! CSS Layout API (`display: layout(<ident>)`) support in Blitz.

use std::cell::RefCell;

use style::properties::PropertyId;
use style::properties_and_values::value::ComputedValueComponent as C;
use style::values::resolved::{Context, ToResolvedValue};
use style_traits::ToCss;
use taffy::prelude::*;
use taffy::{
    AvailableSpace, Baselines, CoreStyle as _, MaybeMath as _, MaybeResolve as _, Point, RequestedAxis,
    ResolveOrZero as _, RunMode,
};

use crate::node::Node;
use crate::{BaseDocument, NodeId};

use super::{dom_node_id, resolve_calc_value, taffy_node_id, LayoutPassState};

#[derive(Clone, Debug)]
pub enum CustomLayoutPropValue {
    Standard(String),
    Custom(String),
    Registered(Vec<(String, String)>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CustomLayoutConstraintsInput {
    pub available_inline_size: Option<f32>,
    pub available_block_size: Option<f32>,
    pub fixed_inline_size: Option<f32>,
    pub fixed_block_size: Option<f32>,
    pub percentage_inline_size: Option<f32>,
    pub percentage_block_size: Option<f32>,
    pub data_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CustomLayoutEdges {
    pub inline_start: f32,
    pub inline_end: f32,
    pub block_start: f32,
    pub block_end: f32,
}

#[derive(Clone, Debug)]
pub struct CustomLayoutNodeInfo {
    pub edges: CustomLayoutEdges,
    pub constraints: CustomLayoutConstraintsInput,
    pub properties: Vec<(String, CustomLayoutPropValue)>,
}

#[derive(Clone, Debug)]
pub struct CustomLayoutChildInfo {
    pub properties: Vec<(String, CustomLayoutPropValue)>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CustomChildFragmentResult {
    pub inline_size: f32,
    pub block_size: f32,
    pub baseline: Option<f32>,
    pub data_id: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct CustomChildFragmentPlacement {
    pub child_index: usize,
    pub inline_offset: f32,
    pub block_offset: f32,
    pub constraints: CustomLayoutConstraintsInput,
}

#[derive(Clone, Debug, Default)]
pub struct CustomLayoutOutput {
    pub auto_block_size: Option<f32>,
    pub baseline: Option<f32>,
    pub data_id: Option<u64>,
    pub child_fragments: Vec<CustomChildFragmentPlacement>,
}

#[derive(Clone, Debug, Default)]
pub struct CustomLayoutSnapshot {
    pub registered: bool,
    pub intrinsic_sizes: Option<(f32, f32)>,
    pub layout_output: Option<CustomLayoutOutput>,
}

pub trait CustomLayoutHost {
    fn is_registered(&self, name: &str) -> bool;
    fn input_properties(&self, name: &str) -> Vec<String>;
    fn child_input_properties(&self, name: &str) -> Vec<String>;
    fn layout_options(&self, name: &str) -> (bool, bool);
    fn run_intrinsic_sizes(
        &self,
        name: &str,
        container: &CustomLayoutNodeInfo,
        children: &[CustomLayoutChildInfo],
        compute_child_intrinsic: &mut dyn FnMut(usize) -> (f32, f32),
    ) -> Option<(f32, f32)>;
    fn run_layout(
        &self,
        name: &str,
        container: &CustomLayoutNodeInfo,
        children: &[CustomLayoutChildInfo],
        layout_child: &mut dyn FnMut(usize, CustomLayoutConstraintsInput) -> CustomChildFragmentResult,
    ) -> Option<CustomLayoutOutput>;
}

thread_local! {
    static ACTIVE_HOST: RefCell<Option<std::rc::Rc<dyn CustomLayoutHost>>> = const { RefCell::new(None) };
}

pub fn set_custom_layout_host(host: Option<std::rc::Rc<dyn CustomLayoutHost>>) -> Option<std::rc::Rc<dyn CustomLayoutHost>> {
    ACTIVE_HOST.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), host))
}

fn with_host<R>(f: impl FnOnce(&dyn CustomLayoutHost) -> R) -> Option<R> {
    let host = ACTIVE_HOST.with(|cell| cell.borrow().clone())?;
    Some(f(&*host))
}

pub fn collect_node_properties(
    doc: &BaseDocument,
    node_id: NodeId,
    prop_names: &[String],
) -> Vec<(String, CustomLayoutPropValue)> {
    let mut properties = Vec::with_capacity(prop_names.len());
    let Some(style) = doc.get_node(node_id).and_then(|n| n.primary_styles()) else {
        return properties;
    };
    let custom = style.custom_properties();
    for prop_name in prop_names {
        if prop_name.starts_with("--") {
            if let Ok(parsed) = style::custom_properties::parse_name(prop_name) {
                let atom = style::Atom::from(parsed);
                let val = custom.inherited.get(&atom).or_else(|| custom.non_inherited.get(&atom));
                if let Some(v) = val {
                    if let Some(parts) = v.components() {
                        let context = Context {
                            style: &style,
                            for_property: PropertyId::Custom(atom.clone()),
                            current_longhand: None,
                        };
                        let comps = parts
                            .iter()
                            .map(|component| {
                                let kind = match component {
                                    C::CustomIdent(_) => "keyword",
                                    C::Image(_) => "image",
                                    C::TransformFunction(_) => "transform-function",
                                    C::TransformList(_) => "transform",
                                    C::Url(_) | C::Color(_) | C::String(_) => "plain",
                                    C::Length(_)
                                    | C::LengthPercentage(_)
                                    | C::Number(_)
                                    | C::Integer(_)
                                    | C::Percentage(_)
                                    | C::Angle(_)
                                    | C::Time(_)
                                    | C::Resolution(_) => "numeric",
                                };
                                let serialized = component.clone().to_resolved_value(&context).to_css_string();
                                (kind.to_owned(), serialized)
                            })
                            .collect();
                        properties.push((prop_name.clone(), CustomLayoutPropValue::Registered(comps)));
                    } else {
                        let text = v.to_css_string();
                        properties.push((prop_name.clone(), CustomLayoutPropValue::Custom(text)));
                    }
                } else {
                    properties.push((prop_name.clone(), CustomLayoutPropValue::Custom(String::new())));
                }
            }
        } else if let Ok(prop_id) = PropertyId::parse_enabled_for_all_content(prop_name) {
            if let PropertyId::NonCustom(nc) = prop_id {
                if let Some(lh) = nc.as_longhand() {
                    let mut css = String::new();
                    if style.computed_or_resolved_value(lh, None, &mut css).is_ok() {
                        properties.push((prop_name.clone(), CustomLayoutPropValue::Standard(css)));
                    }
                }
            }
        }
    }
    properties
}

fn compute_edges(node: &Node, available_inline_for_pct: Option<f32>) -> CustomLayoutEdges {
    let style = node.layout_style();
    let pct_basis = available_inline_for_pct.unwrap_or(0.0);
    let padding = style.padding().resolve_or_zero(Some(pct_basis), resolve_calc_value);
    let border = style.border().resolve_or_zero(Some(pct_basis), resolve_calc_value);
    let gutter = style.scrollbar_gutter();

    let is_rtl = node
        .primary_styles()
        .is_some_and(|s| !s.writing_mode.is_bidi_ltr());

    let inline_l = padding.left + border.left + gutter.left;
    let inline_r = padding.right + border.right + gutter.right;
    let block_t = padding.top + border.top + gutter.top;
    let block_b = padding.bottom + border.bottom + gutter.bottom;

    CustomLayoutEdges {
        inline_start: if is_rtl { inline_r } else { inline_l },
        inline_end: if is_rtl { inline_l } else { inline_r },
        block_start: block_t,
        block_end: block_b,
    }
}

fn logical_to_taffy_offset(
    node: &Node,
    container_inline_size: f32,
    child_inline_size: f32,
    inline_offset: f32,
    block_offset: f32,
) -> Point<f32> {
    let is_rtl = node
        .primary_styles()
        .is_some_and(|s| !s.writing_mode.is_bidi_ltr());
    let x = if is_rtl {
        container_inline_size - inline_offset - child_inline_size
    } else {
        inline_offset
    };
    Point { x, y: block_offset }
}

fn collect_layout_children(doc: &BaseDocument, dom_id: NodeId) -> Vec<NodeId> {
    let mut children = Vec::new();
    let Some(node) = doc.get_node(dom_id) else {
        return children;
    };
    let raw = node.layout_children.borrow();
    if let Some(list) = raw.as_ref() {
        for &cid in list {
            if let Some(cnode) = doc.get_node(cid) {
                if cnode.is_out_of_flow() {
                    continue;
                }
                if cnode.display_style().is_some_and(|d| d == style::values::specified::box_::Display::None) {
                    continue;
                }
                children.push(cid);
            }
        }
    }
    children
}

pub fn mark_relayout(doc: &mut BaseDocument, node_id: NodeId) {
    let mut cur = Some(node_id);
    while let Some(id) = cur {
        if let Some(node) = doc.get_node_mut(id) {
            node.clear_layout_cache();
            node.insert_damage(style::selector_parser::RestyleDamage::RELAYOUT);
            cur = node.parent;
        } else {
            break;
        }
    }
}

impl BaseDocument {
    /// pyro: replaces the per-frame CSS Layout API snapshots (by frame client id).
    pub fn set_frame_layout_worklets(
        &mut self,
        frames: std::collections::HashMap<String, Vec<(u64, CustomLayoutSnapshot)>>,
    ) {
        if frames.is_empty() && self.frame_layout_worklets.is_empty() {
            return;
        }
        self.frame_layout_worklets = std::sync::Arc::new(frames);
    }

    /// pyro: installs precomputed CSS Layout API snapshots on a child frame document
    /// keyed by `data-pyro-key`.
    pub(crate) fn install_frame_layout_worklets(&mut self, frame: Option<&[(u64, CustomLayoutSnapshot)]>) {
        let Some(frame) = frame else {
            if !self.layout_worklet_snapshots.is_empty() {
                self.layout_worklet_snapshots.clear();
            }
            return;
        };
        let attr = markup5ever::LocalName::from("data-pyro-key");
        let keyed: std::collections::HashMap<u64, NodeId> = self
            .nodes
            .iter()
            .filter(|(_, node)| node.element_data().is_some_and(|e| crate::engine_marked(&self.frames.nonce, e)))
            .filter_map(|(id, node)| Some((node.reserved_attr(&attr)?.parse::<u64>().ok()?, id)))
            .collect();
        self.layout_worklet_snapshots.clear();
        let mut to_relayout = Vec::new();
        for (key, snap) in frame {
            if let Some(&id) = keyed.get(key) {
                self.layout_worklet_snapshots.insert(id, snap.clone());
                to_relayout.push(id);
            }
        }
        for id in to_relayout {
            mark_relayout(self, id);
        }
    }
}

impl LayoutPassState<'_> {
    pub(crate) fn is_custom_layout_registered(&self, dom_id: NodeId) -> bool {
        let Some(name) = self.nodes[dom_id]
            .primary_styles()
            .and_then(|s| s.get_box().display.layout_name())
        else {
            return false;
        };
        if let Some(reg) = with_host(|h| h.is_registered(name)) {
            return reg;
        }
        self.doc
            .layout_worklet_snapshots
            .get(&dom_id)
            .is_some_and(|s| s.registered)
    }

    pub(crate) fn custom_layout(&mut self, node_id: taffy::NodeId, inputs: taffy::LayoutInput) -> taffy::LayoutOutput {
        let dom_id = dom_node_id(node_id);
        let Some(layout_name) = self.nodes[dom_id]
            .primary_styles()
            .and_then(|s| s.get_box().display.layout_name())
        else {
            return super::compute_block_layout(self, node_id, inputs, None);
        };

        let is_registered = self.is_custom_layout_registered(dom_id);
        if !is_registered {
            // Unregistered layout() behaves like normal flow-root.
            return super::compute_block_layout(self, node_id, inputs, None);
        }

        // `compute_child_layout_in_own_wm` has already transposed `inputs` into `self.layout_wm`
        // (width = inline, height = block).
        let (min_size, max_size, known_size, pb_sum) = {
            let style = self.nodes[dom_id].layout_style();
            let padding = style.padding().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
            let border = style.border().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
            let pb = padding + border;
            let content_box_inset = if style.box_sizing() == taffy::BoxSizing::ContentBox {
                pb.sum_axes()
            } else {
                Size::ZERO
            };
            let min_s = style.min_size().maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(content_box_inset);
            let max_s = style.max_size().maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(content_box_inset);
            let size_s = style.size().maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(content_box_inset);
            (min_s, max_s, size_s, pb.sum_axes())
        };
        let _ = pb_sum;

        let resolve_dim = |known: Option<f32>, style_known: Option<f32>, min_v: Option<f32>, max_v: Option<f32>| -> Option<f32> {
            let v = known.or(style_known)?;
            Some(v.maybe_clamp(min_v, max_v))
        };

        let fixed_inline = resolve_dim(
            inputs.known_dimensions.width.filter(|_| inputs.known_dimensions_are_definite.width),
            known_size.width,
            min_size.width,
            max_size.width,
        );
        let child_is_vertical = self.nodes[dom_id].writing_mode().is_vertical();
        let stretched_from_indefinite_parent = known_size.height.is_none()
            && self.nodes[dom_id].parent.is_some_and(|pid| {
                let p = &self.nodes[pid];
                match p.taffy_display() {
                    taffy::Display::Flex => inputs.parent_size.height.is_none() && !p.is_column_flex_container(),
                    taffy::Display::Grid => grid_parent_block_track_is_indefinite(p, child_is_vertical),
                    _ => false,
                }
            });
        let fixed_block = resolve_dim(
            inputs
                .known_dimensions
                .height
                .filter(|_| inputs.known_dimensions_are_definite.height && !stretched_from_indefinite_parent),
            known_size.height,
            min_size.height,
            max_size.height,
        )
        .or_else(|| {
            self.quirky_fill_height(dom_id, inputs.parent_size)
                .map(|h| (h + pb_sum.height).maybe_clamp(min_size.height, max_size.height))
        });

        let avail_inline = fixed_inline.or_else(|| match inputs.available_space.width {
            AvailableSpace::Definite(w) => Some(w),
            _ => None,
        });
        let avail_block = fixed_block.or_else(|| match inputs.available_space.height {
            AvailableSpace::Definite(h) => Some(h),
            _ => None,
        });
        let pct_inline = avail_inline;
        let pct_block = avail_block;

        let edges = compute_edges(&self.nodes[dom_id], inputs.parent_size.width);

        // Handle intrinsic sizing (ComputeSize with MinContent/MaxContent on inline axis).
        let is_intrinsic_inline = inputs.run_mode == RunMode::ComputeSize
            && inputs.axis == RequestedAxis::Horizontal
            && fixed_inline.is_none()
            && matches!(inputs.available_space.width, AvailableSpace::MinContent | AvailableSpace::MaxContent);

        let child_ids = collect_layout_children(self.doc, dom_id);

        if is_intrinsic_inline {
            let child_parent_size = Size {
                width: fixed_inline.map(|v| (v - edges.inline_start - edges.inline_end).max(0.0)),
                height: fixed_block.map(|v| (v - edges.block_start - edges.block_end).max(0.0)),
            };
            let intrinsic = self.run_or_lookup_intrinsic(dom_id, layout_name, edges, &child_ids, child_parent_size);
            if let Some((min_c, max_c)) = intrinsic {
                let content_w = match inputs.available_space.width {
                    AvailableSpace::MinContent => min_c,
                    _ => max_c,
                };
                let w = content_w
                    .max(edges.inline_start + edges.inline_end)
                    .maybe_clamp(min_size.width, max_size.width);
                let h = fixed_block.unwrap_or(0.0);
                return taffy::LayoutOutput::from_outer_size(Size { width: w, height: h });
            }
            // Fallback to block layout if intrinsicSizes failed.
            return super::compute_block_layout(self, node_id, inputs, None);
        }

        let data_id = self.custom_layout_child_data.remove(&dom_id);
        let container_constraints = CustomLayoutConstraintsInput {
            available_inline_size: avail_inline,
            available_block_size: avail_block,
            fixed_inline_size: fixed_inline,
            fixed_block_size: fixed_block,
            percentage_inline_size: pct_inline,
            percentage_block_size: pct_block,
            data_id,
        };

        let layout_output = self.run_or_lookup_layout(
            dom_id,
            layout_name,
            edges,
            container_constraints,
            &child_ids,
        );

        let is_shrink_to_fit = self.nodes[dom_id].is_out_of_flow()
            || self.nodes[dom_id].primary_styles().is_some_and(|s| {
                let b = s.get_box();
                b.display.outside() == style::values::specified::box_::DisplayOutside::Inline
                    || b.float != style::computed_values::float::T::None
            });

        let Some(output) = layout_output else {
            // Fallback to block layout!
            let mut fallback_inputs = inputs;
            if is_shrink_to_fit && fixed_inline.is_none() {
                let cached_intrinsic = self
                    .doc
                    .layout_worklet_snapshots
                    .get(&dom_id)
                    .and_then(|s| s.intrinsic_sizes)
                    .or_else(|| {
                        let child_parent_size = Size {
                            width: None,
                            height: fixed_block.map(|v| (v - edges.block_start - edges.block_end).max(0.0)),
                        };
                        self.run_or_lookup_intrinsic(dom_id, layout_name, edges, &child_ids, child_parent_size)
                    });
                if let Some((min_c, max_c)) = cached_intrinsic {
                    let content = match avail_inline {
                        Some(a) => max_c.min(min_c.max(a)),
                        None => max_c,
                    };
                    let w = content
                        .max(edges.inline_start + edges.inline_end)
                        .maybe_clamp(min_size.width, max_size.width);
                    fallback_inputs.known_dimensions.width = Some(w);
                    fallback_inputs.known_dimensions_are_definite.width = true;
                }
            }
            return super::compute_block_layout(self, node_id, fallback_inputs, None);
        };

        // Determine container's final size in `self.layout_wm` (width = inline, height = block).
        let inline_size = fixed_inline.unwrap_or_else(|| {
            if is_shrink_to_fit {
                let content = self
                    .doc
                    .layout_worklet_snapshots
                    .get(&dom_id)
                    .and_then(|s| s.intrinsic_sizes)
                    .map(|(min_c, max_c)| match avail_inline {
                        Some(a) => max_c.min(min_c.max(a)),
                        None => max_c,
                    })
                    .unwrap_or(0.0);
                content
                    .max(edges.inline_start + edges.inline_end)
                    .maybe_clamp(min_size.width, max_size.width)
            } else {
                let content = avail_inline.unwrap_or(0.0);
                content.max(edges.inline_start + edges.inline_end)
            }
        });
        let block_size = fixed_block.unwrap_or_else(|| {
            let auto_b = output.auto_block_size.unwrap_or(0.0);
            auto_b.maybe_clamp(min_size.height, max_size.height).max(edges.block_start + edges.block_end)
        });

        let own_size = Size { width: inline_size, height: block_size };

        if inputs.run_mode == RunMode::PerformLayout {
            let mut placed = vec![false; child_ids.len()];
            for frag in &output.child_fragments {
                if let Some(&cid) = child_ids.get(frag.child_index) {
                    placed[frag.child_index] = true;
                    let child_taffy_id = taffy_node_id(cid);
                    if let Some(d_id) = frag.constraints.data_id {
                        self.custom_layout_child_data.insert(cid, d_id);
                    }
                    let child_inputs = self.build_child_layout_input(frag.constraints, RunMode::PerformLayout);
                    let child_out = self.compute_child_layout(child_taffy_id, child_inputs);
                    let loc = logical_to_taffy_offset(
                        &self.nodes[dom_id],
                        own_size.width,
                        child_out.size.width,
                        frag.inline_offset,
                        frag.block_offset,
                    );
                    self.set_unrounded_layout(
                        taffy_node_id(cid),
                        &taffy::Layout {
                            order: 0,
                            size: child_out.size,
                            scrollable_overflow_rect: child_out.scrollable_overflow_rect,
                            scrollbar_size: Size::ZERO,
                            border: Rect::ZERO,
                            padding: Rect::ZERO,
                            margin: Rect::ZERO,
                            location: loc,
                        },
                    );
                }
            }
            for (idx, &was_placed) in placed.iter().enumerate() {
                if !was_placed {
                    let cid = child_ids[idx];
                    self.set_unrounded_layout(taffy_node_id(cid), &taffy::Layout::with_order(0));
                }
            }
        }

        taffy::LayoutOutput {
            size: own_size,
            baselines: Baselines {
                first: output.baseline,
                ..Baselines::NONE
            },
            ..taffy::LayoutOutput::DEFAULT
        }
    }

    fn build_child_layout_input(
        &self,
        c: CustomLayoutConstraintsInput,
        run_mode: RunMode,
    ) -> taffy::LayoutInput {
        taffy::LayoutInput {
            run_mode,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Both,
            known_dimensions: Size { width: c.fixed_inline_size, height: c.fixed_block_size },
            known_dimensions_are_definite: Size {
                width: c.fixed_inline_size.is_some(),
                height: c.fixed_block_size.is_some(),
            },
            parent_size: Size {
                width: c.percentage_inline_size.or(c.available_inline_size).or(c.fixed_inline_size),
                height: c.percentage_block_size.or(c.fixed_block_size),
            },
            available_space: Size {
                width: c.available_inline_size.or(c.fixed_inline_size).map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                height: c.available_block_size.or(c.fixed_block_size).map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
            },
            vertical_margins_are_collapsible: Line::FALSE,
            extra_padding: Rect::ZERO,
        }
    }

    fn run_or_lookup_intrinsic(
        &mut self,
        dom_id: NodeId,
        layout_name: &str,
        edges: CustomLayoutEdges,
        child_ids: &[NodeId],
        child_parent_size: Size<Option<f32>>,
    ) -> Option<(f32, f32)> {
        let has_host = ACTIVE_HOST.with(|c| c.borrow().is_some());
        if !has_host {
            return self.doc.layout_worklet_snapshots.get(&dom_id).and_then(|s| s.intrinsic_sizes);
        }

        let (in_props, child_in_props) = with_host(|h| (h.input_properties(layout_name), h.child_input_properties(layout_name)))?;
        let container_info = CustomLayoutNodeInfo {
            edges,
            constraints: CustomLayoutConstraintsInput::default(),
            properties: collect_node_properties(self.doc, dom_id, &in_props),
        };
        let children_info: Vec<CustomLayoutChildInfo> = child_ids
            .iter()
            .map(|&cid| CustomLayoutChildInfo {
                properties: collect_node_properties(self.doc, cid, &child_in_props),
            })
            .collect();

        let res = with_host(|h| {
            h.run_intrinsic_sizes(layout_name, &container_info, &children_info, &mut |idx| {
                let Some(&cid) = child_ids.get(idx) else { return (0.0, 0.0) };
                let c_taffy = taffy_node_id(cid);
                let min_in = taffy::LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: taffy::SizingMode::InherentSize,
                    axis: RequestedAxis::Horizontal,
                    parent_size: child_parent_size,
                    available_space: Size { width: AvailableSpace::MinContent, height: AvailableSpace::MaxContent },
                    ..taffy::LayoutInput::HIDDEN
                };
                let max_in = taffy::LayoutInput {
                    available_space: Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent },
                    ..min_in
                };
                let min_w = self.compute_child_layout(c_taffy, min_in).size.width;
                let max_w = self.compute_child_layout(c_taffy, max_in).size.width;
                (min_w, max_w)
            })
        })
        .flatten();

        let entry = self.doc.layout_worklet_snapshots.entry(dom_id).or_default();
        entry.registered = true;
        entry.intrinsic_sizes = res;
        res
    }

    fn run_or_lookup_layout(
        &mut self,
        dom_id: NodeId,
        layout_name: &str,
        edges: CustomLayoutEdges,
        constraints: CustomLayoutConstraintsInput,
        child_ids: &[NodeId],
    ) -> Option<CustomLayoutOutput> {
        let has_host = ACTIVE_HOST.with(|c| c.borrow().is_some());
        if !has_host {
            return self
                .doc
                .layout_worklet_snapshots
                .get(&dom_id)
                .and_then(|s| s.layout_output.clone());
        }

        let (in_props, child_in_props) = with_host(|h| (h.input_properties(layout_name), h.child_input_properties(layout_name)))?;
        let container_info = CustomLayoutNodeInfo {
            edges,
            constraints,
            properties: collect_node_properties(self.doc, dom_id, &in_props),
        };
        let children_info: Vec<CustomLayoutChildInfo> = child_ids
            .iter()
            .map(|&cid| CustomLayoutChildInfo {
                properties: collect_node_properties(self.doc, cid, &child_in_props),
            })
            .collect();

        let parent_wm = self.layout_wm;
        let res = with_host(|h| {
            h.run_layout(layout_name, &container_info, &children_info, &mut |idx, c_in| {
                let Some(&cid) = child_ids.get(idx) else {
                    return CustomChildFragmentResult::default();
                };
                self.nodes[cid].clear_layout_cache();
                if let Some(d_id) = c_in.data_id {
                    self.custom_layout_child_data.insert(cid, d_id);
                }
                let c_taffy = taffy_node_id(cid);
                let child_inputs = self.build_child_layout_input(c_in, RunMode::PerformLayout);
                let out = self.compute_child_layout(c_taffy, child_inputs);
                let child_wm = self.layout_wm_of(cid);
                let baseline = if child_wm.is_vertical() == parent_wm.is_vertical() {
                    out.baselines.first
                } else {
                    None
                };
                let data_id = self
                    .doc
                    .layout_worklet_snapshots
                    .get(&cid)
                    .and_then(|s| s.layout_output.as_ref())
                    .and_then(|o| o.data_id);
                CustomChildFragmentResult {
                    inline_size: out.size.width,
                    block_size: out.size.height,
                    baseline,
                    data_id,
                }
            })
        })
        .flatten();

        let entry = self.doc.layout_worklet_snapshots.entry(dom_id).or_default();
        entry.registered = true;
        entry.layout_output = res.clone();
        res
    }
}

/// Whether a grid parent's block-axis track for a child with `child_is_vertical` has an
/// indefinite (intrinsic / auto) size that should yield `fixedBlockSize: null`.
fn grid_parent_block_track_is_indefinite(parent: &crate::Node, child_is_vertical: bool) -> bool {
    use style::values::generics::grid::{GenericTrackBreadth, GenericTrackListValue, GenericTrackSize, GridTemplateComponent};
    let Some(styles) = parent.primary_styles() else {
        return false;
    };
    let pos = styles.get_position();
    let parent_is_vertical = parent.writing_mode().is_vertical();
    let use_rows = parent_is_vertical == child_is_vertical;
    let container_indefinite = if child_is_vertical { pos.width.is_auto() } else { pos.height.is_auto() };
    let template = if use_rows { &pos.grid_template_rows } else { &pos.grid_template_columns };
    let track_definite = |ts: &style::values::computed::TrackSize| match ts {
        GenericTrackSize::Breadth(b) => match b {
            GenericTrackBreadth::Breadth(lp) => lp.to_percentage().is_none() || !container_indefinite,
            GenericTrackBreadth::Flex(_) => !container_indefinite,
            GenericTrackBreadth::Auto | GenericTrackBreadth::MinContent | GenericTrackBreadth::MaxContent => false,
        },
        GenericTrackSize::Minmax(_, max_b) => match max_b {
            GenericTrackBreadth::Breadth(lp) => lp.to_percentage().is_none() || !container_indefinite,
            GenericTrackBreadth::Flex(_) => !container_indefinite,
            GenericTrackBreadth::Auto | GenericTrackBreadth::MinContent | GenericTrackBreadth::MaxContent => false,
        },
        GenericTrackSize::FitContent(_) => false,
    };
    match template {
        GridTemplateComponent::None => {
            let auto_tracks = if use_rows { &pos.grid_auto_rows } else { &pos.grid_auto_columns };
            auto_tracks.0.iter().all(|ts| !track_definite(ts))
        }
        GridTemplateComponent::TrackList(list) => list.values.iter().any(|v| match v {
            GenericTrackListValue::TrackSize(ts) => !track_definite(ts),
            GenericTrackListValue::TrackRepeat(rep) => rep.track_sizes.iter().any(|ts| !track_definite(ts)),
        }),
        GridTemplateComponent::Subgrid(_) => false,
    }
}
