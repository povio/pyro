use blitz_traits::node_id::NodeId;
use core::str;
use std::sync::Arc;
use stylo_taffy::CopyStyleGetters;

use markup5ever::{QualName, local_name, ns};
use parley::StyleProperty;
use style::{
    computed_values::position::T as PositionProperty,
    data::ElementData as StyloElementData,
    shared_lock::StylesheetGuards,
    values::{
        computed::{Content, Display, Float},
        specified::box_::{DisplayInside, DisplayOutside},
    },
};
use thin_vec::ThinVec;

use crate::{
    BaseDocument, ElementData, Node, NodeData,
    layout::damage::{
        CONSTRUCT_BOX, CONSTRUCT_DESCENDENT, CONSTRUCT_FC, INLINE_CONTENT, sort_layout_children_by_order,
    },
    node::{NodeFlags, NodeKind, SpecialElementData, TextInputData, TextLayout},
    qual_name, stylo_to_parley,
    traversal::iter_children_and_pseudos,
};

use super::scroll_markers;
use super::{
    counters::Piece, damage::ALL_DAMAGE, list::collect_list_item_children,
    replaced::is_inline_box, table::build_table_context,
};

const DUMMY_NAME: QualName = qual_name!("div", html);

#[derive(Clone)]
pub(crate) struct ConstructionTask {
    pub(crate) node_id: NodeId,
    pub(crate) data: ConstructionTaskData,
}

pub(crate) struct ConstructionTaskResult {
    pub(crate) node_id: NodeId,
    pub(crate) data: ConstructionTaskResultData,
}

#[derive(Clone)]
pub(crate) enum ConstructionTaskData {
    InlineLayout(Box<TextLayout>),
}

pub(crate) enum ConstructionTaskResultData {
    InlineLayout(Box<TextLayout>),
}

/// Accumulator threaded through layout-child collection.
///
/// `children` is the list of layout children being built up, and
/// `anonymous_block_id` is the currently-open anonymous block container (if
/// any) that wrapping children are being appended to.
#[derive(Default)]
pub(crate) struct LayoutChildren {
    pub(crate) children: ThinVec<NodeId>,
    pub(crate) anonymous_block_id: Option<NodeId>,
    /// All anonymous blocks created while collecting these layout children.
    ///
    /// These are recorded on the container node so they can be deallocated the
    /// next time it is reconstructed.
    pub(crate) anonymous_blocks: ThinVec<NodeId>,
}

impl LayoutChildren {
    /// Append a single layout child.
    fn push(&mut self, child_id: NodeId, doc: &mut BaseDocument) {
        self.maybe_push_anon_block(doc);
        self.children.push(child_id);
    }

    /// Append all layout children in `slice`.
    fn extend(&mut self, slice: &[NodeId], doc: &mut BaseDocument) {
        self.maybe_push_anon_block(doc);
        self.children.extend_from_slice(slice);
    }

    fn maybe_push_anon_block(&mut self, doc: &mut BaseDocument) {
        fn block_is_only_whitespace(doc: &BaseDocument, node_id: NodeId) -> bool {
            for child_id in doc.nodes[node_id].children.iter().copied() {
                let child = &doc.nodes[child_id];
                if !child.is_collapsible_whitespace_node() || is_empty_generated_text(doc, child_id) {
                    return false;
                }
            }

            true
        }

        // If anonymous block node only contains whitespace then delete it
        if let Some(anon_id) = self.anonymous_block_id {
            if block_is_only_whitespace(doc, anon_id) {
                // Remove by identity, not pop(): hoisted display:contents
                // children may have been pushed after the anon block.
                if let Some(pos) = self.children.iter().rposition(|id| *id == anon_id) {
                    self.children.remove(pos);
                }
                self.anonymous_blocks.retain(|id| *id != anon_id);
                doc.remove_node_from_tree(anon_id);
            }
        }

        self.anonymous_block_id = None;
    }

    fn push_wrapped(
        &mut self,
        container_node_id: NodeId,
        child_id: NodeId,
        doc: &mut BaseDocument,
    ) {
        if self.anonymous_block_id.is_none() {
            self.create_anonymous_block(container_node_id, doc);
        }
        doc.nodes[self.anonymous_block_id.unwrap()]
            .children
            .push(child_id);
    }

    fn create_anonymous_block(&mut self, container_node_id: NodeId, doc: &mut BaseDocument) {
        use style::selector_parser::PseudoElement;

        const NAME: QualName = QualName {
            prefix: None,
            ns: ns!(html),
            local: local_name!("div"),
        };
        let node_id = doc.create_node(NodeData::AnonymousBlock(Box::new(ElementData::new(
            NAME,
            Vec::new(),
        ))));

        // Set style data. pyro: the anonymous blocks of an inline box split around block-level
        // content are boxes of the block container around it (CSS 2.1 § 9.2.1.1), so they
        // inherit from it: its strut, alignment and direction; the split inline is a span in them.
        let mut style_node_id = container_node_id;
        while doc.nodes[style_node_id].is_split_inline() {
            match doc.nodes[style_node_id].parent {
                Some(parent) if doc.nodes[parent].primary_styles().is_some() => style_node_id = parent,
                _ => break,
            }
        }
        let parent_style = doc.nodes[style_node_id].primary_styles().unwrap();
        let read_guard = doc.guard.read();
        let guards = StylesheetGuards::same(&read_guard);
        let style = doc.stylist.style_for_anonymous::<&Node>(
            &guards,
            &PseudoElement::ServoAnonymousBox,
            &parent_style,
        );
        let mut stylo_element_data = StyloElementData {
            damage: ALL_DAMAGE,
            ..Default::default()
        };
        drop(parent_style);

        stylo_element_data.styles.primary = Some(style);
        stylo_element_data.set_restyled();

        *doc.nodes[node_id]
            .stylo_element_data_mut()
            .ensure_init_mut() = stylo_element_data;
        doc.nodes[node_id].update_layout_styles();

        if doc.nodes[container_node_id]
            .flags
            .contains(NodeFlags::IS_IN_DOCUMENT)
        {
            doc.nodes[node_id].flags.insert(NodeFlags::IS_IN_DOCUMENT);
        }
        doc.nodes[node_id].parent = Some(container_node_id);
        doc.nodes[node_id]
            .layout_parent
            .set(Some(container_node_id));
        doc.nodes[node_id].flags.insert(NodeFlags::WRAPS_BOX_RUN);

        self.children.push(node_id);
        self.anonymous_block_id = Some(node_id);
        self.anonymous_blocks.push(node_id);
    }
}

/// pyro: an `<input>`'s `type` attribute as the keyword of its state, lowercase: `None` for the
/// Text state of a missing, empty or unknown value (HTML: the invalid value default).
pub(crate) fn input_type_keyword(attr: Option<&str>) -> Option<&'static str> {
    const KEYWORDS: [&str; 22] = [
        "hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time",
        "datetime-local", "number", "range", "color", "checkbox", "radio", "file", "submit", "image", "reset",
        "button",
    ];
    let attr = attr?;
    KEYWORDS.into_iter().find(|keyword| attr.eq_ignore_ascii_case(keyword))
}

/// pyro: whether `node` is an SVG `<foreignObject>` element.
pub(crate) fn is_foreign_object(node: &Node) -> bool {
    node.data
        .downcast_element()
        .is_some_and(|el| el.name.ns == ns!(svg) && &*el.name.local == "foreignObject")
}

/// pyro: the `<foreignObject>` elements in the `<svg>` at `svg` (not those in one of them: they
/// are in its HTML content, which another `<svg>` there draws), in tree order.
fn svg_foreign_objects(doc: &BaseDocument, svg: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack: Vec<(NodeId, bool)> = doc.nodes[svg].children.iter().rev().copied().map(|id| (id, false)).collect();
    while let Some((id, in_use_shadow)) = stack.pop() {
        let node = &doc.nodes[id];
        if node.primary_styles().is_none_or(|s| s.clone_display().is_none()) {
            continue;
        }
        let mut child_in_use_shadow = in_use_shadow;
        if let Some(e) = node.element_data()
            && e.name.ns == ns!(svg)
        {
            match &*e.name.local {
                "defs"
                | "pattern"
                | "clipPath"
                | "mask"
                | "marker"
                | "linearGradient"
                | "radialGradient"
                | "filter" => continue,
                "symbol" if !in_use_shadow => continue,
                "use" => {
                    if !node.is_shadow_host() {
                        continue;
                    }
                    child_in_use_shadow = true;
                }
                _ => {}
            }
        }
        if is_foreign_object(node) {
            out.push(id);
            continue;
        }
        stack.extend(node.children.iter().rev().copied().map(|cid| (cid, child_in_use_shadow)));
    }
    out
}

/// pyro: removes the construction damage of the `<svg>` at `svg` and its subtree, but for the
/// subtrees of its `<foreignObject>`s ([`svg_foreign_objects`]).
fn clear_svg_construct_damage(doc: &mut BaseDocument, svg: NodeId) {
    let mut stack = vec![svg];
    while let Some(id) = stack.pop() {
        if id != svg && is_foreign_object(&doc.nodes[id]) {
            continue;
        }
        doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
        stack.extend(doc.nodes[id].children.iter().copied());
    }
}

fn push_children_and_pseudos(layout_children: &mut ThinVec<NodeId>, node: &Node) {
    if let Some(checkmark) = node.checkmark() {
        layout_children.push(checkmark);
    }
    if let Some(before) = node.before() {
        layout_children.push(before);
    }
    if is_base_select_dropdown(node) {
        if let Some(btn) = base_select_invoker_button_node(node) {
            layout_children.push(btn);
        } else if let Some(label) = node.select_label() {
            layout_children.push(label);
        }
    } else if is_base_select_picker(node) {
        if let Some(select_id) = node.parent {
            let select_node = node.with(select_id);
            let invoker = base_select_invoker_button_node(select_node);
            let children = select_node.children.iter().copied().filter(|&child_id| {
                Some(child_id) != invoker && {
                    let child_node = node.with(child_id);
                    child_node.data.kind() != NodeKind::Comment && !child_node.flags.contains(NodeFlags::RUNS_IN)
                }
            });
            layout_children.extend(children);
        }
    } else if let Some(label) = node
        .select_label()
        .filter(|_| node.element_data().is_some_and(|el| el.name.local == local_name!("option")))
    {
        layout_children.push(label);
    } else if is_base_meter(node) {
        if let Some(track) = node.slider_track() {
            layout_children.push(track);
        }
    } else if let Some(fill) = node.slider_fill() {
        layout_children.push(fill);
    } else {
        // pyro: with the scroll pseudo-element boxes around each child (`scroll_markers`).
        let children = node.children.iter().copied().filter(|child_id| {
            let child_node = node.with(*child_id);
            child_node.data.kind() != NodeKind::Comment && !child_node.flags.contains(NodeFlags::RUNS_IN)
        });
        layout_children.extend(with_interest_buttons(
            node.tree(),
            scroll_markers::with_box_siblings(node.tree(), node.id, children),
        ));
    }
    if let Some(picker) = node.picker() {
        layout_children.push(picker);
    }
    if let Some(after) = node.after() {
        layout_children.push(after);
    }
    if let Some(picker_icon) = node.picker_icon() {
        layout_children.push(picker_icon);
    }
}

/// Wrapping policy of the nearest non-contents ancestor container. Children
/// hoisted out of display:contents nodes must be wrapped in anonymous blocks
/// exactly as if they were direct children of that container: without this,
/// a bare text node could end up as the layout child of a block/flex/grid
/// container, which cannot be laid out (text nodes carry no style).
#[derive(Copy, Clone)]
struct WrapContext {
    /// The container whose style anonymous blocks inherit from.
    container_node_id: NodeId,
    needs_wrap: fn(NodeKind, DisplayOutside) -> bool,
}

fn block_item_needs_wrap(child_node_kind: NodeKind, display_outside: DisplayOutside) -> bool {
    child_node_kind == NodeKind::Text || display_outside == DisplayOutside::Inline
}

/// Used for flex/grid containers, and for flow containers whose in-flow
/// children are all out-of-flow (where inline elements are pushed raw, but
/// bare text still cannot be laid out directly).
fn text_item_needs_wrap(child_node_kind: NodeKind, _display_outside: DisplayOutside) -> bool {
    child_node_kind == NodeKind::Text
}

/// Push a single hoisted child, recursing through display:contents nodes and
/// wrapping text/inline children per the ancestor container's `WrapContext`.
fn push_hoisted_child(
    doc: &mut BaseDocument,
    child_id: NodeId,
    out: &mut LayoutChildren,
    wrap: Option<WrapContext>,
) {
    let child = &doc.nodes[child_id];
    let child_display = child.display_style().unwrap_or(Display::inline());
    if matches!(child_display.inside(), DisplayInside::Contents) {
        collect_layout_children_with_wrap(doc, child_id, out, wrap);
        return;
    }
    // No box: it doesn't end a run of inline content.
    if matches!(child_display.inside(), DisplayInside::None) && out.anonymous_block_id.is_some() {
        out.children.push(child_id);
        return;
    }
    if let Some(wrap_ctx) = wrap {
        let child_node_kind = if child.is_line_break() {
            NodeKind::Text
        } else {
            child.data.kind()
        };
        let display_outside = if child.is_or_contains_block() {
            DisplayOutside::Block
        } else {
            child_display.outside()
        };
        if (wrap_ctx.needs_wrap)(child_node_kind, display_outside) {
            out.push_wrapped(wrap_ctx.container_node_id, child_id, doc);
            return;
        }
    }
    out.push(child_id, doc);
}

/// Push the container's children (and ::before/::after pseudos) as layout
/// children, hoisting transparently through display:contents nodes and
/// filtering out comments and whitespace.
fn push_hoisted_children_and_pseudos(
    doc: &mut BaseDocument,
    container_node_id: NodeId,
    out: &mut LayoutChildren,
    wrap: Option<WrapContext>,
) {
    if let Some(before) = doc.nodes[container_node_id].before() {
        push_hoisted_child(doc, before, out, wrap);
    }
    // Take children array from node to avoid borrow checker issues.
    let children = std::mem::take(&mut doc.nodes[container_node_id].children);
    // pyro: with the scroll pseudo-element boxes around each child (`scroll_markers`).
    let boxes: Vec<NodeId> = scroll_markers::with_box_siblings(&doc.nodes, container_node_id, children.iter().copied()).collect();
    doc.nodes[container_node_id].children = children;
    for child_id in boxes {
        let child = &doc.nodes[child_id];
        if child.data.kind() == NodeKind::Comment {
            continue;
        }
        if child.is_collapsible_whitespace_node() {
            // pyro: white space inside a run of inline content stays in the run: it separates the
            // texts around it, which may come from other `display: contents` elements (`x <div
            // style="display: contents">y</div>` is "x y"). White space that starts a run, or makes
            // a run alone, gives no box.
            if let (Some(wrap_ctx), Some(_)) = (wrap, out.anonymous_block_id) {
                out.push_wrapped(wrap_ctx.container_node_id, child_id, doc);
            }
            continue;
        }
        push_hoisted_child(doc, child_id, out, wrap);
    }
    if let Some(after) = doc.nodes[container_node_id].after() {
        push_hoisted_child(doc, after, out, wrap);
    }
}

fn push_non_whitespace_children_and_pseudos(layout_children: &mut ThinVec<NodeId>, node: &Node) {
    if let Some(checkmark) = node.checkmark() {
        layout_children.push(checkmark);
    }
    if let Some(before) = node.before() {
        layout_children.push(before);
    }
    if is_base_select_dropdown(node) {
        if let Some(btn) = base_select_invoker_button_node(node) {
            layout_children.push(btn);
        } else if let Some(label) = node.select_label() {
            layout_children.push(label);
        }
    } else if is_base_select_picker(node) {
        if let Some(select_id) = node.parent {
            let select_node = node.with(select_id);
            let invoker = base_select_invoker_button_node(select_node);
            let children = select_node.children.iter().copied().filter(|&child_id| {
                Some(child_id) != invoker && {
                    let child_node = node.with(child_id);
                    !child_node.is_whitespace_node()
                        && child_node.data.kind() != NodeKind::Comment
                        && !child_node.flags.contains(NodeFlags::RUNS_IN)
                }
            });
            layout_children.extend(children);
        }
    } else if let Some(label) = node
        .select_label()
        .filter(|_| node.element_data().is_some_and(|el| el.name.local == local_name!("option")))
    {
        layout_children.push(label);
    } else if is_base_meter(node) {
        if let Some(track) = node.slider_track() {
            layout_children.push(track);
        }
    } else if let Some(fill) = node.slider_fill() {
        layout_children.push(fill);
    } else {
        // pyro: with the scroll pseudo-element boxes around each child (`scroll_markers`).
        let children = node.children.iter().copied().filter(|child_id| {
            let child_node = node.with(*child_id);
            !child_node.is_whitespace_node()
                && child_node.data.kind() != NodeKind::Comment
                && !child_node.flags.contains(NodeFlags::RUNS_IN)
        });
        layout_children.extend(with_interest_buttons(
            node.tree(),
            scroll_markers::with_box_siblings(node.tree(), node.id, children),
        ));
    }
    if let Some(picker) = node.picker() {
        layout_children.push(picker);
    }
    if let Some(after) = node.after() {
        layout_children.push(after);
    }
    if let Some(picker_icon) = node.picker_icon() {
        layout_children.push(picker_icon);
    }
}

/// pyro: whether a flow container with only out-of-flow children has a text indent and an
/// absolutely positioned child that would be inline-level: its static position is on the
/// container's (empty) first line, after the indent (WPT css-text
/// `text-indent-with-absolute-pos-child`), so the children are laid out inline, not hoisted.
fn indents_inline_level_abspos(doc: &BaseDocument, container_node_id: NodeId) -> bool {
    let node = &doc.nodes[container_node_id];
    let indented = node.primary_styles().is_some_and(|style| {
        let indent = style.slow_clone_text_indent().length;
        indent.resolve(style::values::computed::CSSPixelLength::new(100.0)).px() != 0.0
            || indent.resolve(style::values::computed::CSSPixelLength::new(0.0)).px() != 0.0
    });
    indented
        && node.children.iter().any(|&child| {
            doc.nodes[child].primary_styles().is_some_and(|style| {
                style.clone_position().is_absolutely_positioned()
                    && style.get_box().original_display.outside() == DisplayOutside::Inline
            })
        })
}

