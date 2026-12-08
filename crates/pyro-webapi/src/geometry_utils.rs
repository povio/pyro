//! `GeometryUtils` (CSSOM View): `getBoxQuads()` and `convertQuad/Rect/PointFromNode()` of
//! `Element`, `Text`, `Document` and `CSSPseudoElement`. The methods are made in JS
//! (geometry_utils.js) from one native: [`info`], a node's boxes as the layout reports them, in
//! the coordinates of the document shared with the node it is measured against.
//!
//! Frames: a node and its `relativeTo` may sit in different documents of one frame tree. Both
//! are placed in the nearest document that has both in it (the document of whichever is
//! the ancestor, else their common ancestor), through the content box of each frame's owner
//! element. Only same-origin hops are made: a path through a document of another origin throws a
//! `SecurityError`, so a page cannot learn where a cross-origin frame sits or how big it is.
use std::rc::Rc;

use pyro_dom::layout::{GeometryBoxes, Metric};
use pyro_dom::{NodeId, NodeType};
use pyro_js::{Args, ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::node::{wrap_node, NodeData};
use crate::page::{FrameContainer, PageDom};
use crate::util::*;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "geometryUtils",
    source: include_str!("geometry_utils.js"),
    url: "pyro://internal/geometry_utils.js",
    natives: Some(natives),
};

/// The four methods of the mixin, on `Element`, `Text` and `Document`.
pub(crate) fn define<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.method("getBoxQuads", 0, |s, n, a| invoke(s, n, "getBoxQuads", &a));
    def.method("convertQuadFromNode", 2, |s, n, a| {
        a.require(2, "convertQuadFromNode")?;
        invoke(s, n, "convertQuadFromNode", &a)
    });
    def.method("convertRectFromNode", 2, |s, n, a| {
        a.require(2, "convertRectFromNode")?;
        invoke(s, n, "convertRectFromNode", &a)
    });
    def.method("convertPointFromNode", 2, |s, n, a| {
        a.require(2, "convertPointFromNode")?;
        invoke(s, n, "convertPointFromNode", &a)
    });
}

fn invoke<'s>(s: &Scope<'s>, n: &NodeData, name: &str, a: &Args<'s>) -> JsResult<Value<'s>> {
    let mut args = vec![wrap_node(s, n.page(), n.id)?.value()];
    args.extend((0..a.len()).map(|i| a.get(i)));
    MODULE.helper(s, n.page(), name, &args)
}

/// `CSSPseudoElement`'s methods (pseudo_element.js): `args` are the method name, the
/// pseudo-element object and the method's arguments.
pub(crate) fn invoke_from_pseudo<'s>(s: &Scope<'s>, args: &Args<'s>) -> JsResult<Value<'s>> {
    let name = dom_string(args.get(0))?;
    let rest: Vec<Value<'s>> = (1..args.len()).map(|i| args.get(i)).collect();
    let page = crate::target::page_of(s)?;
    MODULE.helper(s, &page, &name, &rest)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let api = s.object();
    let measure = s.function("info", |s, _, args| info(s, args.get(0), args.get(1)))?;
    api.set_atom("info", measure.value())?;
    Ok(api)
}

/// A GeometryNode: a node, or the `::before` (`pseudo` 1) or `::after` (2) of an element. Any
/// other pseudo-element has no geometry here (`pseudo` 0xff).
struct Target {
    page: Rc<PageDom>,
    id: NodeId,
    pseudo: u8,
    argument: Option<String>,
}

/// `value` as a GeometryNode; `None` when it is none (a TypeError for the caller).
fn describe<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Option<Target>> {
    if let Some((page, id)) = crate::node_from_value(s, value) {
        let kind = page.dom.borrow().node_type(id).js()?;
        return Ok(matches!(kind, NodeType::Element | NodeType::Text | NodeType::CDataSection | NodeType::Document)
            .then_some(Target { page, id, pseudo: 0, argument: None }));
    }
    if !value.is_object() {
        return Ok(None);
    }
    let here = crate::target::page_of(s)?;
    let parts = crate::pseudo_element::MODULE.helper(s, &here, "geometryNode", &[value])?;
    let Some(parts) = parts.as_object() else { return Ok(None) };
    let Some((page, id)) = crate::node_from_value(s, parts.get_index(0)?) else { return Ok(None) };
    let arg_val = parts.get_index(2)?;
    let argument = if arg_val.is_null() || arg_val.is_undefined() { None } else { Some(arg_val.to_string()?) };
    Ok(Some(Target { page, id, pseudo: parts.get_index(1)?.to_number()? as u8, argument }))
}