/// Result of classifying the in-flow children of a flow container as
/// all-block, all-inline and/or all-out-of-flow.
struct FlowClassification {
    all_block: bool,
    all_inline: bool,
    all_out_of_flow: bool,
    has_contents: bool,
    /// An in-flow inline-level child that is laid out in an anonymous block (text, or an inline box without block content).
    has_inline_level: bool,
}

impl Default for FlowClassification {
    fn default() -> Self {
        Self {
            all_block: true,
            all_inline: true,
            all_out_of_flow: true,
            has_contents: false,
            has_inline_level: false,
        }
    }
}

/// Classify a flow container's children (including its ::before/::after
/// pseudo-elements) for inline-vs-block layout, recursing transparently
/// through display:contents nodes (whose children participate in the
/// container's formatting context).
fn classify_flow_children(
    doc: &BaseDocument,
    container_node_id: NodeId,
    classification: &mut FlowClassification,
) {
    let node = &doc.nodes[container_node_id];
    // ::before/::after pseudos vote like children: a pseudo with display:contents is
    // transparent for box generation, so its children (e.g. generated text) participate
    // in the container's formatting context, and any other pseudo generates its own
    // inline or block box in that formatting context.
    let pseudo_ids = node.before().into_iter().chain(node.after());
    let picker_children: Vec<NodeId>;
    let track_child: [NodeId; 1];
    let fill_child: [NodeId; 1];
    let (child_slice, child_count) = if is_base_select_picker(node) {
        if let Some(select_id) = node.parent {
            let select_node = &doc.nodes[select_id];
            let invoker = base_select_invoker_button_node(select_node);
            picker_children = select_node
                .children
                .iter()
                .copied()
                .filter(|&c| Some(c) != invoker)
                .collect();
            (picker_children.as_slice(), picker_children.len())
        } else {
            (&[][..], 0)
        }
    } else if is_base_meter(node) {
        if let Some(track_id) = node.slider_track() {
            track_child = [track_id];
            (&track_child[..], 1)
        } else {
            (&[][..], 0)
        }
    } else if let Some(fill_id) = node.slider_fill() {
        fill_child = [fill_id];
        (&fill_child[..], 1)
    } else {
        (node.children.as_slice(), node.children.len())
    };
    let child_ids = child_slice.iter().copied().chain(pseudo_ids);
    // pyro: the scroll pseudo-element boxes around the children vote like children
    // (`scroll_markers`); they are no split inline (`usize::MAX`).
    let indexed: Vec<(usize, NodeId)> = if scroll_markers::any_box_siblings(&doc.nodes, container_node_id) {
        scroll_markers::indexed_with_box_siblings(&doc.nodes, container_node_id, child_ids)
    } else {
        child_ids.enumerate().collect()
    };
    let indexed: Vec<(usize, NodeId)> = indexed
        .into_iter()
        .flat_map(|(i, id)| {
            let ib = doc.nodes[id].interest_button();
            std::iter::once((i, id)).chain(ib.map(|ib_id| (usize::MAX, ib_id)))
        })
        .collect();
    for (index, child_id) in indexed {
        let child = &doc.nodes[child_id];

        // pyro: a split inline's head or tail is inline content.
        if index < child_count && node.split_ref_at(index, child_count).is_some() {
            classification.all_out_of_flow = false;
            classification.all_block = false;
            classification.has_inline_level = true;
            continue;
        }

        // Comment nodes generate no boxes and must not affect the
        // inline-vs-block classification: an unstyled comment would
        // default to display:inline below and force an inline
        // formatting context on the container, swallowing element
        // siblings into the inline layout (zero-sizing any
        // out-of-flow ones).
        // pyro: nor does a run-in that runs in (`resolve_run_ins`): the next block lays it out.
        if child.data.kind() == NodeKind::Comment || child.flags.contains(NodeFlags::RUNS_IN) {
            continue;
        }

        // Unwraps on Text and SVG nodes
        let style = child.primary_styles();
        let style = style.as_ref();
        let display = child.display_style().unwrap_or(Display::inline());
        if matches!(display.inside(), DisplayInside::Contents) {
            // Transparent for box generation: the contents node casts
            // no vote itself — its children decide.
            classification.has_contents = true;
            crate::util::ensure_stack(|| classify_flow_children(doc, child_id, classification));
        } else if matches!(display.inside(), DisplayInside::None) {
            // display:none children generate no boxes and cast no vote.
            continue;
        } else if child.is_line_break() {
            classification.all_out_of_flow = false;
            classification.all_block = false;
        } else {
            let position = style
                .map(|s| s.clone_position())
                .unwrap_or(PositionProperty::Static);
            let float = if child.is_br_or_wbr() {
                Float::None
            } else {
                style.map(|s| s.clone_float()).unwrap_or(Float::None)
            };

            // Ignore nodes whose whitespace is entirely collapsed away
            if child.is_collapsible_whitespace_node() {
                continue;
            }

            // display:none children generate no boxes and cast no vote
            if matches!(display.outside(), DisplayOutside::None) {
                continue;
            }

            let is_in_flow = matches!(
                position,
                PositionProperty::Static | PositionProperty::Relative | PositionProperty::Sticky
            ) && matches!(float, Float::None);

            if !is_in_flow {
                continue;
            }

            classification.all_out_of_flow = false;
            let effective_outside = if matches!(display.outside(), DisplayOutside::InternalTable | DisplayOutside::TableCaption)
                && child.element_data().is_some_and(super::replaced::is_replaced_for_display_fixup)
            {
                DisplayOutside::Inline
            } else {
                display.outside()
            };
            match effective_outside {
                DisplayOutside::None => {}
                DisplayOutside::Block
                | DisplayOutside::TableCaption
                | DisplayOutside::InternalTable => classification.all_inline = false,
                DisplayOutside::Inline => {
                    classification.all_block = false;

                    // We need the "complex" tree fixing when an inline contains a block
                    if child.is_or_contains_block() {
                        classification.all_inline = false;
                    } else {
                        classification.has_inline_level = true;
                    }
                }
            }
        }
    }
}

/// pyro: make the `::before` and `::after` of the container's `display: contents` children (and
/// theirs, through nested ones), whose boxes are the container's.
fn flush_contents_pseudos(doc: &mut BaseDocument, container_node_id: NodeId) {
    doc.iter_children_mut(container_node_id, |child_id, doc| {
        if doc.nodes[child_id].display_style().is_some_and(|display| display.inside() == DisplayInside::Contents) {
            flush_pseudo_elements(doc, child_id);
            crate::util::ensure_stack(|| flush_contents_pseudos(doc, child_id));
        }
    });
}

pub(crate) fn collect_layout_children(
    doc: &mut BaseDocument,
    container_node_id: NodeId,
    out: &mut LayoutChildren,
) {
    collect_layout_children_with_wrap(doc, container_node_id, out, None);
    place_inside_marker(doc, container_node_id, out);
    place_rendered_legend(doc, container_node_id, out);
    // pyro: Chromium lays out element `::scroll-marker`s before `::column::scroll-marker`s in
    // `::scroll-marker-group` (WPT css-overflow `targeted-column-scroll-marker-selection-003`, `-004`),
    // while `nodes[group].children` keeps columns first for counter evaluation.
    if doc.nodes[container_node_id]
        .scroll_pseudo()
        .is_some_and(|(pe, _)| pe == style::selector_parser::PseudoElement::ScrollMarkerGroup)
    {
        let (col_markers, mut elem_markers): (Vec<NodeId>, Vec<NodeId>) = out
            .children
            .iter()
            .copied()
            .partition(|&id| {
                doc.nodes[id]
                    .scroll_pseudo()
                    .and_then(|(_, origin)| doc.nodes.get(origin)?.scroll_pseudo())
                    .is_some_and(|(pe, _)| pe == style::selector_parser::PseudoElement::Column)
            });
        elem_markers.extend(col_markers);
        out.children = elem_markers.into();
    }
    // pyro: table parts among a block container's children are wrapped in anonymous tables
    // (CSS 2.1 §17.2.1, `table_fixup`). A table fixes up its own children; an inline root's
    // layout children are its atomic inlines.
    let node = &doc.nodes[container_node_id];
    let is_table = node.display_style().is_some_and(|display| display.inside() == DisplayInside::Table);
    if !is_table && !node.flags.is_inline_root() {
        let LayoutChildren { children, anonymous_blocks, .. } = out;
        super::table_fixup::wrap_misparented_table_parts(doc, container_node_id, children, anonymous_blocks);
    }
}

/// pyro: `display: run-in` (CSS 2.1 § 9.2.3) among the children of the block container
/// `container`: a run-in box that contains no block box and is followed by a block box (floats,
/// absolutely positioned boxes and boxes not generated in between) runs in: it becomes the first
/// inline box of that block (`run_in_into`), with an `inline` style and no box of its own here
/// (`NodeFlags::RUNS_IN`). Any other run-in box is the block box its style says.
fn resolve_run_ins(doc: &mut BaseDocument, container: NodeId) {
    use style::values::specified::box_::Display as StyloDisplay;
    if !doc.has_run_in_styles && doc.run_in_targets.is_empty() {
        return;
    }
    // (An anonymous block holds other boxes' children: the run-in it may hold is decided by its
    // own parent.)
    if doc.nodes[container].is_anonymous() {
        return;
    }
    let children: Vec<NodeId> = doc.nodes[container].children.to_vec();
    for (index, &id) in children.iter().enumerate() {
        let node = &doc.nodes[id];
        let Some(style) = node.primary_styles() else { continue };
        let box_style = style.get_box();
        let original = box_style.original_display;
        let display = box_style.display;
        let was = node.flags.contains(NodeFlags::RUNS_IN);
        // (No longer a run-in at all, or blockified: it runs into nothing, and the block it ran
        // into lets it go.)
        let candidate = original.is_run_in() && (display.is_run_in() || was);
        let target = (candidate
            && !box_style.float.is_floating()
            && !crate::node::style_is_out_of_flow(&style)
            && !contains_block_box(doc, id))
        .then(|| run_in_target(doc, &children[index + 1..]))
        .flatten();
        let runs = target.is_some();
        drop(style);
        let old_target = doc.run_in_targets.iter().find(|&(_, &run_in)| run_in == id).map(|(&target, _)| target);
        if runs != was {
            doc.nodes[id].flags.set(NodeFlags::RUNS_IN, runs);
        }
        doc.run_in_targets.retain(|_, run_in| *run_in != id);
        if let Some(target) = target {
            doc.run_in_targets.insert(target, id);
        }
        // The blocks it leaves or joins build their boxes again (their content changed).
        if old_target != target {
            for block in old_target.into_iter().chain(target) {
                if doc.nodes.get(block).is_some() {
                    doc.nodes[block].insert_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                    doc.nodes[block].mark_damaged();
                }
            }
        }
        if !candidate {
            continue;
        }
        let wanted = if runs { StyloDisplay::Inline } else { original };
        let current = doc.nodes[id].primary_styles().map(|style| style.get_box().display);
        if current != Some(wanted) {
            let node = &mut doc.nodes[id];
            if let Some(mut data) = node.stylo_element_data_mut().get_mut()
                && let Some(primary) = data.styles.primary.as_mut()
            {
                let mut values = (**primary).clone();
                values.mutate_box().set_adjusted_display(wanted, false);
                *primary = style::servo_arc::Arc::new(values);
            }
            node.update_layout_styles();
        }
    }
}

/// pyro: whether the element `id` holds a block box (in flow; a run-in counts), among its
/// children or in its inline (and `display: contents`) children.
fn contains_block_box(doc: &BaseDocument, id: NodeId) -> bool {
    let node = &doc.nodes[id];
    node.children.iter().copied().chain(node.before()).chain(node.after()).any(|child| {
        let Some(style) = doc.nodes[child].primary_styles() else { return false };
        let display = style.get_box().display;
        if style.get_box().float.is_floating() || crate::node::style_is_out_of_flow(&style) {
            return false;
        }
        if display.outside() == DisplayOutside::Block {
            return true;
        }
        let inline = display.is_inline_flow() || display.is_contents();
        drop(style);
        inline && contains_block_box(doc, child)
    })
}

/// pyro: the block box a run-in box followed by the siblings `after` runs into, if any: the first
/// of them that generates an in-flow box, when that is a block container (`block`, `list-item`)
/// that is not a run-in itself (floats, absolutely positioned boxes, comments, white space and
/// `display: none` are passed over).
fn run_in_target(doc: &BaseDocument, after: &[NodeId]) -> Option<NodeId> {
    for &id in after {
        let node = &doc.nodes[id];
        match node.data.kind() {
            NodeKind::Comment => continue,
            // (Preserved white space is text: WPT css-display `run-in-basic-014`.)
            NodeKind::Text if node.is_collapsible_whitespace_node() => continue,
            NodeKind::Element => {}
            _ => return None,
        }
        let style = node.primary_styles()?;
        let box_style = style.get_box();
        let display = box_style.display;
        if display.inside() == DisplayInside::None
            || box_style.float.is_floating()
            || crate::node::style_is_out_of_flow(&style)
        {
            continue;
        }
        let block = display.outside() == DisplayOutside::Block
            && display.inside() == DisplayInside::Flow
            && !display.is_run_in()
            && !box_style.original_display.is_run_in()
            // (Nor a block that starts with a run-in of its own: CSS Display 3 § 2.6.)
            && !starts_with_run_in(doc, id);
        return block.then_some(id);
    }
    None
}

/// pyro: whether the first box the element `id` generates in flow among its children is a
/// run-in box that runs in (floats, absolutely positioned boxes, comments, collapsible white space and boxes
/// not generated passed over).
fn starts_with_run_in(doc: &BaseDocument, id: NodeId) -> bool {
    let children = &doc.nodes[id].children;
    for (index, &child) in children.iter().enumerate() {
        let node = &doc.nodes[child];
        match node.data.kind() {
            NodeKind::Comment => continue,
            NodeKind::Text if node.is_collapsible_whitespace_node() => continue,
            NodeKind::Element => {}
            _ => return false,
        }
        let Some(style) = node.primary_styles() else { return false };
        let box_style = style.get_box();
        if box_style.display.inside() == DisplayInside::None
            || box_style.float.is_floating()
            || crate::node::style_is_out_of_flow(&style)
        {
            continue;
        }
        // (A run-in that runs in itself; one that becomes a block is the block's first box like
        // any other: WPT css-display `run-in-basic-005`.)
        return box_style.original_display.is_run_in()
            && box_style.display.is_run_in()
            && !contains_block_box(doc, child)
            && run_in_target(doc, &children[index + 1..]).is_some();
    }
    false
}

/// pyro: the run-in box that runs into the block `target` (`resolve_run_ins`), if one does.
fn run_in_into(doc: &BaseDocument, target: NodeId) -> Option<NodeId> {
    if doc.nodes[target].is_anonymous() {
        return None;
    }
    let run_in = *doc.run_in_targets.get(&target)?;
    let node = doc.nodes.get(run_in)?;
    let parent = node.parent?;
    if !node.flags.contains(NodeFlags::RUNS_IN) || doc.nodes[target].parent != Some(parent) {
        return None;
    }
    let siblings = &doc.nodes[parent].children;
    let from = siblings.iter().position(|&id| id == run_in)?;
    (run_in_target(doc, &siblings[from + 1..]) == Some(target)).then_some(run_in)
}

/// pyro: a fieldset's rendered legend is laid out first, before content that precedes it (the
/// text of a `display: contents` legend before it, say). As in Chromium, that is its first child
/// box that is a `legend` (looking through `display: contents`), unless that is floated or
/// absolutely positioned (HTML § 15.3.13). WPT css-display
/// `display-contents-dynamic-fieldset-legend-001`.
fn place_rendered_legend(doc: &mut BaseDocument, container: NodeId, out: &mut LayoutChildren) {
    let node = &doc.nodes[container];
    if !node.is_fieldset() || node.flags.is_inline_root() {
        return;
    }
    let Some(index) = out.children.iter().position(|&id| {
        let child = &doc.nodes[id];
        child.data.downcast_element().is_some_and(|el| el.name.local == local_name!("legend"))
            && child.primary_styles().is_some_and(|style| {
                // (A `display: none` legend generates no box: the next one is rendered; WPT
                // container-queries `fieldset-legend-change`.)
                !style.get_box().float.is_floating()
                    && !crate::node::style_is_out_of_flow(&style)
                    && !style.get_box().display.is_none()
            })
    }) else {
        return;
    };
    if index > 0 {
        let id = out.children.remove(index);
        out.children.insert(0, id);
        // pyro: the legend is outside the fieldset's anonymous content box, so the inline content
        // on either side of it is one run (a `::before` and the text after the legend share a
        // line): the anonymous blocks it separated become one (WPT `fieldset-generated-content`).
        let before = out.children[index];
        if let Some(&after) = out.children.get(index + 1) {
            if out.anonymous_blocks.contains(&before) && out.anonymous_blocks.contains(&after) {
                let moved = std::mem::take(&mut doc.nodes[after].children);
                doc.nodes[before].children.extend(moved);
                out.children.remove(index + 1);
                out.anonymous_blocks.retain(|&block| block != after);
                if out.anonymous_block_id == Some(after) {
                    out.anonymous_block_id = Some(before);
                }
                doc.remove_node_from_tree(after);
            }
        }
    }
}

/// pyro: the inside marker of a list item that is no inline root of its own (it holds blocks) goes
/// on the first line of its first box (CSS Lists 3, Chromium): an anonymous block of its first
/// inline content takes it, else (a block first) the marker is an anonymous block's line before it.
fn place_inside_marker(doc: &mut BaseDocument, item: NodeId, out: &mut LayoutChildren) {
    use crate::node::ListItemLayoutPosition;
    let node = &doc.nodes[item];
    if node.flags.is_inline_root() || node.is_anonymous() || node.is_split_inline() {
        return;
    }
    let Some(marker) = node
        .element_data()
        .and_then(|element| element.list_item_data())
        .filter(|data| matches!(data.position, ListItemLayoutPosition::Inside))
        .cloned()
    else {
        return;
    };
    // (An empty item's inside symbol marker stays unpainted, as below.)
    if out.children.is_empty() {
        return;
    }
    let block = match out.children.first() {
        Some(&first) if out.anonymous_blocks.contains(&first) => first,
        _ => {
            out.create_anonymous_block(item, doc);
            let block = out.children.pop().unwrap();
            out.children.insert(0, block);
            out.anonymous_block_id = None;
            block
        }
    };
    if let Some(element) = doc.nodes[block].element_data_mut() {
        element.set_list_item_data(Some(Box::new(marker)));
    }
}

/// HTML display size of a `<select>`: `size` attribute when > 0, else 4 if `multiple`, else 1.
pub fn select_is_listbox(el: &crate::node::ElementData) -> bool {
    let multiple = el.attr(local_name!("multiple")).is_some();
    let size = el
        .attr(local_name!("size"))
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(if multiple { 4 } else { 1 });
    size > 1
}

fn is_base_select_appearance(style: &style::properties::ComputedValues) -> bool {
    use style::computed_values::appearance::T as Appearance;
    matches!(*style.get_box().get_appearance(), Appearance::BaseSelect | Appearance::Base)
}

/// pyro: whether `node` is a `<select>` of base appearance (`appearance: base-select` or `base`),
/// either a drop-down or a listbox.
pub fn is_base_select(node: &crate::node::Node) -> bool {
    node.element_data().is_some_and(|el| el.name.local == local_name!("select"))
        && node.primary_styles().is_some_and(|s| is_base_select_appearance(&s))
}

/// pyro: whether `node` is a drop-down `<select>` of base appearance (`appearance: base-select` or
/// `base`): its button box is laid out as a normal CSS container (typically `inline-flex`) holding
/// its custom invoker `<button>` or default selected-option label plus `::picker-icon`.
pub fn is_base_select_dropdown(node: &crate::node::Node) -> bool {
    node.element_data().is_some_and(|el| {
        el.name.local == local_name!("select") && !select_is_listbox(el)
    }) && node.primary_styles().is_some_and(|s| is_base_select_appearance(&s))
}

/// pyro: the custom invoker `<button>` child of a `base-select` drop-down, if any:
/// the first element child when that child is an HTML `<button>`.
pub(crate) fn base_select_invoker_button_node(node: &crate::node::Node) -> Option<NodeId> {
    node.children
        .iter()
        .copied()
        .find(|&c| node.with(c).data.downcast_element().is_some())
        .filter(|&c| {
            node.with(c)
                .data
                .downcast_element()
                .is_some_and(|e| e.name.local == local_name!("button"))
        })
}

pub(crate) fn base_select_invoker_button(doc: &BaseDocument, select_id: NodeId) -> Option<NodeId> {
    base_select_invoker_button_node(&doc.nodes[select_id])
}

/// pyro: whether `node` is a drop-down select of base appearance (`appearance: base-select`,
/// a customizable select) whose picker is open (`:open`, from pyro-dom's state tokens): its
/// options, groups and separators have boxes, laid out inside its `::picker(select)` popover.
pub fn is_open_base_select(node: &crate::node::Node) -> bool {
    is_base_select_dropdown(node)
        && node
            .element_data()
            .is_some_and(|el| el.element_state.contains(style_dom::ElementState::OPEN))
}

/// pyro: whether `node` is the `::picker(select)` popover pseudo-element of its parent `<select>`.
pub fn is_base_select_picker(node: &crate::node::Node) -> bool {
    node.parent
        .is_some_and(|p| node.with(p).picker() == Some(node.id))
}

fn collect_layout_children_with_wrap(
    doc: &mut BaseDocument,
    container_node_id: NodeId,
    out: &mut LayoutChildren,
    wrap: Option<WrapContext>,
) {
    // Record the `display` the box is being constructed with
    if let Some(display) = doc.nodes[container_node_id].display_style() {
        *doc.nodes[container_node_id].display_constructed_as_mut() = display;
    }

    // pyro: a table built as another box now: its row groups and rows were parts of the
    // table, never boxes of their own, and are built as boxes now.
    let was_table = doc.nodes[container_node_id].flags.is_table_root();
    if was_table
        && doc.nodes[container_node_id]
            .display_style()
            .is_some_and(|display| display.inside() != DisplayInside::Table)
    {
        super::table::damage_former_table_parts(doc, container_node_id);
    }

    // Reset construction flags
    // TODO: make incremental and only remove this if the element is no longer an inline root
    doc.nodes[container_node_id]
        .flags
        .reset_construction_flags();
    // An inline root built again reuses its layout: the build keeps the lines its last break
    // produced over the text that did not change (`build_into_keeping_lines`).
    let previous_inline_layout = doc.nodes[container_node_id]
        .element_data_mut()
        .and_then(|element_data| element_data.take_inline_layout());

    flush_pseudo_elements(doc, container_node_id);
    flush_child_interest_buttons(doc, container_node_id);

    // pyro: `content-visibility: hidden` skips the element's contents: no boxes are built for them,
    // so they are neither laid out nor painted (CSS Contain 2 § 4.1; Stylo adds the size
    // containment). Form controls build their own contents and keep them; an element containment
    // does not apply to (an inline box, `display: contents`) is not affected. A geometry query
    // forces them to be built until the next frame (`NodeFlags::CV_HIDDEN_FORCED`).
    let skips_contents = doc.nodes[container_node_id].data.downcast_element().is_some_and(|el| {
        !matches!(el.name.local.as_ref(), "input" | "textarea" | "select")
    }) && doc.nodes[container_node_id].display_style().is_some_and(|display| {
        // pyro: nor a table or an internal table box, to which size containment does not apply
        // (CSS Contain 2 § 3.1; WPT css-contain `content-visibility-094`).
        !display.is_contents()
            && !display.is_none()
            && !(display.outside() == style::values::specified::box_::DisplayOutside::Inline
                && display.inside() == DisplayInside::Flow)
            && display.inside() != DisplayInside::Table
            && display.outside() != style::values::specified::box_::DisplayOutside::InternalTable
    }) && (doc.nodes[container_node_id].flags.contains(crate::node::NodeFlags::CV_SKIPPED)
        || (!doc.nodes[container_node_id].flags.contains(crate::node::NodeFlags::CV_HIDDEN_FORCED)
            && doc.nodes[container_node_id].primary_styles().is_some_and(|style| {
                style.get_box().slow_clone_content_visibility() == style::values::specified::box_::ContentVisibility::Hidden
            })));
    if skips_contents {
        return;
    }

    // pyro: MathML `<mspace>` and non-rendered SVG containers never lay out their children.
    if doc.nodes[container_node_id].element_data().is_some_and(|e| {
        (e.name.ns == markup5ever::ns!(mathml) && &*e.name.local == "mspace")
            || (e.name.ns == markup5ever::ns!(svg)
                && matches!(
                    &*e.name.local,
                    "defs"
                        | "symbol"
                        | "pattern"
                        | "clipPath"
                        | "mask"
                        | "marker"
                        | "linearGradient"
                        | "radialGradient"
                        | "filter"
                ))
    }) {
        return;
    }

    // pyro: a MathML element with a layout algorithm of its own (an ordinary fraction, a row, ...)
    // has its element children as its layout children (`layout::math`).
    if super::math::construct_math(doc, container_node_id, &mut out.children) {
        return;
    }

    if super::multicol::has_multicol_content_box(&doc.nodes[container_node_id]) {
        out.create_anonymous_block(container_node_id, doc);
        let wrapper = out.anonymous_block_id.take().unwrap();
        let mut children = ThinVec::new();
        push_children_and_pseudos(&mut children, &doc.nodes[container_node_id]);
        doc.nodes[wrapper].children = children;
        let mut values = (**doc.nodes[wrapper].primary_styles().unwrap()).clone();
        values.mutate_box().set_adjusted_display(Display::Block, false);
        {
            let host = doc.nodes[container_node_id].primary_styles().unwrap();
            *values.mutate_column() = host.get_column().clone();
            let position = values.mutate_position();
            position.column_gap = host.get_position().column_gap.clone();
            position.row_gap = host.get_position().row_gap.clone();
            let available = style::values::computed::MaxSize::LengthPercentage(style::values::generics::NonNegative(
                style::values::computed::LengthPercentage::hundred_percent(),
            ));
            if host.writing_mode.is_vertical() {
                position.max_width = available;
            } else {
                position.max_height = available;
            }
        }
        doc.nodes[wrapper].stylo_element_data_mut().get_mut().unwrap().styles.primary = Some(style::servo_arc::Arc::new(values));
        doc.nodes[wrapper].update_layout_styles();
        return;
    }

    // pyro: a select that was a drop-down had its options'
    // construct damage cleared (below); as a list box they must build their
    // boxes again.
    let listbox_select = doc.nodes[container_node_id].data.downcast_element().is_some_and(|el| {
        el.name.local == local_name!("select") && select_is_listbox(el)
    }) || (is_base_select_dropdown(&doc.nodes[container_node_id])
        && doc.nodes[container_node_id].picker().is_some());
    if listbox_select {
        if let Some(el) = doc.nodes[container_node_id].element_data_mut() {
            el.clear_select_label_layout();
        }
        doc.iter_subtree_mut(container_node_id, |id: NodeId, doc: &mut BaseDocument| {
            if id != container_node_id {
                doc.nodes[id].insert_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
            }
        });
    }

    if is_base_select_dropdown(&doc.nodes[container_node_id]) && doc.nodes[container_node_id].picker().is_none() {
        if let Some(el) = doc.nodes[container_node_id].element_data_mut() {
            el.clear_select_label_layout();
        }
        // pyro: a closed `base-select` drop-down lays out its button box through the normal
        // CSS display path below (`Flex`/`Grid`/`Flow`), using only its invoker button
        // (or `select_label`) and `::picker-icon` / `::before` / `::after`. Clear construction
        // damage on its non-button children.
        let invoker = base_select_invoker_button(doc, container_node_id);
        let children: Vec<NodeId> = doc.nodes[container_node_id].children.iter().copied().collect();
        for child in children {
            if Some(child) != invoker {
                doc.iter_subtree_mut(child, |id: NodeId, doc: &mut BaseDocument| {
                    doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                });
            }
        }
    }

    if is_base_meter(&doc.nodes[container_node_id]) {
        let children: Vec<NodeId> = doc.nodes[container_node_id].children.iter().copied().collect();
        for child in children {
            doc.iter_subtree_mut(child, |id: NodeId, doc: &mut BaseDocument| {
                doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
            });
        }
    }

    let mut fallthrough_input = false;
    if let Some(el) = doc.nodes[container_node_id].data.downcast_element() {
        // Handle text inputs
        let tag_name = el.name.local.as_ref();
        if matches!(tag_name, "input" | "textarea") {
            let type_attr = input_type_keyword(
                doc.nodes[container_node_id].data.downcast_element().and_then(|el| el.attr(local_name!("type"))),
            );
            if tag_name == "textarea" {
                create_text_editor(doc, container_node_id, true);
                return;
            } else if matches!(
                type_attr,
                None | Some(
                    "text" | "password" | "email" | "number" | "search" | "tel" | "url" | "time" | "date"
                        | "month" | "week" | "datetime-local"
                )
            ) {
                create_text_editor(doc, container_node_id, false);
                return;
            } else if matches!(type_attr, Some("checkbox" | "radio")) {
                create_checkbox_input(doc, container_node_id);
                // pyro: with `appearance: none`, checkbox/radio inputs are non-replaced and lay out
                // both pseudo-elements and light-DOM children (`pseudo-replaced-elements.html`).
                // With `appearance: base`, they render `::before`, `::checkmark`, and `::after`.
                let node = &doc.nodes[container_node_id];
                let appearance = node.primary_styles().map(|s| *s.get_box().get_appearance());
                if appearance == Some(style::computed_values::appearance::T::None) {
                    fallthrough_input = true;
                } else {
                    if appearance == Some(style::computed_values::appearance::T::Base) {
                        if let Some(before) = node.before() {
                            out.children.push(before);
                        }
                        if let Some(checkmark) = node.checkmark() {
                            out.children.push(checkmark);
                        }
                        if let Some(after) = node.after() {
                            out.children.push(after);
                        }
                    }
                    return;
                }
            }
        }
        let el = if fallthrough_input {
            doc.nodes[container_node_id].data.downcast_element().unwrap()
        } else if let Some(el) = doc.nodes[container_node_id].data.downcast_element() {
            el
        } else {
            return;
        };
        let tag_name = el.name.local.as_ref();

        // pyro: a non-drawable `<canvas>` is a replaced element; its fallback children
        // generate no boxes regardless of the canvas's `display` (e.g. `display: table`;
        // WPT html/rendering `canvas-fallback.html`).
        if tag_name == "canvas" && !el.is_drawable_canvas() {
            doc.iter_subtree_mut(container_node_id, |id: NodeId, doc: &mut BaseDocument| {
                if id != container_node_id {
                    doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                }
            });
            return;
        }

        // pyro: a drop-down select is an atomic box sized from its
        // options (layout/mod.rs); as in Chromium's menu list, its children
        // generate no boxes (their computed `display` stays `block`). A list
        // box (`multiple`, or `size` above 1) lays its options out.
        if tag_name == "select" && !is_base_select(&doc.nodes[container_node_id]) {
            let listbox = select_is_listbox(el);
            if !listbox {
                doc.iter_subtree_mut(container_node_id, |id: NodeId, doc: &mut BaseDocument| {
                    doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                });
                return;
            }
            let mut stack: Vec<NodeId> = doc.nodes[container_node_id].children.iter().rev().copied().collect();
            while let Some(child) = stack.pop() {
                let is_oof = doc.nodes[child].primary_styles().is_some_and(|s| {
                    matches!(
                        s.clone_position(),
                        style::computed_values::position::T::Absolute | style::computed_values::position::T::Fixed
                    )
                });
                let keep = doc.nodes[child].data.downcast_element().is_some_and(|el| {
                    matches!(el.name.local, local_name!("option") | local_name!("optgroup") | local_name!("hr"))
                        || is_oof
                });
                let display = doc.nodes[child].display_style();
                if keep && display.is_some_and(|d| d.is_contents()) {
                    doc.nodes[child].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                    stack.extend(doc.nodes[child].children.iter().rev().copied());
                } else if keep && !display.is_some_and(|d| d.is_none()) {
                    out.children.push(child);
                } else if !display.is_some_and(|d| d.is_none())
                    && doc.nodes[child]
                        .data
                        .downcast_element()
                        .is_some_and(|el| el.name.local != local_name!("select"))
                {
                    // Wrapper elements inside a listbox `<select>` (e.g. `<div><option>`) do not
                    // generate their own box, but their `<option>`/`<optgroup>`/`<hr>` and
                    // out-of-flow descendants still render inside the listbox.
                    doc.nodes[child].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                    stack.extend(doc.nodes[child].children.iter().rev().copied());
                } else {
                    doc.iter_subtree_mut(child, |id: NodeId, doc: &mut BaseDocument| {
                        doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
                    });
                }
            }
            return;
        }

        // pyro: a `<canvas>` (unless HTML-in-Canvas `content=drawable`), an `<object>` showing an
        // image or a document (`replaced::is_image_object`, `is_document_object`), and an element
        // replaced by `content` (`util::content_replaces`) are replaced content: their fallback
        // children generate no boxes (also while an image loads or when it fails: WPT css-content
        // `element-replacement-alt`, html/canvas compositing grids).
        if (el.name.local == local_name!("canvas") && !el.is_drawable_canvas())
            || crate::layout::replaced::is_image_object(el)
            || crate::layout::replaced::is_document_object(el)
            || (!doc.nodes[container_node_id].is_anonymous()
                && doc.nodes[container_node_id].primary_styles().is_some_and(|style| crate::util::content_replaces(&style)))
        {
            doc.iter_subtree_mut(container_node_id, |id: NodeId, doc: &mut BaseDocument| {
                doc.nodes[id].remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
            });
            return;
        }

        #[cfg(feature = "svg")]
        if matches!(tag_name, "svg") {
            // pyro: noting whether the source depends on the root's laid-out size
            // (`SvgImageData::viewport_dependent`)
            let (source, viewport_dependent) = doc.get_node(container_node_id).unwrap().svg_source_for_viewport(None, Some(&doc.stylist));
            doc.viewport_svgs.borrow_mut().remove(&container_node_id);
            doc.unfiltered_svgs.borrow_mut().remove(&container_node_id);
            let outer_html = doc.with_svg_sprites(source);
            // pyro: with the resources it references in the page's other `<svg>`s.
            let outer_html = doc.with_root_svg_view(container_node_id, doc.with_cross_svg_references(outer_html));

            // Remove contruction damage from subtree
            // pyro: but for the content of its `<foreignObject>`s, which are boxes of their own:
            // each is a root, built by `resolve_layout_children` after the `<svg>`
            // (`BaseDocument::svg_foreign_objects`).
            let foreign_objects = svg_foreign_objects(doc, container_node_id);
            clear_svg_construct_damage(doc, container_node_id);
            for &fo in &foreign_objects {
                doc.nodes[fo].insert_damage(CONSTRUCT_BOX);
            }
            if foreign_objects.is_empty() {
                doc.svg_foreign_objects.remove(&container_node_id);
            } else {
                doc.svg_foreign_objects.insert(container_node_id, foreign_objects);
            }

            match crate::util::parse_svg_resources(outer_html.as_bytes(), Some(&doc.svg_images), &doc.raster_budget) {
                Ok(mut svg) => {
                    // pyro: without a `viewBox` its content is laid out in its CSS box
                    // (`SvgImageData::sized`, at paint).
                    if svg.intrinsic_dimensions.view_box.is_none() {
                        svg.inline_source = crate::util::SvgSource::copy(&outer_html, &doc.raster_budget);
                    }
                    svg.viewport_dependent = viewport_dependent;
                    doc.get_node_mut(container_node_id)
                        .unwrap()
                        .element_data_mut()
                        .unwrap()
                        .special_data =
                        SpecialElementData::Image(Box::new(crate::node::ImageData::Svg(svg)));
                }
                Err(err) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        node_id = ?container_node_id,
                        html = outer_html,
                        error = ?err,
                        "SVG parse failed",
                    );
                    #[cfg(not(feature = "tracing"))]
                    let _ = err;
                }
            };
            return;
        }

        //Only ol tags have start and reversed attributes
        let (mut index, reversed) = if tag_name == "ol" {
            (
                el.attr_parsed(local_name!("start"))
                    .map(|start: usize| start - 1)
                    .unwrap_or(0),
                el.has_attr(local_name!("reversed")),
            )
        } else {
            (0, false)
        };
        // pyro: the items of a `display: contents` element flattened into its parent's boxes
        // (`wrap`) are numbered by the parent's list (`collect_list_item_children`), unless it
        // is a list itself.
        if wrap.is_none() || super::list::list_numbering(doc, container_node_id).is_some() {
            collect_list_item_children(doc, &mut index, reversed, container_node_id);
        }
    }

    // pyro: a list item's inside marker (text, a symbol or an image) is inline content of its
    // own: an item without any other has a line with the marker (WPT css-pseudo
    // `marker-word-break`), and so has the anonymous block an item of blocks puts its marker in
    // (`place_inside_marker`). An item with an outside marker and no in-flow content has the line
    // the marker sits on (Chromium: the marker's box sets the item's height and baseline), a line
    // of the item's strut (`inline::build`).
    let inside_marker = doc.nodes[container_node_id]
        .element_data()
        .and_then(|element| element.list_item_data())
        .is_some_and(|item| match item.position {
            crate::node::ListItemLayoutPosition::Inside => {
                matches!(
                    item.marker,
                    crate::node::Marker::String(_) | crate::node::Marker::Image { .. } | crate::node::Marker::Char(_)
                ) || doc.nodes[container_node_id].is_anonymous()
            }
            crate::node::ListItemLayoutPosition::Outside(_) => true,
        });

    // pyro: an `<option>` inside a `<select>` with a non-empty null-namespace `label` attribute
    // renders that label instead of its child text (HTML § 15.5.4 / § 4.10.10).
    let option_label = has_select_ancestor(doc, container_node_id)
        && doc.nodes[container_node_id]
            .element_data()
            .is_some_and(|el| {
                el.name.ns == ns!(html)
                    && el.name.local == local_name!("option")
                    && el.attrs().iter().any(|a| {
                        a.name.ns == ns!() && a.name.local == local_name!("label") && !a.value.is_empty()
                    })
            });

    // Skip further construction if the node has no children or psuedo-children
    {
        let node = &doc.nodes[container_node_id];
        if node.children.is_empty()
            && node.before().is_none()
            && node.after().is_none()
            && node.checkmark().is_none()
            && node.select_label().is_none()
            && node.picker().is_none()
            && node.picker_icon().is_none()
            && node.slider_track().is_none()
            && node.slider_fill().is_none()
            && !is_base_select_picker(node)
            && !inside_marker
            && !option_label
            // pyro: a block a run-in runs into has it (`resolve_run_ins`).
            && run_in_into(doc, container_node_id).is_none()
        {
            return;
        }
    }

    let container_display = doc.nodes[container_node_id].display_style().unwrap_or(
        match doc.nodes[container_node_id].data.kind() {
            NodeKind::AnonymousBlock => Display::Block,
            _ => Display::Inline,
        },
    );

    match container_display.inside() {
        DisplayInside::None => {}
        DisplayInside::Contents => {
            doc.nodes[container_node_id]
                .remove_damage(CONSTRUCT_BOX | CONSTRUCT_DESCENDENT | CONSTRUCT_FC);
            // display:contents is transparent for box generation: hoist the
            // children THEMSELVES (not their layout children) into the
            // parent, recursing only through nested contents nodes.
            push_hoisted_children_and_pseudos(doc, container_node_id, out, wrap);
        }
        DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes | DisplayInside::Layout => {
            // ::before/::after pseudos must be checked too: a pseudo with
            // display:contents hoists its text content into the container.
            let container = &doc.nodes[container_node_id];
            let has_text_node_or_contents = if is_base_select_dropdown(container) {
                base_select_invoker_button_node(container)
                    .into_iter()
                    .chain(container.select_label())
                    .chain(container.before())
                    .chain(container.after())
                    .chain(container.picker_icon())
                    .map(|child_id| &doc.nodes[child_id])
                    .any(|child| {
                        let display = child.display_style().unwrap_or(Display::inline());
                        let node_kind = child.data.kind();
                        display.inside() == DisplayInside::Contents
                            || node_kind == NodeKind::Text
                            || child.is_line_break()
                    })
            } else if is_base_select_picker(container) {
                let select_id = container.parent.unwrap();
                let select_node = &doc.nodes[select_id];
                let invoker = base_select_invoker_button_node(select_node);
                select_node
                    .children
                    .iter()
                    .copied()
                    .filter(|&c| Some(c) != invoker)
                    .chain(container.before())
                    .chain(container.after())
                    .map(|child_id| &doc.nodes[child_id])
                    .any(|child| {
                        let display = child.display_style().unwrap_or(Display::inline());
                        let node_kind = child.data.kind();
                        display.inside() == DisplayInside::Contents
                            || node_kind == NodeKind::Text
                            || child.is_line_break()
                    })
            } else if is_base_meter(container) || container.slider_fill().is_some() {
                container
                    .slider_track()
                    .into_iter()
                    .chain(container.slider_fill())
                    .chain(container.before())
                    .chain(container.after())
                    .map(|child_id| &doc.nodes[child_id])
                    .any(|child| {
                        let display = child.display_style().unwrap_or(Display::inline());
                        let node_kind = child.data.kind();
                        display.inside() == DisplayInside::Contents
                            || node_kind == NodeKind::Text
                            || child.is_line_break()
                    })
            } else {
                container
                    .children
                    .iter()
                    .copied()
                    .flat_map(|c| std::iter::once(c).chain(doc.nodes[c].interest_button()))
                    .chain(container.checkmark())
                    .chain(container.before())
                    .chain(container.after())
                    .map(|child_id| &doc.nodes[child_id])
                    .any(|child| {
                        let display = child.display_style().unwrap_or(Display::inline());
                        let node_kind = child.data.kind();
                        display.inside() == DisplayInside::Contents
                            || node_kind == NodeKind::Text
                            || child.is_line_break()
                    })
            };

            if !has_text_node_or_contents {
                push_non_whitespace_children_and_pseudos(
                    &mut out.children,
                    &doc.nodes[container_node_id],
                );
            } else {
                collect_complex_layout_children(
                    doc,
                    container_node_id,
                    out,
                    true,
                    text_item_needs_wrap,
                );
            }

            // Flex/grid items are laid out in order-modified document order.
            if container_display.inside() != DisplayInside::Layout {
                sort_layout_children_by_order(&doc.nodes, &mut out.children);
            }
        }

        DisplayInside::Table => {
            let built = build_table_context(doc, container_node_id);
            #[allow(clippy::arc_with_non_send_sync)]
            let data = SpecialElementData::TableRoot(Arc::new(built.context));
            doc.nodes[container_node_id]
                .flags
                .insert(NodeFlags::IS_TABLE_ROOT);
            doc.nodes[container_node_id]
                .data
                .downcast_element_mut()
                .unwrap()
                .special_data = data;
            // pyro: the table's pseudo-elements are in its rows and cells (`table_fixup`), and
            // the anonymous rows and cells it made are its own.
            out.extend(&built.layout_children, doc);
            out.anonymous_blocks.extend(built.anonymous);
        }

        // Flow, FlowRoot and TableCell, plus internal table displays (row,
        // row group, column, ...) occurring outside of a table. Blitz does
        // not yet generate anonymous table wrapper boxes for the latter, so
        // they are laid out as flow containers, which crucially ensures
        // their text children get wrapped rather than being pushed as bare
        // layout children (text nodes carry no style and cannot be laid out
        // as block/flex/grid items).
        _ => {
            // pyro: the `::before` and `::after` of `display: contents` children are the
            // container's content too: made before they are classified (they were not, on the
            // first build, and an empty contents element's generated text made blocks).
            flush_contents_pseudos(doc, container_node_id);
            // pyro: `display: run-in` (CSS 2.1 § 9.2.3): which of its children run in, and the
            // one that runs into it.
            resolve_run_ins(doc, container_node_id);
            if let Some(run_in) = run_in_into(doc, container_node_id) {
                out.create_anonymous_block(container_node_id, doc);
                doc.nodes[out.anonymous_block_id.unwrap()].children.push(run_in);
                collect_complex_layout_children(doc, container_node_id, out, false, block_item_needs_wrap);
                return;
            }
            let mut classification = FlowClassification::default();
            if option_label {
                classification.all_inline = true;
            } else {
                classify_flow_children(doc, container_node_id, &mut classification);
            }

            // pyro: HTML-in-Canvas: a drawable canvas (or any atomic inline box, e.g. a MathML token)
            // lays out its children inside itself: it is no inline box to split around a block child,
            // nor one whose box is not its own (matches `Node::is_or_contains_block`, which returns
            // `false` for `replaced::is_inline_box`).
            let atomic_inline = doc.nodes[container_node_id].element_data().is_some_and(|element| {
                element.is_drawable_canvas() || super::replaced::is_inline_box(element)
            });
            // pyro: an inline box with block-level content is split around it (CSS 2.1 § 9.2.1.1).
            let split_inline = !atomic_inline
                && doc.nodes[container_node_id]
                .display_style()
                .is_some_and(|display| display.is_inline_flow())
                && !classification.all_inline
                && doc.nodes[container_node_id]
                    .parent
                    .is_some_and(|parent| lays_out_as_block(&doc.nodes[parent]));
            if split_inline {
                doc.nodes[container_node_id].flags.insert(NodeFlags::IS_SPLIT_INLINE);
            }

            // Inline box whose in-flow content is block-level only: it is laid out as block
            // boxes, so paint must not draw its own box over them.
            if !atomic_inline
                && doc.nodes[container_node_id]
                .display_style()
                .is_some_and(|display| display.is_inline_flow())
                && !classification.all_inline
                && !classification.has_inline_level
            {
                doc.nodes[container_node_id]
                    .flags
                    .insert(NodeFlags::IS_INLINE_WITH_ONLY_BLOCK_CHILDREN);
            }

            if classification.all_out_of_flow
                && !inside_marker
                && !option_label
                && !indents_inline_level_abspos(doc, container_node_id)
            {
                // Contents-transparent: a display:contents child may be
                // holding the out-of-flow elements (otherwise the contents
                // node itself would be pushed as a layout box).
                let wrap = Some(WrapContext {
                    container_node_id,
                    needs_wrap: text_item_needs_wrap,
                });
                if doc.first_line_styles {
                    super::first_line::style_node_for(doc, container_node_id);
                }
                return push_hoisted_children_and_pseudos(doc, container_node_id, out, wrap);
            }

            // TODO: fix display:contents
            // pyro: only a box holds an inline layout. The document node has none: a root
            // element that is inline content (a `<br>` appended to a document whose element was
            // removed) is its layout child, as every other root element (the queued inline layout
            // had no element to go to: WPT css/css-text/white-space/
            // pre-line-br-with-whitespace-child-crash.html).
            let holds_inline_layout = doc.nodes[container_node_id].element_data().is_some();
            if classification.all_inline && holds_inline_layout {
                // pyro: an inline root built again for a change to its box alone (a
                // cell's padding or collapsed border, its parent's children) keeps the inline
                // layout its content built: its text, the styles the text is shaped with, its
                // children and the boxes among them are as they were (no `INLINE_CONTENT` on it
                // or below it; read after `flush_pseudo_elements`, which damages the owner of a
                // pseudo-element that came, went or changed its text).
                let content_changed = doc.nodes[container_node_id]
                    .damage()
                    .is_none_or(|damage| damage.contains(INLINE_CONTENT));
                // pyro: table parts in its inline boxes are wrapped in anonymous inline tables made
                // anew (`table_fixup::wrap_inline_table_parts`): a kept layout would name the old ones.
                let made_inline_tables =
                    super::table_fixup::wrap_inline_table_parts(doc, container_node_id, &mut out.anonymous_blocks);
                let content_changed = content_changed || made_inline_tables;
                match previous_inline_layout {
                    Some(layout) if !content_changed => {
                        #[cfg(debug_assertions)]
                        assert_kept_inline_layout_is_current(doc, container_node_id, &layout);
                        doc.nodes[container_node_id].element_data_mut().unwrap().inline_layout_data = Some(layout);
                    }
                    previous => {
                        let layout = previous.unwrap_or_else(|| Box::new(TextLayout::new()));

                        // Queue node for inline layout construction. Deferring construction of inline layouts to a
                        // dedicated phase allows us to multithread the expensive text shaping step.
                        doc.deferred_construction_nodes.push(ConstructionTask {
                            node_id: container_node_id,
                            data: ConstructionTaskData::InlineLayout(layout),
                        });
                    }
                }
                doc.nodes[container_node_id]
                    .flags
                    .insert(NodeFlags::IS_INLINE_ROOT);

                find_inline_layout_embedded_boxes(doc, container_node_id, &mut out.children);
                return;
            }

            // pyro: a split inline holds what is between its first and its last block-level child;
            // its head and tail are inline content of its container's anonymous blocks.
            if split_inline {
                let middle = split_inline_middle(doc, container_node_id);
                collect_complex_layout_children_in(doc, container_node_id, out, false, block_item_needs_wrap, Some(middle));
                return;
            }

            // If the children are either all inline or all block then simply return the regular children
            // as the layout children
            if classification.all_block & !classification.has_contents {
                return push_non_whitespace_children_and_pseudos(
                    &mut out.children,
                    &doc.nodes[container_node_id],
                );
            } else if classification.all_inline & !classification.has_contents {
                return push_children_and_pseudos(&mut out.children, &doc.nodes[container_node_id]);
            }

            collect_complex_layout_children(
                doc,
                container_node_id,
                out,
                false,
                block_item_needs_wrap,
            );
        }
    }
}