/// Whether two documents can script each other (same origin, and the same agent cluster: documents
/// of one origin under different Document-Isolation-Policies cannot, as `frames_same_origin`
/// answers for frame access).
pub(crate) fn same_origin(a: &PageDom, b: &PageDom) -> bool {
    a.origin_key() == b.origin_key()
        && a.agent_cluster() == b.agent_cluster()
        && (a.document_isolation() != 0) == (b.document_isolation() != 0)
}

/// A map from a document's client coordinates to its parent's: `(u, v)` is placed at
/// `o + u * a + v * b`.
#[derive(Clone, Copy)]
struct Affine {
    a: (f64, f64),
    b: (f64, f64),
    o: (f64, f64),
}

impl Affine {
    const IDENTITY: Affine = Affine { a: (1.0, 0.0), b: (0.0, 1.0), o: (0.0, 0.0) };
    fn apply(&self, (u, v): (f64, f64)) -> (f64, f64) {
        (self.o.0 + u * self.a.0 + v * self.b.0, self.o.1 + u * self.a.1 + v * self.b.1)
    }
    /// The map that does `self` first, then `outer`.
    fn then(&self, outer: &Affine) -> Affine {
        Affine {
            a: (outer.a.0 * self.a.0 + outer.b.0 * self.a.1, outer.a.1 * self.a.0 + outer.b.1 * self.a.1),
            b: (outer.a.0 * self.b.0 + outer.b.0 * self.b.1, outer.a.1 * self.b.0 + outer.b.1 * self.b.1),
            o: outer.apply(self.o),
        }
    }
}

/// The documents from `page` up to the top-level one, each with the frame owner element that
/// shows it in the next. `None` for a document not shown in a page.
fn frame_chain(page: &Rc<PageDom>) -> Option<Vec<(Rc<PageDom>, Option<NodeId>)>> {
    let mut chain = Vec::new();
    let mut current = page.clone();
    loop {
        match current.container() {
            FrameContainer::Top => {
                chain.push((current, None));
                return Some(chain);
            }
            FrameContainer::Frame(parent, owner) => {
                chain.push((current, Some(owner)));
                current = parent;
            }
            FrameContainer::Detached => return None,
        }
    }
}

/// The map from the client coordinates of `child` to those of `parent`, which shows it in the
/// frame element `owner`: through the owner's content box, transforms included.
fn hop(parent: &Rc<PageDom>, child: &Rc<PageDom>, owner: NodeId) -> Option<Affine> {
    let placement = child.frame_viewport_placement();
    let (fx, fy) = placement.map_or((0.0, 0.0), |(fx, fy, _, _)| (fx, fy));
    let layout = parent.layout();
    let dom = parent.dom.borrow();
    let boxes = layout.geometry_boxes(&dom, owner)?;
    let q = boxes.quads.first()?;
    let (w, h) = boxes.size;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let a = ((q[2] - q[0]) / w, (q[3] - q[1]) / w);
    let b = ((q[6] - q[0]) / h, (q[7] - q[1]) / h);
    let (ox, oy) = layout.content_offset(&dom, owner).unwrap_or((0.0, 0.0));
    let (ox, oy) = (ox + fx, oy + fy);
    Some(Affine { a, b, o: (q[0] + a.0 * ox + b.0 * oy, q[1] + a.1 * ox + b.1 * oy) })
}

/// `target`'s boxes in its own document's client coordinates.
fn boxes_of(target: &Target) -> Option<GeometryBoxes> {
    let layout = target.page.layout();
    let dom = target.page.dom.borrow();
    match dom.node_type(target.id).ok()? {
        NodeType::Document => {
            // The layout viewport, without scrollbars (`documentElement.clientWidth`).
            let root = dom.document_element(target.id).ok().flatten()?;
            let (w, h) = (layout.metric_css(&dom, root, Metric::ClientWidth), layout.metric_css(&dom, root, Metric::ClientHeight));
            Some(GeometryBoxes { quads: vec![[0.0, 0.0, w, 0.0, w, h, 0.0, h]], border: [0.0; 4], padding: [0.0; 4], margin: [0.0; 4], size: (w, h), inline: false })
        }
        NodeType::Element if target.pseudo == 0 => layout.geometry_boxes(&dom, target.id),
        NodeType::Element => layout.pseudo_geometry_boxes_with_arg(&dom, target.id, target.pseudo, target.argument.as_deref()),
        _ => {
            let rects = layout.text_range_rects(&dom, target.id, 0, u32::MAX);
            let first = rects.first()?;
            Some(GeometryBoxes {
                quads: rects.iter().map(|r| [r.x, r.y, r.x + r.width, r.y, r.x + r.width, r.y + r.height, r.x, r.y + r.height]).collect(),
                border: [0.0; 4],
                padding: [0.0; 4],
                margin: [0.0; 4],
                size: (first.width, first.height),
                inline: true,
            })
        }
    }
}