/// pyro: the children of a split inline (with its `::before` and `::after`, comments left out) in
/// order, and whether each is in its middle: from its first block-level child (a block, or an
/// inline box that holds one) to its last, with the out-of-flow boxes and collapsible white space
/// right after the last, and right before the first when only white space is before them (a float
/// there floats beside the blocks, and paints as theirs do, as when the split inline was one box;
/// after inline content it stays on that content's line).
fn split_inline_sequence(nodes: &crate::NodeTree, node_id: NodeId) -> Vec<(NodeId, bool)> {
    let node = &nodes[node_id];
    let mut sequence: Vec<(NodeId, bool)> = node
        .before()
        .into_iter()
        .chain(node.children.iter().copied())
        .chain(node.after())
        .filter(|&id| nodes[id].data.kind() != NodeKind::Comment)
        .map(|id| (id, nodes[id].is_or_contains_block()))
        .collect();
    let out_of_flow = |id: NodeId| {
        nodes[id].primary_styles().is_some_and(|style| {
            style.clone_position().is_absolutely_positioned()
                || (!nodes[id].is_br_or_wbr() && style.clone_float().is_floating())
        })
    };
    let whitespace = |id: NodeId| nodes[id].is_collapsible_whitespace_node();
    if let (Some(first), Some(last)) =
        (sequence.iter().position(|&(_, block)| block), sequence.iter().rposition(|&(_, block)| block))
    {
        // The out-of-flow boxes (and the white space among them) right before the first block
        // when nothing else is before them (a float after text stays on the text's line), and
        // right after the last.
        let mut start = first;
        for index in (0..first).rev() {
            let id = sequence[index].0;
            if out_of_flow(id) {
                start = index;
            } else if !whitespace(id) {
                start = first;
                break;
            }
        }
        let mut end = last;
        for index in last + 1..sequence.len() {
            let id = sequence[index].0;
            if out_of_flow(id) {
                end = index;
            } else if !whitespace(id) {
                break;
            }
        }
        for entry in &mut sequence[start..=end] {
            entry.1 = true;
        }
    }
    sequence
}

/// pyro: whether `node_id` is an inline box that holds block-level content, which construction
/// splits (CSS 2.1 § 9.2.1.1) when its container lays out as a block container.
pub(crate) fn is_split_inline(nodes: &crate::NodeTree, node_id: NodeId) -> bool {
    let node = &nodes[node_id];
    node.display_style().is_some_and(|display| display.is_inline_flow())
        && node.is_or_contains_block()
        && node.parent.is_some_and(|parent| lays_out_as_block(&nodes[parent]))
}

/// pyro: whether `node` lays its children out as a block container (a flow, flow-root or table
/// cell box), where an inline box with block-level content is split around it. Elsewhere (a table
/// part outside a table, laid out as a flex row) it stays one box laying them out as a block.
/// Both the container and the split inline's own construction ask it of the split inline's parent
/// in the tree, so that they agree when the container is an anonymous box around it.
fn lays_out_as_block(node: &Node) -> bool {
    match node.display_style() {
        Some(display) => matches!(display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot | DisplayInside::TableCell),
        None => node.is_anonymous(),
    }
}

/// pyro: the indices (into `split_inline_sequence`) of the first and last block-level children
/// of a split inline: what its own box holds.
fn split_inline_middle(doc: &BaseDocument, node_id: NodeId) -> std::ops::RangeInclusive<usize> {
    let sequence = split_inline_sequence(&doc.nodes, node_id);
    let first = sequence.iter().position(|&(_, block)| block).unwrap_or(0);
    let last = sequence.iter().rposition(|&(_, block)| block).unwrap_or(0);
    first..=last
}

/// pyro: the head (`tail: false`) or the tail of the split inline `node_id`: its children before
/// its first block-level child or after its last, in order, with that child when it is a split
/// inline itself, whose head (tail) is part of this one's: after the children for a head, before
/// them for a tail.
pub(crate) fn split_inline_part(nodes: &crate::NodeTree, node_id: NodeId, tail: bool) -> (Vec<NodeId>, Option<NodeId>) {
    let sequence = split_inline_sequence(nodes, node_id);
    let at = if tail {
        sequence.iter().rposition(|&(_, middle)| middle)
    } else {
        sequence.iter().position(|&(_, middle)| middle)
    };
    // A split inline right at the middle's edge has its head (tail) in this one's.
    let nested = at.map(|at| sequence[at].0).filter(|&id| is_split_inline(nodes, id));
    let part = match (at, tail) {
        (Some(at), false) => &sequence[..at],
        (Some(at), true) => &sequence[at + 1..],
        (None, _) => &sequence[..],
    };
    (part.iter().map(|&(id, _)| id).collect(), nested)
}

/// pyro: what a pseudo-element's `content` generates, with counters and quotes evaluated
/// (`layout::counters`): text, and an image per `url()`.
fn pe_content(
    doc: &BaseDocument,
    owner: NodeId,
    idx: usize,
    style: &style::properties::ComputedValues,
) -> Option<Vec<Piece>> {
    match doc.generated_text.get(&owner).and_then(|texts| texts[idx].as_ref()) {
        Some(pieces) => Some(pieces.clone()),
        None => super::counters::plain_content(doc, style, owner),
    }
}

/// pyro: makes a pseudo-element's children what its content generates: a text node per run of
/// text and an `img` box per image, an inline replaced box inheriting from the pseudo-element.
/// Whether they changed.
fn sync_generated_children(
    doc: &mut BaseDocument,
    pe_node_id: NodeId,
    pe_style: &style::servo_arc::Arc<style::properties::ComputedValues>,
    pieces: &[Piece],
) -> bool {
    // pyro: a `content` that is one gradient or `cross-fade()` makes the pseudo-element's box replaced by it.
    let gradient = crate::util::content_gradient(pe_style).is_some();
    let cross_fade = crate::util::content_cross_fade(pe_style).is_some();
    let gradient_changed = doc.nodes[pe_node_id].element_data_mut().is_some_and(|element| {
        let changed = element.content_gradient() != gradient || element.content_cross_fade() != cross_fade;
        element.set_content_gradient(gradient);
        element.set_content_cross_fade(cross_fade);
        changed
    });
    if cross_fade {
        doc.flush_image_layers_from_style(pe_node_id, crate::util::ImageLayerKind::ContentCrossFade);
    }
    if gradient_changed {
        doc.nodes[pe_node_id].clear_layout_cache();
        doc.nodes[pe_node_id].update_layout_styles();
    }
    let same = {
        let children = &doc.nodes[pe_node_id].children;
        children.len() == pieces.len()
            && children.iter().zip(pieces).all(|(&child, piece)| {
                let child = &doc.nodes[child];
                match piece {
                    Piece::Text(text) => child.text_data().is_some_and(|data| data.content == *text),
                    Piece::Image(url, density, options) => child.element_data().is_some_and(|element| {
                        element.name.local == local_name!("img")
                            && element.attr(local_name!("src")) == Some(url.as_str())
                            && element.content_image().is_some_and(|(_, d)| d.to_bits() == *density)
                            && element.content_image_options().is_some_and(|o| *o == *options)
                    }),
                }
            })
    };
    if same {
        return gradient_changed;
    }
    // A single text that changed (a counter's value) is edited in place.
    let single = match (pieces, &doc.nodes[pe_node_id].children[..]) {
        ([Piece::Text(text)], [child]) => Some((text.clone(), *child)),
        _ => None,
    };
    if let Some((text, child)) = single {
        if let Some(data) = doc.nodes[child].text_data_mut() {
            data.content = text;
            doc.bump_text_content_version();
            return true;
        }
    }
    for child in std::mem::take(&mut doc.nodes[pe_node_id].children) {
        doc.remove_node_from_tree(child);
    }
    let in_document = doc.nodes[pe_node_id].flags.contains(NodeFlags::IS_IN_DOCUMENT);
    for piece in pieces {
        let child = match piece {
            Piece::Text(text) => doc.create_text_node(text),
            Piece::Image(url, density, options) => {
                let src = crate::node::Attribute {
                    name: QualName::new(None, ns!(), local_name!("src")),
                    value: url.clone(),
                };
                const IMG: QualName = qual_name!("img", html);
                let child = doc.create_node(NodeData::AnonymousBlock(Box::new(ElementData::new(IMG, vec![src]))));
                let style = style::properties::StyleBuilder::for_inheritance(
                    doc.stylist.device(),
                    Some(&doc.stylist),
                    Some(&**pe_style),
                    None,
                )
                .build();
                let mut element_data = StyloElementData::default();
                element_data.styles.primary = Some(style);
                element_data.set_restyled();
                element_data.damage = ALL_DAMAGE;
                *doc.nodes[child].stylo_element_data_mut().ensure_init_mut() = element_data;
                doc.nodes[child].update_layout_styles();
                if in_document {
                    doc.nodes[child].flags.insert(NodeFlags::IS_IN_DOCUMENT);
                }
                if let Some(element) = doc.nodes[child].element_data_mut() {
                    let rare = element.rare_mut();
                    rare.content_image = Some((url.clone(), f32::from_bits(*density)));
                    rare.content_image_options = options.clone();
                }
                doc.record_image_owner_with_parent(child);
                doc.load_generated_image(child, url, options);
                child
            }
        };
        doc.nodes[child].parent = Some(pe_node_id);
        doc.nodes[pe_node_id].children.push(child);
    }
    true
}

pub(crate) fn flush_pseudo_elements(doc: &mut BaseDocument, node_id: NodeId) {
    // pyro: the box of a scroll marker or a scroll button holds what its `content` generates
    // (with counters, `layout::counters`); it has no `::before` or `::after` of its own.
    if let Some((pseudo, origin)) = doc.nodes[node_id].scroll_pseudo() {
        use style::selector_parser::PseudoElement;
        if pseudo == PseudoElement::ScrollMarker || pseudo.is_scroll_button() {
            if let Some(style) = doc.nodes[node_id].primary_styles().map(|style| style::servo_arc::Arc::clone(&*style)) {
                let pieces = match doc.generated_text.get(&node_id).and_then(|texts| texts[1].as_ref()) {
                    Some(pieces) => Some(pieces.clone()),
                    None => super::counters::plain_content(doc, &style, origin),
                };
                if sync_generated_children(doc, node_id, &style, pieces.as_deref().unwrap_or(&[])) {
                    doc.nodes[node_id].insert_damage(ALL_DAMAGE);
                }
            }
        }
        return;
    }
    let (before_style, after_style, before_node_id, after_node_id) = {
        let node = &doc.nodes[node_id];

        let before_node_id = node.before();
        let after_node_id = node.after();

        // Note: yes these are kinda backwards
        let style_data = node.try_stylo_element_data().and_then(|s| s.get());
        let before_style = style_data
            .as_ref()
            .and_then(|d| d.styles.pseudos.as_array()[1].clone());
        let after_style = style_data
            .as_ref()
            .and_then(|d| d.styles.pseudos.as_array()[0].clone());

        // pyro: `content: normal | none` generates no box (an
        // unset `var()` in `content` computes to `normal`).
        let generates =
            |s: &style::servo_arc::Arc<style::properties::ComputedValues>| !matches!(s.get_counters().content, Content::Normal | Content::None);
            let before_style = before_style.filter(generates);
        let after_style = after_style.filter(generates);

        (before_style, after_style, before_node_id, after_node_id)
    };
    // pyro: an optgroup's label row, as Chromium's
    // `-internal-optgroup-label` box, in the `::before` slot when the
    // optgroup has no `::before` of its own.
    let label = before_style
        .is_none()
        .then(|| optgroup_label(doc, node_id))
        .flatten()
        .or_else(|| file_selector_button(doc, node_id));
    let (before_style, label_text) = match label {
        Some((style, text)) => (Some(style), Some(text)),
        None => (before_style, None),
    };

    // Sync pseudo element
    // TODO: Make incremental
    for (idx, pe_style, pe_node_id) in [
        (1, before_style, before_node_id),
        (0, after_style, after_node_id),
    ] {
        // Delete psuedo element if it exists but shouldn't
        if let (Some(pe_node_id), None) = (pe_node_id, &pe_style) {
            doc.remove_and_drop_pe(pe_node_id);
            let node = &mut doc.nodes[node_id];
            node.set_pe_by_index(idx, None);
            node.insert_damage(ALL_DAMAGE);
        }

        // Create pseudo element if it should exist but doesn't
        if let (None, Some(pe_style)) = (pe_node_id, &pe_style) {
            let new_node_id = doc.create_node(NodeData::AnonymousBlock(Box::new(
                ElementData::new(DUMMY_NAME, Vec::new()),
            )));
            doc.nodes[new_node_id].parent = Some(node_id);
            doc.nodes[new_node_id].layout_parent.set(Some(node_id));
            if doc.nodes[node_id].flags.contains(NodeFlags::IS_IN_DOCUMENT) {
                doc.nodes[new_node_id]
                    .flags
                    .insert(NodeFlags::IS_IN_DOCUMENT);
            }

            let pieces = if idx == 1 && label_text.is_some() {
                label_text.clone().map(|text| vec![Piece::Text(text)])
            } else {
                pe_content(doc, node_id, idx, pe_style)
            };

            doc.note_tracked_style(new_node_id, pe_style);
            doc.nodes[new_node_id].record_out_of_flow(pe_style);
            let mut element_data = StyloElementData::default();
            element_data.styles.primary = Some(pe_style.clone());
            element_data.set_restyled();
            element_data.damage = ALL_DAMAGE;
            *doc.nodes[new_node_id]
                .stylo_element_data_mut()
                .ensure_init_mut() = element_data;
            doc.nodes[new_node_id].update_layout_styles();
            // pyro: damage is set with its flag (`Node::mark_damaged`), which the walks
            // that follow damage rely on to skip a subtree (`Node::has_no_damage_below`).
            doc.nodes[new_node_id].mark_damaged();
            // pyro: the damage walk that registers `anchor-name`s and the anchor-query flags ran
            // before this node existed: refresh them now (as `propagate_damage_flags` would), so the
            // pseudo-element is an anchor and anchored on its first layout.
            doc.refresh_anchor_state(new_node_id);
            sync_generated_children(doc, new_node_id, pe_style, pieces.as_deref().unwrap_or(&[]));

            let node = &mut doc.nodes[node_id];
            node.set_pe_by_index(idx, Some(new_node_id));
            node.insert_damage(ALL_DAMAGE);

            doc.pending_style_image_nodes.push(new_node_id);
        }

        // Else: Update psuedo element
        if let (Some(pe_node_id), Some(pe_style)) = (pe_node_id, pe_style) {
            // Sync the pseudo-element's text node with its `content` style, which
            // may have changed (e.g. `details[open] summary::after { content: ... }`).
            //
            // Note: this deliberately compares the text itself rather than relying on
            // the style-pointer comparison below, as the pseudo-element's style may
            // already have been updated by `sync_pseudo_element_styles` during the
            // style traversal without the text having been updated.
            let pieces = if idx == 1 && label_text.is_some() {
                label_text.clone().map(|text| vec![Piece::Text(text)])
            } else {
                pe_content(doc, node_id, idx, &pe_style)
            };
            if sync_generated_children(doc, pe_node_id, &pe_style, pieces.as_deref().unwrap_or(&[])) {
                doc.nodes[node_id].insert_damage(ALL_DAMAGE);
            }

            doc.nodes[pe_node_id].record_out_of_flow(&pe_style);
            let replaced = {
                let mut node_styles = doc.nodes[pe_node_id]
                    .try_stylo_element_data_mut()
                    .and_then(|s| s.get_mut());
                let node_styles = &mut node_styles.as_mut().unwrap();
                node_styles.damage.insert(ALL_DAMAGE);
                let primary_styles = &mut node_styles.styles.primary;

                let replaced = !std::ptr::eq(&**primary_styles.as_ref().unwrap(), &*pe_style);
                if replaced {
                    *primary_styles = Some(pe_style);
                    node_styles.set_restyled();
                }
                replaced
            };
            // pyro: with its flag, as above.
            doc.nodes[pe_node_id].mark_damaged();
            if replaced {
                doc.nodes[pe_node_id].update_layout_styles();
                doc.pending_style_image_nodes.push(pe_node_id);
                // pyro: refresh the pseudo-element's anchor state (see its creation above).
                doc.refresh_anchor_state(pe_node_id);
            }
        }
    }
    sync_base_select_pseudos(doc, node_id);
    sync_meter_pseudos(doc, node_id);
    sync_interest_button(doc, node_id);
}

/// pyro: appends each child's `::interest-button` pseudo-element box right after it in layout order.
fn with_interest_buttons<'a>(
    tree: &'a crate::NodeTree,
    children: impl Iterator<Item = NodeId> + 'a,
) -> impl Iterator<Item = NodeId> + 'a {
    children.flat_map(move |id| {
        let ib = tree.get(id).and_then(|n| n.interest_button());
        std::iter::once(id).chain(ib)
    })
}

/// pyro: syncs `::interest-button` on direct children with `interestfor` so block/flex/grid
/// containers see their `interest_button()` boxes during layout-child collection.
fn flush_child_interest_buttons(doc: &mut BaseDocument, container_node_id: NodeId) {
    let children: Vec<NodeId> = doc.nodes[container_node_id]
        .children
        .iter()
        .copied()
        .filter(|&cid| {
            let n = &doc.nodes[cid];
            n.interest_button().is_some()
                || n.element_data()
                    .is_some_and(|el| el.attrs().iter().any(|a| &*a.name.local == "interestfor"))
        })
        .collect();
    for cid in children {
        sync_interest_button(doc, cid);
    }
}

/// pyro: syncs `[interestfor]::interest-button` pseudo-element box.
fn sync_interest_button(doc: &mut BaseDocument, node_id: NodeId) {
    use style::selector_parser::PseudoElement;
    use style::stylist::RuleInclusion;
    use style::values::generics::counters::Content;

    let has_interestfor = doc.nodes[node_id]
        .element_data()
        .is_some_and(|el| el.attrs().iter().any(|a| &*a.name.local == "interestfor"));
    let existing = doc.nodes[node_id].interest_button();
    if !has_interestfor && existing.is_none() {
        return;
    }
    let spec = if has_interestfor {
        let node = &doc.nodes[node_id];
        node.primary_styles().and_then(|ps| {
            let read_guard = doc.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            let style = doc.stylist.lazily_compute_pseudo_element_style::<&Node>(
                &guards,
                node,
                &PseudoElement::InterestButton,
                RuleInclusion::All,
                &ps,
                false,
                None,
            )?;
            if matches!(style.get_counters().content, Content::Normal | Content::None)
                || style.get_box().display.is_none()
            {
                return None;
            }
            let pieces = existing
                .and_then(|_| doc.interest_button_texts.get(&node_id).cloned())
                .or_else(|| doc.interest_button_texts.get(&node_id).cloned())
                .or_else(|| super::counters::plain_content(doc, &style, node_id))
                .unwrap_or_default();
            Some((style, pieces))
        })
    } else {
        None
    };
    sync_extra_pseudo(doc, node_id, existing, spec, |el, v| el.interest_button = v);
    if doc.nodes[node_id].interest_button() != existing {
        if let Some(pid) = doc.nodes[node_id].parent {
            doc.nodes[pid].insert_damage(ALL_DAMAGE);
            doc.nodes[pid].mark_damaged();
        }
        if let Some(lpid) = doc.nodes[node_id].layout_parent.get() {
            doc.nodes[lpid].insert_damage(ALL_DAMAGE);
            doc.nodes[lpid].mark_damaged();
        }
    }
}