fn numbers<'s>(s: &Scope<'s>, values: &[f64]) -> JsResult<Value<'s>> {
    let items: Vec<Value<'s>> = values.iter().map(|&v| s.number(v)).collect();
    Ok(s.array(&items)?.value())
}

/// `info(node, other)`: `node`'s boxes in the client coordinates of the document that holds
/// both it and `other` (`node`'s own document when `other` is undefined), as
/// `{quads, border, padding, margin, w, h, inline}` (`quads` of eight numbers each; the edge
/// arrays are top, right, bottom, left); null when `node` has no box. A frame path through a
/// document of another origin throws `SecurityError`.
fn info<'s>(s: &Scope<'s>, node: Value<'s>, other: Value<'s>) -> JsResult<Value<'s>> {
    let not_geometry_node = || JsError::Type("The provided value is not of type 'GeometryNode'.".into());
    let node = describe(s, node)?.ok_or_else(not_geometry_node)?;
    let other = if other.is_undefined() { None } else { Some(describe(s, other)?.ok_or_else(not_geometry_node)?) };
    let (Some(chain), other_chain) = (frame_chain(&node.page), other.as_ref().map(|o| frame_chain(&o.page))) else {
        return Ok(s.null());
    };
    // The document both are shown in, nearest first.
    let (own, shared) = match &other_chain {
        None => (0, None),
        Some(None) => return Ok(s.null()),
        Some(Some(other_chain)) => {
            let found = chain.iter().enumerate().find_map(|(i, (page, _))| {
                other_chain.iter().position(|(o, _)| o.id() == page.id()).map(|j| (i, j))
            });
            let Some((i, j)) = found else {
                // Two frame trees: nothing relates them, and a page of another origin must not
                // learn from the error that its node is in one.
                return Err(if other.as_ref().is_some_and(|o| same_origin(&node.page, &o.page)) {
                    JsError::dom("NotFoundError", "The nodes are not in the same frame tree.")
                } else {
                    JsError::dom("SecurityError", "Geometry across a cross-origin frame is not available.")
                });
            };
            (i, Some((j, other_chain)))
        }
    };
    // Same-origin hops only, on both paths (the other node's too: an answer would tell this
    // node's page where a cross-origin frame is).
    let origin_hops = |path: &[(Rc<PageDom>, Option<NodeId>)], upto: usize| {
        path[..upto].iter().zip(&path[1..=upto]).all(|((child, _), (parent, _))| same_origin(child, parent))
    };
    if !origin_hops(&chain, own) || shared.is_some_and(|(j, path)| !origin_hops(path, j)) {
        return Err(JsError::dom("SecurityError", "Geometry across a cross-origin frame is not available."));
    }
    // Up to date: every document on the way, outermost first (a frame element moved or resized
    // by a style change moves what it shows), and each node's own style (the contents of a
    // `content-visibility: hidden` box are only updated for a query about them).
    if let Some((j, path)) = shared {
        for (k, (page, _)) in path.iter().take(j + 1).enumerate().rev() {
            crate::animation_events::layout_flush(page, if k == 0 { other.as_ref().map_or(page.document(), |o| o.id) } else { page.document() });
        }
    }
    for (k, (page, _)) in chain.iter().take(own + 1).enumerate().rev() {
        crate::animation_events::layout_flush(page, if k == 0 { node.id } else { page.document() });
    }
    let Some(boxes) = boxes_of(&node) else { return Ok(s.null()) };
    let mut to_shared = Affine::IDENTITY;
    for k in 0..own {
        let Some(step) = hop(&chain[k + 1].0, &chain[k].0, chain[k].1.expect("a nested frame has an owner")) else { return Ok(s.null()) };
        to_shared = to_shared.then(&step);
    }
    let mut quads = pyro_js::RootedVec::new();
    for q in &boxes.quads {
        let mut mapped = [0.0; 8];
        for i in 0..4 {
            (mapped[2 * i], mapped[2 * i + 1]) = to_shared.apply((q[2 * i], q[2 * i + 1]));
        }
        quads.push(s, numbers(s, &mapped)?);
    }
    let result = s.object();
    result.set_atom("quads", s.array(&quads.iter(s).collect::<Vec<_>>())?.value())?;
    result.set_atom("border", numbers(s, &boxes.border)?)?;
    result.set_atom("padding", numbers(s, &boxes.padding)?)?;
    result.set_atom("margin", numbers(s, &boxes.margin)?)?;
    result.set_atom("w", s.number(boxes.size.0))?;
    result.set_atom("h", s.number(boxes.size.1))?;
    result.set_atom("inline", s.boolean(boxes.inline))?;
    Ok(result.value())
}