/// pyro: syncs `::picker-icon`, `select_label`, and `option::checkmark` for `appearance: base-select`.
pub(crate) fn sync_base_select_pseudos(doc: &mut BaseDocument, node_id: NodeId) {
    use style::selector_parser::PseudoElement;
    use style::stylist::RuleInclusion;
    use style::values::generics::counters::Content;

    let is_select = is_base_select_dropdown(&doc.nodes[node_id]);
    let is_option = !is_select
        && doc.nodes[node_id]
            .element_data()
            .is_some_and(|el| el.name.local == local_name!("option"))
        && {
            let mut p = doc.nodes[node_id].parent;
            let mut found = false;
            while let Some(pid) = p {
                let n = &doc.nodes[pid];
                if n.element_data().is_some_and(|el| el.name.local == local_name!("select")) {
                    found = n.primary_styles().is_some_and(|s| is_base_select_appearance(&s));
                    break;
                }
                p = n.parent;
            }
            found
        };

    let is_base_checkable = !is_select
        && !is_option
        && doc.nodes[node_id]
            .element_data()
            .filter(|el| el.name.local == local_name!("input"))
            .is_some_and(|el| {
                matches!(
                    input_type_keyword(el.attr(local_name!("type"))),
                    Some("checkbox" | "radio")
                )
            })
        && doc.nodes[node_id]
            .primary_styles()
            .is_some_and(|s| *s.get_box().get_appearance() == style::computed_values::appearance::T::Base);

    let is_submenu_item = !is_select
        && doc.nodes[node_id]
            .element_data()
            .is_some_and(|el| &*el.name.local == "menuitem")
        && doc.nodes[node_id].parent.is_some_and(|p| {
            let pn = &doc.nodes[p];
            pn.element_data().is_some_and(|el| &*el.name.local == "submenu")
                && pn.parent.is_some_and(|gp| {
                    doc.nodes[gp]
                        .element_data()
                        .is_some_and(|el| &*el.name.local == "menulist")
                })
        });

    // 1. `select::picker-icon` (and `menulist > submenu > menuitem::picker-icon` expand icon)
    let existing_icon = doc.nodes[node_id].picker_icon();
    let icon_spec = if is_select || is_submenu_item {
        let node = &doc.nodes[node_id];
        let parent_style = node.primary_styles();
        parent_style.and_then(|ps| {
            let read_guard = doc.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            let sampled = node.element_data().and_then(|e| e.sampled_picker_icon().cloned());
            let style = doc.stylist.lazily_compute_pseudo_element_style_with_animations::<&Node>(
                &guards,
                node,
                &PseudoElement::PickerIcon,
                RuleInclusion::All,
                &ps,
                false,
                None,
                sampled,
            )?;
            let style = match node.element_data().and_then(|e| e.sampled_picker_icon()) {
                Some(block) => doc
                    .animated_pseudo_style(node, &PseudoElement::PickerIcon, &ps, Some(&style), block)
                    .unwrap_or(style),
                None => style,
            };
            if matches!(style.get_counters().content, Content::None) || style.get_box().display.is_none() {
                return None;
            }
            let pieces = super::counters::plain_content(doc, &style, node_id).unwrap_or_default();
            Some((style, pieces))
        })
    } else {
        None
    };
    sync_extra_pseudo(doc, node_id, existing_icon, icon_spec, |el, v| {
        if v.is_some() || el.rare.is_some() {
            el.rare_mut().picker_icon = v;
        }
    });

    // 2. Default-button selected option label on `base-select` (when no custom first-child `<button>`),
    //    or `label` attribute text on a `base-select` `<option>` (used when the option is flex/grid).
    let existing_label = doc.nodes[node_id].select_label();
    let label_spec = if is_select && base_select_invoker_button(doc, node_id).is_none() {
        base_select_selected_label(doc, node_id).and_then(|text| {
            let parent_style = doc.nodes[node_id].primary_styles()?;
            let read_guard = doc.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            let style = doc.stylist.style_for_anonymous::<&Node>(
                &guards,
                &PseudoElement::ServoAnonymousBox,
                &parent_style,
            );
            Some((style, vec![Piece::Text(text)]))
        })
    } else if is_option {
        let label_text = doc.nodes[node_id]
            .element_data()
            .and_then(|el| el.attr(local_name!("label")))
            .filter(|v| !v.is_empty())
            .map(|v| v.to_string());
        label_text.and_then(|text| {
            let parent_style = doc.nodes[node_id].primary_styles()?;
            let read_guard = doc.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            let style = doc.stylist.style_for_anonymous::<&Node>(
                &guards,
                &PseudoElement::ServoAnonymousBox,
                &parent_style,
            );
            Some((style, vec![Piece::Text(text)]))
        })
    } else {
        None
    };
    sync_extra_pseudo(doc, node_id, existing_label, label_spec, |el, v| {
        if v.is_some() || el.rare.is_some() {
            el.rare_mut().select_label = v;
        }
    });

    // 3. `option::checkmark` and `input[type=checkbox|radio]::checkmark` (for `appearance: base`)
    let existing_check = doc.nodes[node_id].checkmark();
    let check_spec = if is_option || is_base_checkable {
        let node = &doc.nodes[node_id];
        let parent_style = node.primary_styles();
        parent_style.and_then(|ps| {
            let read_guard = doc.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            let sampled = node.element_data().and_then(|e| e.sampled_checkmark().cloned());
            let style = doc.stylist.lazily_compute_pseudo_element_style_with_animations::<&Node>(
                &guards,
                node,
                &PseudoElement::Checkmark,
                RuleInclusion::All,
                &ps,
                false,
                None,
                sampled,
            )?;
            let style = match node.element_data().and_then(|e| e.sampled_checkmark()) {
                Some(block) => doc
                    .animated_pseudo_style(node, &PseudoElement::Checkmark, &ps, Some(&style), block)
                    .unwrap_or(style),
                None => style,
            };
            if matches!(style.get_counters().content, Content::Normal | Content::None)
                || style.get_box().display.is_none()
            {
                return None;
            }
            let pieces = super::counters::plain_content(doc, &style, node_id).unwrap_or_default();
            Some((style, pieces))
        })
    } else {
        None
    };
    sync_extra_pseudo(doc, node_id, existing_check, check_spec, |el, v| {
        if v.is_some() || el.rare.is_some() {
            el.rare_mut().checkmark = v;
        }
    });

    // 4. `select::picker(select)` popover when open (`:open`) or styled visible with `appearance: base-select`.
    let existing_picker = doc.nodes[node_id].picker();
    let picker_open = is_open_base_select(&doc.nodes[node_id]);
    let picker_style = if is_select {
        let node = &doc.nodes[node_id];
        let parent_style = node.primary_styles();
        parent_style.and_then(|ps| {
            let read_guard = doc.guard.read();
            let guards = StylesheetGuards::same(&read_guard);
            let base = doc.stylist.lazily_compute_pseudo_element_style::<&Node>(
                &guards,
                node,
                &PseudoElement::PickerSelect,
                RuleInclusion::All,
                &ps,
                false,
                None,
            )?;
            drop(read_guard);
            let style = match node.element_data().map(|e| e.sampled_picker()) {
                Some((anim, trans)) if anim.is_some() || trans.is_some() => doc
                    .cascade_pseudo_effects(
                        node,
                        &PseudoElement::PickerSelect,
                        &ps,
                        Some(&base),
                        anim.as_ref(),
                        trans.as_ref(),
                    )
                    .unwrap_or(base),
                _ => base,
            };
            if !is_base_select_appearance(&style)
                || style.get_box().display.is_none()
            {
                return None;
            }
            Some(style)
        })
    } else {
        None
    };
    match (existing_picker, picker_style) {
        (Some(pe_id), None) => {
            doc.top_layer.remove(pe_id);
            doc.remove_and_drop_pe(pe_id);
            if let Some(el) = doc.nodes[node_id].element_data_mut()
                && let Some(rare) = el.rare.as_deref_mut()
            {
                rare.picker = None;
            }
            restyle_picker_children(doc, node_id);
            doc.nodes[node_id].insert_damage(ALL_DAMAGE);
        }
        (None, Some(pe_style)) => {
            let new_id = doc.create_node(NodeData::AnonymousBlock(Box::new(ElementData::new(DUMMY_NAME, Vec::new()))));
            doc.nodes[new_id].parent = Some(node_id);
            doc.nodes[new_id].layout_parent.set(Some(node_id));
            if doc.nodes[node_id].flags.contains(NodeFlags::IS_IN_DOCUMENT) {
                doc.nodes[new_id].flags.insert(NodeFlags::IS_IN_DOCUMENT);
            }
            if let Some(el) = doc.nodes[node_id].element_data_mut() {
                el.rare_mut().picker = Some(new_id);
            }
            doc.note_tracked_style(new_id, &pe_style);
            doc.nodes[new_id].record_out_of_flow(&pe_style);
            let mut element_data = StyloElementData::default();
            element_data.styles.primary = Some(pe_style.clone());
            element_data.set_restyled();
            element_data.damage = ALL_DAMAGE;
            *doc.nodes[new_id].stylo_element_data_mut().ensure_init_mut() = element_data;
            sync_picker_eager_pseudos(doc, new_id, &pe_style);
            doc.nodes[new_id].update_layout_styles();
            doc.nodes[new_id].mark_damaged();
            doc.refresh_anchor_state(new_id);
            if picker_open || pe_style.get_box().overlay == style::values::computed::TopLayer::Auto {
                doc.top_layer.set(new_id, Some(u32::MAX / 2));
            }
            restyle_picker_children(doc, node_id);
            // Non-invoker children had their construction damage cleared while closed; re-damage them.
            let invoker = base_select_invoker_button(doc, node_id);
            let children: Vec<NodeId> = doc.nodes[node_id].children.iter().copied().collect();
            for child in children {
                if Some(child) != invoker {
                    doc.iter_subtree_mut(child, |id: NodeId, doc: &mut BaseDocument| {
                        doc.nodes[id].insert_damage(ALL_DAMAGE);
                    });
                }
            }
            doc.nodes[node_id].insert_damage(ALL_DAMAGE);
        }
        (Some(pe_id), Some(pe_style)) => {
            doc.nodes[pe_id].record_out_of_flow(&pe_style);
            if picker_open || pe_style.get_box().overlay == style::values::computed::TopLayer::Auto {
                doc.top_layer.set(pe_id, Some(u32::MAX / 2));
            } else {
                doc.top_layer.remove(pe_id);
            }
            let replaced = {
                let mut node_styles = doc.nodes[pe_id].try_stylo_element_data_mut().and_then(|s| s.get_mut());
                let node_styles = node_styles.as_mut().unwrap();
                node_styles.damage.insert(ALL_DAMAGE);
                let primary = &mut node_styles.styles.primary;
                let replaced = !std::ptr::eq(&**primary.as_ref().unwrap(), &*pe_style);
                if replaced {
                    *primary = Some(pe_style.clone());
                    node_styles.set_restyled();
                }
                replaced
            };
            sync_picker_eager_pseudos(doc, pe_id, &pe_style);
            doc.nodes[pe_id].mark_damaged();
            if replaced {
                doc.nodes[pe_id].update_layout_styles();
                doc.refresh_anchor_state(pe_id);
                restyle_picker_children(doc, node_id);
            }
        }
        (None, None) => {}
    }
}

fn restyle_picker_children(doc: &mut BaseDocument, select_id: NodeId) {
    let invoker = base_select_invoker_button(doc, select_id);
    let picker_id = doc.nodes[select_id].picker();
    let children: Vec<NodeId> = doc.nodes[select_id].children.iter().copied().collect();
    let mut any = false;
    for child in children {
        if Some(child) != invoker && Some(child) != picker_id && doc.nodes[child].is_element() {
            doc.nodes[child].set_restyle_hint(style::invalidation::element::restyle_hints::RestyleHint::restyle_subtree());
            doc.nodes[child].mark_ancestors_dirty();
            any = true;
        }
    }
    if any {
        let mut cur = Some(select_id);
        while let Some(id) = cur {
            doc.nodes[id].set_dirty_descendants();
            cur = doc.nodes[id].parent;
        }
        doc.resolve_stylist(0.0);
    }
}

/// pyro: cascades eager pseudo-elements (`::before`, `::after`, `::first-letter`, `::first-line`,
/// `::selection`) for `::picker(select)` and syncs its `::before` / `::after` boxes.
fn sync_picker_eager_pseudos(
    doc: &mut BaseDocument,
    picker_id: NodeId,
    pe_style: &style::servo_arc::Arc<style::properties::ComputedValues>,
) {
    use style::data::EagerPseudoStyles;
    use style::selector_parser::PseudoElement;
    use style::stylist::RuleInclusion;
    let mut pseudos = EagerPseudoStyles::default();
    {
        let read_guard = doc.guard.read();
        let guards = StylesheetGuards::same(&read_guard);
        let node = &doc.nodes[picker_id];
        for pseudo in [
            PseudoElement::Before,
            PseudoElement::After,
            PseudoElement::FirstLetter,
            PseudoElement::FirstLine,
            PseudoElement::Selection,
        ] {
            if let Some(s) = doc.stylist.lazily_compute_pseudo_element_style::<&Node>(
                &guards,
                node,
                &pseudo,
                RuleInclusion::All,
                pe_style,
                true,
                None,
            ) {
                pseudos.set(&pseudo, s);
            }
        }
    }
    let (has_first_letter, has_first_line) = (
        pseudos.get(&PseudoElement::FirstLetter).is_some(),
        pseudos.get(&PseudoElement::FirstLine).is_some(),
    );
    let mut letter_changed = false;
    let mut line_changed = false;
    if let Some(mut data) = doc.nodes[picker_id].try_stylo_element_data_mut().and_then(|s| s.get_mut()) {
        let old_letter = data.styles.pseudos.get(&PseudoElement::FirstLetter).cloned();
        let new_letter = pseudos.get(&PseudoElement::FirstLetter);
        letter_changed = old_letter.as_ref().map(|a| &**a as *const _) != new_letter.map(|a| &**a as *const _);
        let old_line = data.styles.pseudos.get(&PseudoElement::FirstLine).cloned();
        let new_line = pseudos.get(&PseudoElement::FirstLine);
        line_changed = old_line.as_ref().map(|a| &**a as *const _) != new_line.map(|a| &**a as *const _);
        data.styles.pseudos = pseudos;
    }
    if has_first_letter {
        doc.first_letter_styles = true;
    }
    if letter_changed {
        super::first_letter::style_changed(doc, picker_id);
    }
    if has_first_line {
        doc.first_line_styles = true;
    }
    if line_changed {
        super::first_line::style_changed(doc, picker_id);
    }
    flush_pseudo_elements(doc, picker_id);
}

fn base_select_selected_label(doc: &BaseDocument, select_id: NodeId) -> Option<String> {
    let is_multiple = doc.nodes[select_id]
        .element_data()
        .is_some_and(|el| el.attr(local_name!("multiple")).is_some());
    let mut first_opt: Option<NodeId> = None;
    let mut selected_opt: Option<NodeId> = None;
    let mut selected_count: usize = 0;
    let mut stack: Vec<NodeId> = doc.nodes[select_id].children.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        let node = &doc.nodes[id];
        if let Some(el) = node.element_data() {
            if el.name.local == local_name!("select") {
                continue;
            }
            if el.name.local == local_name!("option") {
                if first_opt.is_none() {
                    first_opt = Some(id);
                }
                if el.element_state.contains(style_dom::ElementState::CHECKED)
                    || el.attr(local_name!("selected")).is_some()
                {
                    selected_opt = Some(id);
                    selected_count += 1;
                }
                continue;
            }
            stack.extend(node.children.iter().rev().copied());
        }
    }
    if is_multiple {
        if selected_count == 0 {
            return Some("0 selected".to_string());
        }
        if selected_count >= 2 {
            return Some(format!("{selected_count} selected"));
        }
    }
    let Some(opt) = selected_opt.or(first_opt) else {
        return Some(String::new());
    };
    let el = doc.nodes[opt].element_data()?;
    if let Some(label) = el.attr(local_name!("label")).filter(|v| !v.is_empty()) {
        return Some(label.to_string());
    }
    let mut text = String::new();
    let mut s: Vec<NodeId> = doc.nodes[opt].children.iter().rev().copied().collect();
    while let Some(cid) = s.pop() {
        let cn = &doc.nodes[cid];
        if let Some(t) = cn.text_data() {
            text.push_str(&t.content);
        } else if cn.element_data().is_some() {
            s.extend(cn.children.iter().rev().copied());
        }
    }
    let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() { None } else { Some(trimmed) }
}

fn sync_extra_pseudo(
    doc: &mut BaseDocument,
    owner_id: NodeId,
    existing: Option<NodeId>,
    spec: Option<(style::servo_arc::Arc<style::properties::ComputedValues>, Vec<Piece>)>,
    set_slot: impl FnOnce(&mut ElementData, Option<NodeId>),
) {
    match (existing, spec) {
        (Some(pe_id), None) => {
            doc.remove_and_drop_pe(pe_id);
            if let Some(el) = doc.nodes[owner_id].element_data_mut() {
                set_slot(el, None);
            }
            doc.nodes[owner_id].insert_damage(ALL_DAMAGE);
        }
        (None, Some((pe_style, pieces))) => {
            let new_id = doc.create_node(NodeData::AnonymousBlock(Box::new(ElementData::new(DUMMY_NAME, Vec::new()))));
            doc.nodes[new_id].parent = Some(owner_id);
            doc.nodes[new_id].layout_parent.set(Some(owner_id));
            if doc.nodes[owner_id].flags.contains(NodeFlags::IS_IN_DOCUMENT) {
                doc.nodes[new_id].flags.insert(NodeFlags::IS_IN_DOCUMENT);
            }
            doc.note_tracked_style(new_id, &pe_style);
            doc.nodes[new_id].record_out_of_flow(&pe_style);
            let mut element_data = StyloElementData::default();
            element_data.styles.primary = Some(pe_style.clone());
            element_data.set_restyled();
            element_data.damage = ALL_DAMAGE;
            *doc.nodes[new_id].stylo_element_data_mut().ensure_init_mut() = element_data;
            doc.nodes[new_id].update_layout_styles();
            doc.nodes[new_id].mark_damaged();
            doc.refresh_anchor_state(new_id);
            sync_generated_children(doc, new_id, &pe_style, &pieces);
            if let Some(el) = doc.nodes[owner_id].element_data_mut() {
                set_slot(el, Some(new_id));
            }
            doc.nodes[owner_id].insert_damage(ALL_DAMAGE);
        }
        (Some(pe_id), Some((pe_style, pieces))) => {
            if sync_generated_children(doc, pe_id, &pe_style, &pieces) {
                doc.nodes[owner_id].insert_damage(ALL_DAMAGE);
            }
            doc.nodes[pe_id].record_out_of_flow(&pe_style);
            let replaced = {
                let mut node_styles = doc.nodes[pe_id].try_stylo_element_data_mut().and_then(|s| s.get_mut());
                let node_styles = node_styles.as_mut().unwrap();
                node_styles.damage.insert(ALL_DAMAGE);
                let primary = &mut node_styles.styles.primary;
                let replaced = !std::ptr::eq(&**primary.as_ref().unwrap(), &*pe_style);
                if replaced {
                    *primary = Some(pe_style);
                    node_styles.set_restyled();
                }
                replaced
            };
            doc.nodes[pe_id].mark_damaged();
            if replaced {
                doc.nodes[pe_id].update_layout_styles();
                doc.refresh_anchor_state(pe_id);
            }
        }
        (None, None) => {}
    }
}

fn select_ancestor(doc: &BaseDocument, mut node_id: NodeId) -> Option<NodeId> {
    while let Some(parent) = doc.nodes[node_id].parent {
        if doc.nodes[parent]
            .element_data()
            .is_some_and(|el| el.name.ns == ns!(html) && el.name.local == local_name!("select"))
        {
            return Some(parent);
        }
        node_id = parent;
    }
    None
}

/// pyro: whether `node` is an HTML `<meter>` with `appearance: base`.
pub(crate) fn is_base_meter(node: &Node) -> bool {
    node.element_data()
        .is_some_and(|el| el.name.ns == ns!(html) && el.name.local == local_name!("meter"))
        && node
            .primary_styles()
            .is_some_and(|s| *s.get_box().get_appearance() == style::computed_values::appearance::T::Base)
}

/// pyro: syncs `meter::slider-track` and its child `meter::slider-fill` for `appearance: base`.
fn sync_meter_pseudos(doc: &mut BaseDocument, node_id: NodeId) {
    use style::selector_parser::PseudoElement;
    use style::servo_arc::Arc as ServoArc;
    use style::stylist::RuleInclusion;
    use style::values::computed::{LengthPercentage, Percentage, Size};
    use style::values::generics::NonNegative;
    use style::values::generics::transform::{GenericTransform, GenericTransformOperation as Op};

    let existing_track = doc.nodes[node_id].slider_track();
    if !is_base_meter(&doc.nodes[node_id]) {
        if let Some(track_id) = existing_track {
            let existing_fill = doc.nodes[track_id].slider_fill();
            sync_extra_pseudo(doc, track_id, existing_fill, None, |el, v| {
                if v.is_some() || el.rare.is_some() {
                    el.rare_mut().slider_fill = v;
                }
            });
            sync_extra_pseudo(doc, node_id, Some(track_id), None, |el, v| {
                if v.is_some() || el.rare.is_some() {
                    el.rare_mut().slider_track = v;
                }
            });
        }
        return;
    }

    let (track_spec, fill_spec) = {
        let node = &doc.nodes[node_id];
        let Some(ps) = node.primary_styles() else {
            return;
        };
        let read_guard = doc.guard.read();
        let guards = StylesheetGuards::same(&read_guard);
        let track_style = doc
            .stylist
            .lazily_compute_pseudo_element_style::<&Node>(
                &guards,
                node,
                &PseudoElement::SliderTrack,
                RuleInclusion::All,
                &ps,
                false,
                None,
            )
            .filter(|s| !s.get_box().display.is_none());
        let fill_style = track_style.as_ref().and_then(|ts| {
            let mut fs = doc
                .stylist
                .lazily_compute_pseudo_element_style_with_parent::<&Node>(
                    &guards,
                    node,
                    &PseudoElement::SliderFill,
                    RuleInclusion::All,
                    &ps,
                    ts,
                    false,
                    None,
                )
                .filter(|s| !s.get_box().display.is_none())?;
            let ratio = node.meter_value_fraction().unwrap_or(0.0).clamp(0.0, 1.0);
            let wm = ps.writing_mode;
            let inline_is_auto = if wm.is_vertical() {
                matches!(fs.get_position().height, Size::Auto)
            } else {
                matches!(fs.get_position().width, Size::Auto)
            };
            if inline_is_auto {
                let pct = Size::LengthPercentage(NonNegative(LengthPercentage::new_percent(Percentage(ratio))));
                let pos = ServoArc::make_mut(&mut fs).mutate_position();
                if wm.is_vertical() {
                    pos.set_height(pct);
                } else {
                    pos.set_width(pct);
                }
            } else {
                let remaining = (1.0 - ratio).clamp(0.0, 1.0);
                let op = if wm.is_vertical() {
                    let delta = if wm.is_inline_tb() { -remaining } else { remaining };
                    Op::TranslateY(LengthPercentage::new_percent(Percentage(delta)))
                } else {
                    let delta = if wm.is_bidi_ltr() { -remaining } else { remaining };
                    Op::TranslateX(LengthPercentage::new_percent(Percentage(delta)))
                };
                ServoArc::make_mut(&mut fs)
                    .mutate_box()
                    .set_transform(GenericTransform(vec![op].into()));
            }
            Some(fs)
        });
        (
            track_style.map(|s| (s, Vec::new())),
            fill_style.map(|s| (s, Vec::new())),
        )
    };

    if track_spec.is_none()
        && let Some(track_id) = existing_track
    {
        let existing_fill = doc.nodes[track_id].slider_fill();
        sync_extra_pseudo(doc, track_id, existing_fill, None, |el, v| {
            if v.is_some() || el.rare.is_some() {
                el.rare_mut().slider_fill = v;
            }
        });
    }
    sync_extra_pseudo(doc, node_id, existing_track, track_spec, |el, v| {
        if v.is_some() || el.rare.is_some() {
            el.rare_mut().slider_track = v;
        }
    });
    if let Some(track_id) = doc.nodes[node_id].slider_track() {
        let existing_fill = doc.nodes[track_id].slider_fill();
        sync_extra_pseudo(doc, track_id, existing_fill, fill_spec, |el, v| {
            if v.is_some() || el.rare.is_some() {
                el.rare_mut().slider_fill = v;
            }
        });
    }
}

fn has_select_ancestor(doc: &BaseDocument, node_id: NodeId) -> bool {
    select_ancestor(doc, node_id).is_some()
}

/// pyro: the style (UA `optgroup::-servo-text-control-inner-container`,
/// a pseudo-element pages cannot select) and text (its `label`) of an
/// optgroup's label row.
fn optgroup_label(
    doc: &BaseDocument,
    node_id: NodeId,
) -> Option<(style::servo_arc::Arc<style::properties::ComputedValues>, String)> {
    use style::selector_parser::PseudoElement;
    use style::stylist::RuleInclusion;
    let node = &doc.nodes[node_id];
    let el = node.data.downcast_element()?;
    if el.name.local != local_name!("optgroup") {
        return None;
    }
    let select_id = select_ancestor(doc, node_id)?;
    let is_base = doc.nodes[select_id]
        .primary_styles()
        .is_some_and(|s| is_base_select_appearance(&s));
    // pyro: in customizable select, a first-element-child `<legend>` renders as its own box and
    // takes precedence over the `label` attribute; in a native select, a first-element-child
    // `<legend>`'s text supplies the optgroup label row instead (HTML § 4.10.11). A `<legend>`
    // that is not the first element child renders as ordinary content and does not supply the
    // optgroup label.
    let legend_node = node
        .children
        .iter()
        .copied()
        .find(|&c| doc.nodes[c].data.downcast_element().is_some())
        .filter(|&c| {
            doc.nodes[c]
                .data
                .downcast_element()
                .is_some_and(|e| e.name.local == local_name!("legend"))
        });
    if is_base && legend_node.is_some() {
        return None;
    }
    let legend_text = legend_node.map(|lid| doc.nodes[lid].text_content());
    // An empty label still has a line, as Chromium's row is a line tall
    // (its `min-height: 1.2em` is a fraction of a pixel short of it); a
    // no-break space, as it comes from the label's own font.
    let raw = legend_text
        .as_deref()
        .unwrap_or_else(|| el.attr(local_name!("label")).unwrap_or(""));
    let text = if raw.is_empty() {
        "\u{A0}".to_string()
    } else {
        raw.to_string()
    };
    let parent_style = node.primary_styles()?;
    let read_guard = doc.guard.read();
    let guards = StylesheetGuards::same(&read_guard);
    let style = doc.stylist.lazily_compute_pseudo_element_style::<&Node>(
        &guards,
        node,
        &PseudoElement::ServoTextControlInnerContainer,
        RuleInclusion::All,
        &parent_style,
        false,
        None,
    )?;
    Some((style, text))
}

/// pyro: the button of an `<input type=file>`, the box of its `::file-selector-button`
/// ("Choose file", as Chromium's), in the `::before` slot (an input has no `::before`).
fn file_selector_button(
    doc: &BaseDocument,
    node_id: NodeId,
) -> Option<(style::servo_arc::Arc<style::properties::ComputedValues>, String)> {
    use style::selector_parser::PseudoElement;
    use style::stylist::RuleInclusion;
    if cfg!(feature = "file-input") {
        return None;
    }
    let node = &doc.nodes[node_id];
    let el = node.data.downcast_element()?;
    if el.name.local != local_name!("input")
        || !el.attr(local_name!("type")).is_some_and(|t| t.eq_ignore_ascii_case("file"))
    {
        return None;
    }
    let parent_style = node.primary_styles()?;
    let read_guard = doc.guard.read();
    let guards = StylesheetGuards::same(&read_guard);
    let style = doc.stylist.lazily_compute_pseudo_element_style::<&Node>(
        &guards,
        node,
        &PseudoElement::FileSelectorButton,
        RuleInclusion::All,
        &parent_style,
        false,
        None,
    )?;
    Some((style, "Choose file".to_string()))
}

/// Handles the cases where there are text nodes or inline nodes that need to be wrapped in an anonymous block node
fn collect_complex_layout_children(
    doc: &mut BaseDocument,
    container_node_id: NodeId,
    out: &mut LayoutChildren,
    hide_whitespace: bool,
    needs_wrap: fn(NodeKind, DisplayOutside) -> bool,
) {
    collect_complex_layout_children_in(doc, container_node_id, out, hide_whitespace, needs_wrap, None);
}

/// pyro: `collect_complex_layout_children` over the children (and pseudo-elements, comments left
/// out) whose index is in `middle`, the middle of a split inline: a split inline child at its start
/// has its head in the container's head (`split_inline_part`), and one at its end its tail in the
/// container's tail, so they do not stand for them here.
fn collect_complex_layout_children_in(
    doc: &mut BaseDocument,
    container_node_id: NodeId,
    out: &mut LayoutChildren,
    hide_whitespace: bool,
    needs_wrap: fn(NodeKind, DisplayOutside) -> bool,
    middle: Option<std::ops::RangeInclusive<usize>>,
) {
    // pyro: with the scroll pseudo-element boxes around the children (`scroll_markers`), placed
    // as children are; the root element's own come first and last.
    let siblings = scroll_markers::any_box_siblings(&doc.nodes, container_node_id);
    let own: Vec<NodeId> = if siblings && doc.nodes[container_node_id].is_root_element() {
        scroll_markers::with_box_siblings(&doc.nodes, container_node_id, []).collect()
    } else {
        Vec::new()
    };
    let own_first = own.first().copied().filter(|&id| {
        doc.nodes[container_node_id].scroll_pseudos().is_some_and(|pseudos| pseudos.group_before && pseudos.group == Some(id))
    });
    if let Some(first) = own_first {
        place_complex_child(doc, out, container_node_id, first, hide_whitespace, needs_wrap, false, false);
    }
    let is_marker_group = doc.nodes[container_node_id]
        .scroll_pseudo()
        .is_some_and(|(pe, _)| pe == style::selector_parser::PseudoElement::ScrollMarkerGroup);
    if is_marker_group && middle.is_none() {
        let is_column_marker = |id: NodeId| {
            doc.nodes[id]
                .scroll_pseudo()
                .and_then(|(_, origin)| doc.nodes.get(origin)?.scroll_pseudo())
                .is_some_and(|(pe, _)| pe == style::selector_parser::PseudoElement::Column)
        };
        let (col_markers, elem_markers): (Vec<NodeId>, Vec<NodeId>) = doc.nodes[container_node_id]
            .children
            .iter()
            .copied()
            .partition(|&id| is_column_marker(id));
        for child_id in elem_markers {
            place_complex_child(doc, out, container_node_id, child_id, hide_whitespace, needs_wrap, false, false);
        }
        for child_id in col_markers {
            place_complex_child(doc, out, container_node_id, child_id, hide_whitespace, needs_wrap, false, false);
        }
    } else {
        let mut index = 0usize;
        doc.iter_children_and_pseudos_mut(container_node_id, |child_id, doc| {
            let mut at_middle_start = false;
            let mut at_middle_end = false;
            if doc.nodes[child_id].data.kind() != NodeKind::Comment {
                index += 1;
                if let Some(middle) = &middle {
                    if !middle.contains(&(index - 1)) {
                        return;
                    }
                    at_middle_start = index - 1 == *middle.start();
                    at_middle_end = index - 1 == *middle.end();
                }
            }
            if siblings && scroll_markers::has_box_siblings(&doc.nodes[child_id]) {
                let boxes = scroll_markers::with_own_siblings(&doc.nodes, container_node_id, child_id);
                for id in boxes {
                    let (start, end) = if id == child_id { (at_middle_start, at_middle_end) } else { (false, false) };
                    place_complex_child(doc, out, container_node_id, id, hide_whitespace, needs_wrap, start, end);
                }
            } else {
                place_complex_child(doc, out, container_node_id, child_id, hide_whitespace, needs_wrap, at_middle_start, at_middle_end);
            }
            if let Some(ib) = doc.nodes[child_id].interest_button() {
                place_complex_child(doc, out, container_node_id, ib, hide_whitespace, needs_wrap, false, false);
            }
        });
    }
    for id in own.into_iter().filter(|&id| Some(id) != own_first) {
        place_complex_child(doc, out, container_node_id, id, hide_whitespace, needs_wrap, false, false);
    }

    // If anonymous block node only contains whitespace then delete it, else push it
    out.maybe_push_anon_block(doc);
}

/// pyro: whether `id` is the empty text a pseudo-element's `content` generated (`content: ""`).
fn is_empty_generated_text(doc: &BaseDocument, id: NodeId) -> bool {
    let node = &doc.nodes[id];
    node.text_data().is_some_and(|text| text.content.is_empty())
        && node.parent.is_some_and(|pseudo| {
            doc.nodes[pseudo].parent.is_some_and(|host| {
                let host = &doc.nodes[host];
                host.before() == Some(pseudo) || host.after() == Some(pseudo)
            })
        })
}

/// pyro: places one child (or a scroll pseudo-element box beside one) of a container whose
/// children need anonymous blocks (`collect_complex_layout_children_in`).
#[allow(clippy::too_many_arguments)]
fn place_complex_child(
    doc: &mut BaseDocument,
    out: &mut LayoutChildren,
    container_node_id: NodeId,
    child_id: NodeId,
    hide_whitespace: bool,
    needs_wrap: fn(NodeKind, DisplayOutside) -> bool,
    at_middle_start: bool,
    at_middle_end: bool,
) {
        // pyro: a run-in that runs in is the next block's (`resolve_run_ins`).
        if doc.nodes[child_id].flags.contains(NodeFlags::RUNS_IN) && doc.nodes[child_id].parent == Some(container_node_id) {
            return;
        }
        // Get node kind (text, element, comment, etc). A `<br>` is a piece of text.
        let child_node_kind = if doc.nodes[child_id].is_line_break() {
            NodeKind::Text
        } else {
            doc.nodes[child_id].data.kind()
        };

        // Get Display style. Default to inline because nodes without styles are probably text nodes
        let contains_block = doc.nodes[child_id].is_or_contains_block();
        let child_display = &doc.nodes[child_id]
            .display_style()
            .unwrap_or(Display::inline());
        let display_inside = child_display.inside();
        let display_outside = if contains_block {
            DisplayOutside::Block
        } else if matches!(child_display.outside(), DisplayOutside::InternalTable | DisplayOutside::TableCaption)
            && doc.nodes[child_id].element_data().is_some_and(super::replaced::is_replaced_for_display_fixup)
        {
            DisplayOutside::Inline
        } else {
            child_display.outside()
        };

        // pyro: the empty text of a pseudo-element's `content: ""` is no white space: in a flex or
        // grid container it makes an (empty) anonymous item, as in Chromium (WPT scroll-animations
        // `responsive/repaint-after-finished`: a `::after` grid's item stretches over its track).
        let is_whitespace_node = doc.nodes[child_id].is_whitespace_node() && !is_empty_generated_text(doc, child_id);

        // Skip comment nodes. Note that we do *not* skip `Display::None` nodes as they may need to be hidden.
        // Taffy knows how to deal with `Display::None` children.
        //
        // Also hide all-whitespace flexbox children as these should be ignored
        //
        // White space that follows text or a `<br>` (an open anonymous block) stays if it's preserved.
        //
        // pyro: so does collapsible white space inside a run of text in a flex or grid container
        // (an anonymous item is open): it separates the run's texts, which `display: contents`
        // children may have brought in; only a run all of white space makes no item (CSS Flexbox
        // § 4). It collapses away at the end of the item.
        let keep_whitespace = out.anonymous_block_id.is_some()
            && (hide_whitespace || !doc.nodes[child_id].is_collapsible_whitespace_node());
        if child_node_kind == NodeKind::Comment
            || (hide_whitespace && is_whitespace_node && !keep_whitespace)
        {
            // return;
        }
        // No box: it doesn't end a run of inline content.
        else if display_inside == DisplayInside::None && out.anonymous_block_id.is_some() {
            out.children.push(child_id);
        }
        // Recurse into `Display::Contents` nodes, wrapping hoisted text and
        // inline children as if they were direct children of this container
        else if display_inside == DisplayInside::Contents {
            let wrap = Some(WrapContext {
                container_node_id,
                needs_wrap,
            });
            collect_layout_children_with_wrap(doc, child_id, out, wrap)
        }
        // Push nodes that need wrapping into the current "anonymous block container".
        // If there is not an open one then we create one.
        else if needs_wrap(child_node_kind, display_outside) {
            out.push_wrapped(container_node_id, child_id, doc);
        }
        // A float after inline content belongs to that inline formatting context
        // (it sits beside the line it follows rather than below it).
        else if out.anonymous_block_id.is_some()
            && !doc.nodes[child_id].is_br_or_wbr()
            && doc.nodes[child_id]
                .primary_styles()
                .is_some_and(|s| s.clone_float() != Float::None)
        {
            out.push_wrapped(container_node_id, child_id, doc);
        }
        // pyro: so does an absolutely positioned box that would be inline-level (its `display`
        // before `position` made it a block): its static position is on the line, after the
        // inline content it follows (WPT `remove-block-between-inline-and-abspos`).
        else if out.anonymous_block_id.is_some()
            && doc.nodes[child_id].primary_styles().is_some_and(|s| {
                s.clone_position().is_absolutely_positioned()
                    && s.get_box().original_display.outside() == DisplayOutside::Inline
            })
        {
            out.push_wrapped(container_node_id, child_id, doc);
        }
                // pyro: an inline box with block-level content is split around it (CSS 2.1 § 9.2.1.1):
        // its head (the inline content before its first block-level box) ends the open run of
        // inline content, in an anonymous block it is the last child of, and its tail starts the
        // next one; its own box holds what is between (`NodeFlags::IS_SPLIT_INLINE`).
        else if contains_block
            && child_display.is_inline_flow()
            && doc.nodes[child_id].parent.is_some_and(|parent| lays_out_as_block(&doc.nodes[parent]))
        {
            if !at_middle_start {
                out.push_wrapped(container_node_id, child_id, doc);
                if let Some(head) = out.anonymous_block_id {
                    doc.nodes[head].flags.insert(NodeFlags::ENDS_WITH_SPLIT_HEAD);
                }
            }
            // Its own construction builds its box (it may have been an inline of a line before).
            doc.nodes[child_id].insert_damage(CONSTRUCT_BOX);
            doc.nodes[child_id].mark_damaged();
            out.push(child_id, doc);
            if !at_middle_end {
                out.push_wrapped(container_node_id, child_id, doc);
                if let Some(tail) = out.anonymous_block_id {
                    doc.nodes[tail].flags.insert(NodeFlags::STARTS_WITH_SPLIT_TAIL);
                }
            }
        }
        // Else push the child directly (and close any open "anonymous block container")
        else {
            out.push(child_id, doc);
        }
}

/// pyro: whether a single-line input's text is laid out at `line-height:
/// normal` whatever the input's line height is, as the inner editor of
/// Chromium's input is (Blink's `CreateInnerEditorStyle`): when the line height
/// is no more than the font size, when the input has a fixed height above the
/// line height, and when its height is a percentage or a `calc()`. The line
/// height counts in whole pixels, cut. The placeholder's line is `normal` always.
pub(crate) fn input_line_is_normal(style: &style::properties::ComputedValues) -> bool {
    use style::values::computed::font::LineHeight;
    use style::values::generics::length::GenericSize;
    let font_size = style.slow_clone_font_size().used_size().px();
    let line_height = match style.clone_line_height() {
        LineHeight::Normal => return true,
        LineHeight::Number(number) => (font_size * number.0).trunc(),
        LineHeight::Length(length) => length.0.px().trunc(),
    };
    if font_size >= line_height {
        return true;
    }
    if style.get_position().align_content.primary() != style::values::specified::align::AlignFlags::NORMAL {
        return false;
    }
    let height = if style.writing_mode.is_vertical() { style.slow_clone_width() } else { style.slow_clone_height() };
    match height {
        GenericSize::LengthPercentage(height) => match height.0.to_length() {
            Some(height) => height.px() > line_height,
            None => true,
        },
        _ => false,
    }
}

fn create_text_editor(doc: &mut BaseDocument, input_element_id: NodeId, is_multiline: bool) {
    let node = &mut doc.nodes[input_element_id];
    let mut parley_style = node
        .primary_styles()
        .as_ref()
        .map(|s| stylo_to_parley::style(node.id, s))
        .unwrap_or_default();
    if !is_multiline && node.primary_styles().is_some_and(|s| input_line_is_normal(&s)) {
        parley_style.line_height = parley::LineHeight::NORMAL;
    }
    let alignment = node
        .primary_styles()
        .map(|s| stylo_to_parley::text_align(s.clone_text_align()))
        .unwrap_or(parley::layout::Alignment::Start);
    let base_direction = node
        .primary_styles()
        .map(|s| stylo_to_parley::base_direction(s.clone_direction(), s.clone_unicode_bidi()))
        .unwrap_or(parley::BaseDirection::Auto);

    let initial_text = if is_multiline {
        node.text_content()
    } else {
        node.attr(local_name!("value")).unwrap_or("").to_string()
    };
    let placeholder = input_placeholder(doc, input_element_id, is_multiline);
    // pyro: the `text-overflow` ellipsis of the control's lines, in its own style.
    let ellipsis = doc.nodes[input_element_id]
        .primary_styles()
        .and_then(|style| super::inline::build::line_end_ellipsis(&style, true))
        .map(|text| {
            let mut font_ctx = doc.font_ctx.lock().unwrap();
            let mut builder =
                doc.layout_ctx.tree_builder(&mut font_ctx, doc.viewport.scale(), true, &parley_style);
            builder.set_base_direction(base_direction);
            builder.push_text(&text);
            let mut layout = builder.build().0;
            layout.break_all_lines(None);
            (Box::new(layout), text)
        });
    let scale = doc.viewport.scale();
    let emphasis = {
        let mut font_ctx = doc.font_ctx.lock().unwrap();
        super::inline::build::marker_emphasis(&doc.nodes, &mut doc.layout_ctx, &mut font_ctx, scale, input_element_id)
    };
    if let Some(ann) = &emphasis {
        let height = ann.layout.lines().next().map_or(0.0, |line| {
            let m = line.metrics();
            (m.content_block_max_coord - m.content_block_min_coord) / scale
        });
        if height > 0.0 {
            if ann.under {
                parley_style.annotation_space.under = height;
            } else {
                parley_style.annotation_space.over = height;
            }
        }
    }
    let node = &mut doc.nodes[input_element_id];
    let is_focussed = node.is_focussed();
    let element = &mut node.data.downcast_element_mut().unwrap();
    if !matches!(element.special_data, SpecialElementData::TextInput(_)) {
        let mut text_input_data = TextInputData::new(is_multiline);
        let editor = &mut text_input_data.editor;
        editor.set_text(&initial_text);
        element.special_data = SpecialElementData::TextInput(Box::new(text_input_data));

        // An input focused before its editor existed (e.g. focused before the first layout)
        // could not enable IME when it was focused, so enable it now.
        if is_focussed {
            doc.shell_provider.set_ime_enabled(true);
        }
    }

    let SpecialElementData::TextInput(text_input_data) = &mut element.special_data else {
        unreachable!();
    };

    // pyro: a textarea's placeholder is broken into lines at its width by layout.
    text_input_data.placeholder = placeholder;
    text_input_data.ellipsis = ellipsis;
    text_input_data.emphasis = emphasis;
    let editor = &mut text_input_data.editor;
    editor.set_scale(doc.viewport.scale_f64() as f32);
    editor.set_width(None);

    let styles = editor.edit_styles();
    styles.retain(|_| false);
    styles.insert(StyleProperty::FontFamily(parley_style.font_family));
    styles.insert(StyleProperty::FontSize(parley_style.font_size));
    styles.insert(StyleProperty::FontWidth(parley_style.font_width));
    styles.insert(StyleProperty::FontStyle(parley_style.font_style));
    styles.insert(StyleProperty::FontWeight(parley_style.font_weight));
    styles.insert(StyleProperty::FontVariations(parley_style.font_variations));
    styles.insert(StyleProperty::FontFeatures(parley_style.font_features));
    styles.insert(StyleProperty::Locale(parley_style.locale));
    styles.insert(StyleProperty::LineHeight(parley_style.line_height));
    styles.insert(StyleProperty::WordSpacing(parley_style.word_spacing));
    styles.insert(StyleProperty::LetterSpacing(parley_style.letter_spacing));
    styles.insert(StyleProperty::WordBreak(parley_style.word_break));
    styles.insert(StyleProperty::OverflowWrap(parley_style.overflow_wrap));
    styles.insert(StyleProperty::TextWrapMode(parley_style.text_wrap_mode));
    styles.insert(StyleProperty::WhiteSpaceCollapse(
        parley_style.white_space_collapse,
    ));
    styles.insert(StyleProperty::Brush(parley_style.brush));
    styles.insert(StyleProperty::AnnotationSpace(parley_style.annotation_space));
    editor.set_alignment(alignment);
    editor.set_base_direction(base_direction);

    editor.refresh_layout(&mut doc.font_ctx.lock().unwrap(), &mut doc.layout_ctx);
}

/// pyro: the `placeholder` attribute of an `<input>` or `<textarea>` laid out
/// in its `::placeholder` style, as Chromium paints it while the value is
/// empty: a single-line input's text loses its line breaks (HTML), and the UA
/// sheet makes a single-line input's placeholder line `normal`. A textarea's
/// placeholder uses the editor's line height, including for content sizing.
/// `None` when the element has no placeholder text.
fn input_placeholder(
    doc: &mut BaseDocument,
    node_id: NodeId,
    is_multiline: bool,
) -> Option<Box<crate::node::InputPlaceholder>> {
    use style::selector_parser::PseudoElement;
    use style::stylist::RuleInclusion;
    let node = &doc.nodes[node_id];
    let attr = node.attr(local_name!("placeholder"))?;
    let text: String = if is_multiline {
        attr.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        attr.chars().filter(|c| !matches!(c, '\n' | '\r')).collect()
    };
    if text.is_empty() {
        return None;
    }
    let input_style = node.primary_styles()?;
    let placeholder_style = {
        let read_guard = doc.guard.read();
        let guards = StylesheetGuards::same(&read_guard);
        doc.stylist.lazily_compute_pseudo_element_style::<&Node>(
            &guards,
            node,
            &PseudoElement::Placeholder,
            RuleInclusion::All,
            &input_style,
            false,
            None,
        )
    };
    let style: &style::properties::ComputedValues = match &placeholder_style {
        Some(style) => style,
        None => &input_style,
    };
    let mut text_style = stylo_to_parley::style(node_id, style);
    text_style.line_height = if is_multiline {
        stylo_to_parley::style(node_id, &input_style).line_height
    } else {
        parley::LineHeight::NORMAL
    };
    let mut color = style.clone_color();
    color.alpha *= style.get_effects().opacity;
    let mut placeholder = Box::new(crate::node::InputPlaceholder {
        text,
        style: text_style,
        layout: parley::Layout::new(),
        color,
        alignment: stylo_to_parley::text_align(style.clone_text_align()),
        base_direction: stylo_to_parley::base_direction(style.clone_direction(), style.clone_unicode_bidi()),
    });
    let scale = doc.viewport.scale();
    let mut font_ctx = doc.font_ctx.lock().unwrap();
    placeholder.relayout(&mut font_ctx, &mut doc.layout_ctx, scale, None);
    Some(placeholder)
}

fn create_checkbox_input(doc: &mut BaseDocument, input_element_id: NodeId) {
    let node = &mut doc.nodes[input_element_id];

    let element = &mut node.data.downcast_element_mut().unwrap();
    if !matches!(element.special_data, SpecialElementData::CheckboxInput(_)) {
        let checked = element.has_attr(local_name!("checked"));
        element.special_data = SpecialElementData::CheckboxInput(checked);
        element.set_checkbox_input_checked(checked);
    }
}

/// Find and return the "layout_children" (inline boxes) for an inline layout
/// without actually constructing the layout. This allows us to defer the expensive
/// construction of the Parley layout (which invokes text shaping) to a paralell phase.
pub(crate) fn find_inline_layout_embedded_boxes(
    doc: &mut BaseDocument,
    inline_context_root_node_id: NodeId,
    layout_children: &mut ThinVec<NodeId>,
) {
    flush_inline_pseudos_recursive(doc, inline_context_root_node_id);

    // pyro: an anonymous block standing for a split inline's head or tail holds only that part
    // of it (the split inline itself is a box of its container).
    let root = &doc.nodes[inline_context_root_node_id];
    if root.flags.intersects(NodeFlags::ENDS_WITH_SPLIT_HEAD | NodeFlags::STARTS_WITH_SPLIT_TAIL) {
        let children = root.children.clone();
        for (index, child_id) in children.iter().copied().enumerate() {
            match doc.nodes[inline_context_root_node_id].split_ref_at(index, children.len()) {
                Some(tail) => find_split_part_boxes(&mut doc.nodes, inline_context_root_node_id, child_id, tail, layout_children),
                None => find_inline_layout_embedded_boxes_recursive(
                    &mut doc.nodes,
                    inline_context_root_node_id,
                    child_id,
                    layout_children,
                ),
            }
        }
        return;
    }

    iter_children_and_pseudos!(doc.nodes[inline_context_root_node_id], |child_id| {
        find_inline_layout_embedded_boxes_recursive(
            &mut doc.nodes,
            inline_context_root_node_id,
            child_id,
            layout_children,
        );
    });

    fn find_split_part_boxes(
        nodes: &mut crate::NodeTree,
        root_id: NodeId,
        split_id: NodeId,
        tail: bool,
        layout_children: &mut ThinVec<NodeId>,
    ) {
        let (part, nested) = split_inline_part(nodes, split_id, tail);
        if let (true, Some(nested)) = (tail, nested) {
            crate::util::ensure_stack(|| find_split_part_boxes(nodes, root_id, nested, true, layout_children));
        }
        for child_id in part {
            crate::util::ensure_stack(|| find_inline_layout_embedded_boxes_recursive(nodes, root_id, child_id, layout_children));
        }
        if let (false, Some(nested)) = (tail, nested) {
            crate::util::ensure_stack(|| find_split_part_boxes(nodes, root_id, nested, false, layout_children));
        }
    }

    fn flush_inline_pseudos_recursive(doc: &mut BaseDocument, node_id: NodeId) {
        doc.iter_children_mut(node_id, |child_id, doc| {
            // pyro: and the scroll pseudo-element boxes beside it (`scroll_markers`).
            if let Some((before, after)) = scroll_markers::siblings_of(&doc.nodes, node_id, &doc.nodes[child_id]) {
                for id in before.into_iter().chain(after) {
                    flush_pseudo_elements(doc, id);
                    let display = doc.nodes[id].display_style().unwrap_or(Display::inline());
                    if display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow {
                        crate::util::ensure_stack(|| flush_inline_pseudos_recursive(doc, id));
                    }
                }
            }
            flush_pseudo_elements(doc, child_id);
            // pyro: the child's display decides (it read its parent's, so the pseudo-elements
            // of an inline inside an inline were never made).
            let display = doc.nodes[child_id]
                .display_style()
                .unwrap_or(Display::inline());
            let do_recurse = match (display.outside(), display.inside()) {
                (DisplayOutside::None, DisplayInside::Contents) => true,
                (DisplayOutside::Inline, DisplayInside::Flow) => true,
                (_, _) => false,
            };
            if do_recurse {
                crate::util::ensure_stack(|| flush_inline_pseudos_recursive(doc, child_id));
            }
        });
    }

    /// pyro: with the scroll pseudo-element boxes beside the node (`scroll_markers`).
    fn find_inline_layout_embedded_boxes_recursive(
        nodes: &mut crate::NodeTree,
        parent_id: NodeId,
        node_id: NodeId,
        layout_children: &mut ThinVec<NodeId>,
    ) {
        match scroll_markers::siblings_of(nodes, parent_id, &nodes[node_id]) {
            None => find_inline_layout_embedded_boxes_of(nodes, parent_id, node_id, layout_children),
            Some((before, after)) => {
                for id in before.into_iter().chain(std::iter::once(node_id)).chain(after) {
                    find_inline_layout_embedded_boxes_of(nodes, parent_id, id, layout_children);
                }
            }
        }
        if let Some(ib) = nodes[node_id].interest_button() {
            find_inline_layout_embedded_boxes_of(nodes, parent_id, ib, layout_children);
        }
    }

    fn find_inline_layout_embedded_boxes_of(
        nodes: &mut crate::NodeTree,
        parent_id: NodeId,
        node_id: NodeId,
        layout_children: &mut ThinVec<NodeId>,
    ) {
        let node = &mut nodes[node_id];

        // Set layout_parent for node.
        node.layout_parent.set(Some(parent_id));

        match &node.data {
            NodeData::Element(element_data) | NodeData::AnonymousBlock(element_data) => {
                // if the input type is hidden, hide it
                if *element_data.name.local == *"input" {
                    if let Some("hidden") = element_data.attr(local_name!("type")) {
                        return;
                    }
                }

                let display = node.display_style().unwrap_or(Display::inline());

                if node.is_line_break() {
                    node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                    return;
                }

                match (display.outside(), display.inside()) {
                    (DisplayOutside::None, DisplayInside::None) => {
                        node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                    }
                    (DisplayOutside::None, DisplayInside::Contents) => {
                        node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                        // pyro: with its `::before` and `::after` (an inline-block one is a box).
                        iter_children_and_pseudos!(nodes[node_id], |child_id| {
                            crate::util::ensure_stack(|| find_inline_layout_embedded_boxes_recursive(
                                nodes,
                                parent_id,
                                child_id,
                                layout_children,
                            ));
                        });
                    }
                    (DisplayOutside::Inline, DisplayInside::Flow) => {
                        if is_inline_box(element_data) {
                            layout_children.push(node_id);
                        } else {
                            node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                            // pyro: an inline box is no inline root. One that was built as one (an
                            // inline-block made inline again) kept the flag, as only a box built as
                            // a container resets it, and a geometry query would read the box's own
                            // stale layout in place of its fragments (`Node::is_non_atomic_inline`).
                            // An initial letter box stays one.
                            if !node.flags.contains(NodeFlags::IS_INITIAL_LETTER_BOX) {
                                node.flags.remove(NodeFlags::IS_INLINE_ROOT);
                            }
                            // pyro: nor a math box (`layout::math`) once it is flattened into its
                            // container's inline layout.
                            node.flags.remove(NodeFlags::IS_MATH_BOX);
                            iter_children_and_pseudos!(nodes[node_id], |child_id| {
                                crate::util::ensure_stack(|| find_inline_layout_embedded_boxes_recursive(
                                    nodes,
                                    node_id,
                                    child_id,
                                    layout_children,
                                ));
                            });
                            // pyro: white space between its table parts goes (`table_fixup`).
                            if nodes[node_id].flags.contains(NodeFlags::ENCLOSES_TABLE_PARTS) {
                                nodes[node_id].flags.remove(NodeFlags::ENCLOSES_TABLE_PARTS);
                                super::table_fixup::mark_space_between_inline_table_parts(nodes, node_id);
                            }
                        }
                    }
                    // Inline box
                    (_, _) => {
                        let is_table_part = display.outside() == DisplayOutside::InternalTable
                            && !super::replaced::is_replaced_for_display_fixup(element_data);
                        // pyro: a table part in an inline box is in an anonymous inline table, a box
                        // of the inline content once, at its first part (`table_fixup`).
                        match is_table_part
                            .then(|| super::table_fixup::inline_table_of(nodes, node_id))
                            .flatten()
                        {
                            Some((table, true)) => layout_children.push(table),
                            Some((_, false)) => {}
                            None => layout_children.push(node_id),
                        }
                        // pyro: a table part in an inline box (`table_fixup`).
                        if is_table_part {
                            if let Some(parent) = nodes[node_id].parent {
                                nodes[parent].flags.insert(NodeFlags::ENCLOSES_TABLE_PARTS);
                            }
                        }
                    }
                };
            }
            NodeData::Comment { .. } | NodeData::Text(_) => {
                node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                node.flags.remove(NodeFlags::IS_SPACE_BETWEEN_TABLE_PARTS);
            }
            NodeData::Document(_) => unreachable!(),
        }
    }
}

/// Debug builds: an inline root that kept its inline layout (no `INLINE_CONTENT` on it or below
/// it) would build the same text, from the same text nodes, with the same inline boxes.
#[cfg(debug_assertions)]
fn assert_kept_inline_layout_is_current(doc: &mut BaseDocument, node_id: NodeId, kept: &TextLayout) {
    let mut fresh = TextLayout { first_letter: kept.first_letter.clone(), ..TextLayout::new() };
    let BaseDocument { nodes, layout_ctx, font_ctx, viewport, .. } = doc;
    let mut font_ctx = font_ctx.lock().unwrap();
    super::inline::build_inline_layout_into(nodes, layout_ctx, &mut font_ctx, &mut fresh, viewport.scale(), node_id);
    assert_eq!(fresh.text, kept.text, "inline root {node_id:?} kept a stale inline layout (text)");
    assert_eq!(fresh.text_nodes, kept.text_nodes, "inline root {node_id:?} kept a stale inline layout (text nodes)");
    assert_eq!(
        fresh.layout.inline_boxes().len(),
        kept.layout.inline_boxes().len(),
        "inline root {node_id:?} kept a stale inline layout (inline boxes)"
    );
    // The content widths kept with the shaped text (`TextLayout::text_content_widths`) go with
    // the kept layout: they must be what a build of the same content measures now.
    let widths = |t: &TextLayout| t.text_content_widths.map(|w| (w.min.to_bits(), w.max.to_bits()));
    assert_eq!(
        widths(&fresh),
        widths(kept),
        "inline root {node_id:?} kept stale content widths with its inline layout"
    );
}
