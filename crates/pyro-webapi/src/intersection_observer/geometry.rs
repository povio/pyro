use super::*;

/// Inclusive edges: a zero-area intersection can still be intersecting.
fn clip(rect: Rect, bounds: Rect, x: bool, y: bool) -> Option<Rect> {
    let left = if x { rect.left().max(bounds.left()) } else { rect.left() };
    let right = if x { rect.right().min(bounds.right()) } else { rect.right() };
    let top = if y { rect.top().max(bounds.top()) } else { rect.top() };
    let bottom = if y { rect.bottom().min(bounds.bottom()) } else { rect.bottom() };
    // Keep an uncut dimension rather than subtracting its translated endpoints:
    // cancellation can otherwise turn full containment into a ratio just below 1.
    let width = if left == rect.left() && right == rect.right() { rect.width } else { right - left };
    let height = if top == rect.top() && bottom == rect.bottom() { rect.height } else { bottom - top };
    (left <= right && top <= bottom).then_some(Rect { x: left, y: top, width, height })
}
/// Clips `rect` (client coordinates of `node`'s document) by the overflow
/// clips of `node`'s ancestors below `root` (HTML "compute the intersection",
/// step 3).
fn clip_by_ancestors(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, node: NodeId, root: Option<NodeId>, rect: Rect, margin: &[options::Margin; 4]) -> Option<Rect> {
    // The target's own `clip-path` clips it too (WPT clip-path-animation).
    let clipped = |shape: Option<Option<Rect>>, rect: Rect| match shape {
        None => Some(rect),
        Some(None) => None,
        Some(Some(shape)) => clip(rect, options::expand(shape, margin), true, true),
    };
    let mut intersection = clipped(clip_path_box(dom, layout, node), rect);
    let mut ancestor = dom.parent_element(node).ok().flatten();
    while let (Some(node), Some(rect)) = (ancestor, intersection) {
        if Some(node) == root {
            break;
        }
        // A `clip-path` clips the element and everything in it; its shape is expanded by the scroll
        // margin as a scroll container's clip is (WPT scroll-margin-clip-path).
        if let Some(shape) = clip_path_box(dom, layout, node) {
            intersection = clipped(Some(shape), rect);
            ancestor = dom.parent_element(node).ok().flatten();
            // (An element with a `clip-path` may clip its overflow as well: go on with it below.)
            let Some(rect) = intersection else { break };
            if !layout.is_root_container(dom, node) {
                let axes = layout.style().overflow_clip_axes(dom, node);
                if axes.x || axes.y {
                    intersection = clip_overflow(dom, layout, node, rect, margin, axes.x, axes.y);
                }
            }
            continue;
        }
        // Root containers propagate scrolling to the viewport in this layout.
        if !layout.is_root_container(dom, node) {
            let axes = layout.style().overflow_clip_axes(dom, node);
            if axes.x || axes.y {
                intersection = clip_overflow(dom, layout, node, rect, margin, axes.x, axes.y);
            }
        }
        ancestor = dom.parent_element(node).ok().flatten();
    }
    intersection
}

/// `rect` clipped by `node`'s overflow clip, the padding box (or `overflow-clip-margin` box for
/// `overflow: clip`) expanded by `margin`.
fn clip_overflow(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, node: NodeId, rect: Rect, margin: &[options::Margin; 4], x: bool, y: bool) -> Option<Rect> {
    let b = layout.overflow_clip_rect(dom, node);
    clip(rect, options::expand(b, margin), x, y)
}

/// The bounding box of an `inset()` `clip-path` of `el` (CSS Masking § 3, the border box as its
/// reference box; a `round` does not change the box), or of the clip path an SVG element names, in
/// client coordinates; `Some(None)` clips everything away. Other shapes and `none` clip nothing here.
fn clip_path_box(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, el: NodeId) -> Option<Option<Rect>> {
    // (No serialization for the many elements that have none.)
    if !layout.has_clip_path(dom, el) {
        return None;
    }
    // An SVG element's `clip-path: url(#clipPath)`: the box of that clip path (WPT
    // svg-clipped-rect-target).
    if dom.element(el).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg)) {
        return layout.svg_clip_path_rect(dom, el).map(Some);
    }
    let value = layout.computed_style_value(dom, el, "clip-path");
    let inner = value.trim().strip_prefix("inset(")?;
    let (args, rest) = inner.split_once(')')?;
    if !matches!(rest.trim(), "" | "border-box") {
        return None;
    }
    let args = args.split(" round").next()?;
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let reference = layout.bounding_client_rect(dom, el);
    let length = |token: &str, size: f64| -> Option<f64> {
        match token.strip_suffix('%') {
            Some(percent) => percent.parse::<f64>().ok().map(|p| p * size / 100.0),
            None => token.strip_suffix("px")?.parse().ok(),
        }
    };
    let (vertical, horizontal) = (reference.height, reference.width);
    let (top, right, bottom, left) = match tokens.as_slice() {
        [a] => (length(a, vertical)?, length(a, horizontal)?, length(a, vertical)?, length(a, horizontal)?),
        [a, b] => (length(a, vertical)?, length(b, horizontal)?, length(a, vertical)?, length(b, horizontal)?),
        [a, b, c] => (length(a, vertical)?, length(b, horizontal)?, length(c, vertical)?, length(b, horizontal)?),
        [a, b, c, d] => (length(a, vertical)?, length(b, horizontal)?, length(c, vertical)?, length(d, horizontal)?),
        _ => return None,
    };
    // (Insets that cross over leave an empty box: it clips everything away.)
    let (width, height) = (reference.width - left - right, reference.height - top - bottom);
    if width < 0.0 || height < 0.0 {
        return Some(None);
    }
    Some(Some(Rect { x: reference.x + left, y: reference.y + top, width, height }))
}

/// Whether `root` is in the containing block chain of `target` (IntersectionObserver
/// "compute the intersection": otherwise the target does not intersect). An absolutely
/// positioned box skips to its nearest positioned (or transformed) ancestor; a fixed one
/// has the viewport as its containing block.
fn in_containing_block_chain(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, root: NodeId, target: NodeId) -> bool {
    // The containing block of an absolute box: a positioned ancestor or one that contains fixed boxes
    // (a transform, perspective, filter, `contain: layout | paint`, or `will-change` of those: a table
    // root with `will-change: transform` is one though its transform computes to none).
    let contains_absolute = |el: NodeId| layout.style().computed(dom, el).is_some_and(|c| c.contains_absolute);
    let contains_fixed = |el: NodeId| layout.style().computed(dom, el).is_some_and(|c| c.contains_fixed);
    let mut current = target;
    loop {
        let Some(mut parent) = dom.parent_element(current).ok().flatten() else { return false };
        match layout.computed_style_value(dom, current, "position").trim() {
            // A fixed box's containing block is the viewport unless an ancestor contains fixed boxes.
            "fixed" => {
                while !contains_fixed(parent) {
                    let Some(next) = dom.parent_element(parent).ok().flatten() else { return false };
                    parent = next;
                }
            }
            "absolute" => {
                while !contains_absolute(parent) {
                    let Some(next) = dom.parent_element(parent).ok().flatten() else { return false };
                    parent = next;
                }
            }
            _ => {}
        }
        if parent == root {
            return true;
        }
        current = parent;
    }
}

fn viewport(page: &PageDom, dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout) -> Rect {
    let gutters = if dom.frame_scrolling_disabled(page.document()) {
        [0.0; 4]
    } else {
        layout.synced_geometry_source(dom).and_then(|source| source.viewport_gutters()).unwrap_or_default()
    };
    scrollport(layout.inner_width(), layout.inner_height(), gutters)
}

fn scrollport(width: u32, height: u32, [left, top, right, bottom]: [f64; 4]) -> Rect {
    Rect { x: left, y: top, width: (width as f64 - left - right).max(0.0), height: (height as f64 - top - bottom).max(0.0) }
}

fn geometry(bounds: Rect, target_rect: Rect, intersection: Option<Rect>) -> Geometry {
    let intersecting = intersection.is_some();
    let rect = intersection.unwrap_or_default();
    let area = target_rect.width * target_rect.height;
    let ratio = if area > 0.0 {
        (rect.width * rect.height / area).clamp(0.0, 1.0)
    } else if intersecting {
        1.0
    } else {
        0.0
    };
    Geometry { bounds, target: target_rect, intersection: rect, intersecting, ratio, visible: false, bounds_null: false }
}

/// Whether `target` is in a document of its own that is not shown (not the page's document, and not
/// connected to it).
pub(super) fn in_detached_document(target_page: &PageDom, target: NodeId) -> bool {
    let dom = target_page.dom.borrow();
    !dom.is_connected(target).unwrap_or(false)
        && dom.node_document(target).ok().is_some_and(|doc| doc != target_page.document())
}

/// The observation of `target` (of `target_page`'s document) by an observer
/// of `page`'s document.
///
/// With an explicit root, only a target of the root's document can
/// intersect. The implicit root is the top-level document's viewport: a
/// target in a child frame's document is clipped by its own viewport, then
/// by each frame's owner element (its content box and the owner's clipping
/// ancestors) on the way up, and the intersection is reported in the
/// target document's coordinates (IntersectionObserver "compute the
/// intersection"). A document no longer shown in a page intersects nothing.
pub(super) fn measure(page: &PageDom, options: &options::Options, target_page: &PageDom, target: NodeId) -> Geometry {
    let (mut geometry, frames) = measure_geometry(page, options, target_page, target);
    geometry.visible =
        options.track_visibility && geometry.intersecting && is_visible(target_page, target, geometry.intersection, &frames);
    geometry
}

/// A frame the target's document is shown in: the parent document, the frame's owner element in it,
/// and where the target document's origin is in the parent's client coordinates.
struct FrameHop {
    page: Rc<PageDom>,
    owner: NodeId,
    offset: (f64, f64),
}

/// Whether a tracked target is "visible" (IntersectionObserver v2): no opacity below 1, filter
/// or transform other than a 2D translation on it or an ancestor (in its document and in the
/// documents it is framed in), and the hit test inside its intersection finds it (or a
/// descendant) at the centre and the quarter points, in its document and in each document above
/// (an element of the parent that is over the frame occludes what is in it). Occlusion that only
/// paints (box-shadow, filters, 3D z-order) cannot be seen by a hit test.
fn is_visible(page: &PageDom, target: NodeId, intersection: Rect, frames: &[FrameHop]) -> bool {
    let covered = |dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, rect: Rect, owner: NodeId| {
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return false;
        }
        ![
            (0.5, 0.5),
            (0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75),
            (0.5, 0.05), (0.5, 0.95), (0.05, 0.5), (0.95, 0.5),
        ].into_iter().all(|(fx, fy)| {
            let (x, y) = (rect.x + rect.width * fx, rect.y + rect.height * fy);
            // A point the hit test cannot answer for (outside the viewport) does not count as covered,
            // nor does one over an element that paints nothing (opacity 0, visibility hidden).
            layout.element_from_point_for_occlusion(dom, x, y).map_or(true, |hit| {
                hit == owner || dom.contains(owner, hit).unwrap_or(false) || !paints(dom, layout, hit)
            })
        })
    };
    {
        let dom = page.dom.borrow();
        let layout = page.layout();
        if crate::html_in_canvas::owner_canvas(&dom, target).is_some()
            || has_visual_effects(&dom, &layout, target)
            || covered(&dom, &layout, intersection, target)
            || shadowed(page, &dom, &layout, target, intersection)
        {
            return false;
        }
    }
    frames.iter().all(|hop| {
        let dom = hop.page.dom.borrow();
        let layout = hop.page.layout();
        let rect = Rect { x: intersection.x + hop.offset.0, y: intersection.y + hop.offset.1, ..intersection };
        !has_visual_effects(&dom, &layout, hop.owner)
            && !covered(&dom, &layout, rect, hop.owner)
            && !shadowed(&hop.page, &dom, &layout, hop.owner, rect)
    })
}

/// Whether `el` paints anything: not at opacity 0 (itself or an ancestor), not `visibility: hidden`.
fn paints(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, el: NodeId) -> bool {
    if matches!(layout.computed_style_value(dom, el, "visibility").trim(), "hidden" | "collapse") {
        return false;
    }
    let mut node = Some(el);
    while let Some(n) = node {
        if layout.computed_style_value(dom, n, "opacity").trim().parse::<f64>().is_ok_and(|o| o == 0.0) {
            return false;
        }
        node = dom.parent_element(n).ok().flatten();
    }
    true
}

/// How many elements of a document the occluder scan reads, and how many shadowed ones it keeps: a
/// large document pays for one pass per layout change of a page with a tracking observer, no more.
const OCCLUDER_SCAN: usize = 20_000;
const OCCLUDERS_KEPT: usize = 256;

/// The elements of `page`'s document that paint outside their box, with those rects (tree order), as
/// of the current layout; kept until it changes. Only a page that observes with `trackVisibility`
/// ever asks.
fn occluders(page: &PageDom, dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout) -> Rc<Vec<(NodeId, Vec<Rect>)>> {
    let key = layout.observation_stamp(dom);
    if let Some((cached, list)) = page.intersections.occluders.borrow().as_ref() {
        if *cached == key {
            return list.clone();
        }
    }
    let doc = page.document();
    let mut found = Vec::new();
    let (mut scanned, mut node) = (0, dom.first_child(doc).ok().flatten());
    while let Some(n) = node {
        if dom.element(n).is_ok() {
            if scanned >= OCCLUDER_SCAN || found.len() >= OCCLUDERS_KEPT {
                break;
            }
            scanned += 1;
            let rects = layout.shadow_rects(dom, n);
            if !rects.is_empty() {
                found.push((n, rects));
            }
        }
        // The next element in tree order.
        node = match dom.first_child(n).ok().flatten() {
            Some(child) => Some(child),
            None => {
                let mut up = n;
                loop {
                    if let Some(next) = dom.next_sibling(up).ok().flatten() {
                        break Some(next);
                    }
                    match dom.parent(up).ok().flatten() {
                        Some(parent) if parent != doc => up = parent,
                        _ => break None,
                    }
                }
            }
        };
    }
    page.intersections.occluder_scanned.set(page.intersections.occluder_scanned.get() + scanned as u64);
    let list = Rc::new(found);
    *page.intersections.occluders.borrow_mut() = Some((key, list.clone()));
    list
}

/// Whether what an element after `target` paints outside its box (an outset shadow, a drop shadow, the
/// shadow of its text) reaches over `intersection`: occlusion no hit test sees (WPT v2 `box-shadow`,
/// `border-radius-shadow-occlusion`, the SVG filter pages). An element is taken for painted after
/// the target when it follows it in tree order and is not in its subtree or above it, and has no
/// negative `z-index`: a stacking order the page sets otherwise is not looked at.
fn shadowed(page: &PageDom, dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, target: NodeId, intersection: Rect) -> bool {
    if intersection.width <= 0.0 || intersection.height <= 0.0 {
        return false;
    }
    let list = occluders(page, dom, layout);
    list.iter().any(|(el, rects)| {
        rects.iter().any(|r| {
            r.x < intersection.right() && intersection.x < r.right() && r.y < intersection.bottom() && intersection.y < r.bottom()
        }) && *el != target
            && !dom.contains(*el, target).unwrap_or(true)
            && !dom.contains(target, *el).unwrap_or(true)
            && dom.compare_document_position(target, *el).is_ok_and(|p| p & pyro_dom::position::FOLLOWING != 0)
            && !layout.computed_style_value(dom, *el, "z-index").trim().parse::<i64>().is_ok_and(|z| z < 0)
            && paints(dom, layout, *el)
    })
}

/// An opacity below 1, a filter, or a transform other than a 2D translation on `el` or an ancestor.
fn has_visual_effects(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, target: NodeId) -> bool {
    let mut node = Some(target);
    while let Some(el) = node {
        let value = |name: &str| layout.computed_style_value(dom, el, name);
        let opacity = value("opacity");
        if !opacity.is_empty() && opacity.parse::<f64>().map_or(false, |o| o != 1.0) {
            return true;
        }
        if ["filter", "rotate", "scale"].into_iter().any(|name| !matches!(value(name).trim(), "" | "none")) {
            return true;
        }
        let transform = value("transform");
        let transform = transform.trim();
        if !matches!(transform, "" | "none") {
            let numbers: Option<Vec<f64>> = transform
                .strip_prefix("matrix(")
                .and_then(|rest| rest.strip_suffix(')'))
                .map(|list| list.split(',').filter_map(|n| n.trim().parse().ok()).collect());
            // matrix(a, b, c, d, tx, ty) with the linear part the identity: a translation.
            if !numbers.is_some_and(|n| n.len() == 6 && n[0] == 1.0 && n[1] == 0.0 && n[2] == 0.0 && n[3] == 1.0) {
                return true;
            }
        }
        node = dom.parent_element(el).ok().flatten();
    }
    false
}

/// `getBoundingClientRect()`, and for an SVG shape the rect it paints: half its stroke lies outside
/// its geometry, which the bounding rect leaves out and Chromium's observed rect has (WPT
/// svg-stroke-change).
fn painted_rect(dom: &pyro_dom::Dom, layout: &pyro_dom::layout::Layout, el: NodeId) -> Rect {
    let rect = layout.bounding_client_rect(dom, el);
    let is_shape = dom.element(el).is_ok_and(|e| {
        e.name.ns == markup5ever::ns!(svg)
            && matches!(&*e.name.local, "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path")
    });
    if !is_shape || matches!(layout.computed_style_value(dom, el, "stroke").trim(), "" | "none") {
        return rect;
    }
    let width = layout.computed_style_value(dom, el, "stroke-width");
    let width = width.trim().strip_suffix("px").unwrap_or(width.trim()).parse::<f64>().unwrap_or(0.0);
    if !(width > 0.0) {
        return rect;
    }
    // The stroke is in user units: scaled as the shape is by a `viewBox` or a transform.
    let bbox = pyro_dom::svg_geometry::bbox(dom, layout.style(), el);
    let scale = if bbox.width > 0.0 {
        rect.width / bbox.width
    } else if bbox.height > 0.0 {
        rect.height / bbox.height
    } else {
        1.0
    };
    let half = width * scale / 2.0;
    Rect { x: rect.x - half, y: rect.y - half, width: rect.width + 2.0 * half, height: rect.height + 2.0 * half }
}

fn measure_geometry(_page: &PageDom, options: &options::Options, target_page: &PageDom, target: NodeId) -> (Geometry, Vec<FrameHop>) {
    let dom = target_page.dom.borrow();
    let layout = target_page.layout();
    let connected = dom.is_connected(target).unwrap_or(false);
    let target_rect = if connected { painted_rect(&dom, &layout, target) } else { Rect::default() };
    // (Contents an ancestor's `content-visibility` skips are not rendered: not intersecting.)
    let visible = connected && layout.is_visible(&dom, target) && !layout.style().in_ancestors_skipped_contents(&dom, target);
    if let Some(root_lease) = options.root.as_ref() {
        let root = root_lease.id;
        // The root's own document (an explicit root may belong to another document than the observer).
        let Some(root_page) = root_lease.page.upgrade() else { return (geometry(Rect::default(), target_rect, None), Vec::new()) };
        let same_document = target_page.id() == root_page.id();
        // A Document root is its viewport.
        let root_is_document = dom.node_type(root).ok() == Some(pyro_dom::NodeType::Document);
        let root_rect = match (same_document, root_is_document) {
            (true, true) => viewport(target_page, &dom, &layout),
            (true, false) => layout.observer_root_rect(&dom, root),
            (false, true) => viewport(&root_page, &root_page.dom.borrow(), &root_page.layout()),
            (false, false) => {
                let pdom = root_page.dom.borrow();
                root_page.layout().observer_root_rect(&pdom, root)
            }
        };
        let bounds = options::expand(root_rect, &options.margin);
        let valid = same_document
            && visible
            && root != target
            && dom.contains(root, target).unwrap_or(false)
            && (root_is_document || in_containing_block_chain(&dom, &layout, root, target))
            && (root_is_document || (dom.is_connected(root).unwrap_or(false) && layout.is_visible(&dom, root)));
        let intersection = valid
            .then(|| clip_by_ancestors(&dom, &layout, target, Some(root), target_rect, &options.scroll_margin))
            .flatten()
            .and_then(|rect| clip(rect, bounds, true, true));
        // A target that is not rendered, or that this root cannot contain (a removed one, one in
        // another document: its own rect is empty then too), reports an empty root rect (WPT
        // remove-element, cross-document-root).
        let target_rect = if same_document { target_rect } else { Rect::default() };
        return (geometry(if valid { bounds } else { Rect::default() }, target_rect, intersection), Vec::new());
    }
    let document = target_page.document();
    let in_document = dom.node_document(target).ok() == Some(document);
    let rendered = visible && in_document;
    let mut intersection = rendered
        .then(|| clip_by_ancestors(&dom, &layout, target, None, target_rect, &options.scroll_margin))
        .flatten();
    // Up through the frames, in the coordinates of each document in turn.
    let (mut dx, mut dy) = (0.0, 0.0);
    let mut container = target_page.container();
    let mut current_viewport = viewport(target_page, &dom, &layout);
    drop(layout);
    drop(dom);
    let mut holds: Vec<Rc<PageDom>> = Vec::new();
    let mut hops: Vec<FrameHop> = Vec::new();
    // A document's own viewport is a scroll container too: the scroll margin expands it (WPT
    // scroll-and-root-margin, scroll-margin-iframe). Not for a lazy load, whose margin is the one,
    // and not past a cross-origin-domain ancestor frame boundary (WPT scroll-margin-propagation).
    let zero_margin: [options::Margin; 4] = [options::Margin::default(); 4];
    let mut same_origin_scroll_margin = true;
    let scrolled = |viewport: Rect, apply: bool| {
        if options.lazy || !apply { viewport } else { options::expand(viewport, &options.scroll_margin) }
    };
    let same_origin_domain = |a: &PageDom, b: &PageDom| -> bool {
        if (a.document_isolation() != 0) != (b.document_isolation() != 0) {
            return false;
        }
        match (a.document_domain(), b.document_domain()) {
            (Some(da), Some(db)) => {
                let oa = a.origin_key();
                let ob = b.origin_key();
                let sa = oa.split_once("://").map(|(s, _)| s);
                let sb = ob.split_once("://").map(|(s, _)| s);
                sa.is_some() && sa == sb && da == db
            }
            (None, None) => a.origin_key() == b.origin_key(),
            _ => false,
        }
    };
    let (bounds, bounds_null) = loop {
        match container {
            crate::page::FrameContainer::Top => {
                // A target of another origin than the top document sees no root margin and no root
                // rect (IntersectionObserver "compute the intersection": rootBounds is null).
                let cross_origin = !options.lazy && holds.last().is_some_and(|top| top.origin_key() != target_page.origin_key());
                let bounds = if cross_origin { current_viewport } else { options::expand(current_viewport, &options.margin) };
                // (The scroll margin adds to the root margin: WPT scroll-and-root-margin.)
                intersection = intersection.and_then(|rect| clip(rect, scrolled(bounds, same_origin_scroll_margin), true, true));
                // A target that is not rendered has an empty root rect (WPT display-none).
                break if rendered { (bounds, cross_origin) } else { (Rect::default(), false) };
            }
            crate::page::FrameContainer::Detached => {
                intersection = None;
                break (Rect::default(), false);
            }
            crate::page::FrameContainer::Frame(parent, owner) => {
                intersection = intersection.and_then(|rect| clip(rect, scrolled(current_viewport, same_origin_scroll_margin), true, true));
                same_origin_scroll_margin &= same_origin_domain(&parent, target_page);
                let scroll_margin = if same_origin_scroll_margin { &options.scroll_margin } else { &zero_margin };
                let child_svg_dims = {
                    let child = holds.last().map_or(target_page, |p| &**p);
                    child.dom.try_borrow().ok().and_then(|cdom| {
                        pyro_dom::layout::Layout::svg_document_intrinsic_dims(&cdom, child.document())
                    })
                };
                let pdom = parent.dom.borrow();
                let playout = parent.layout();
                let owner_rect = playout.bounding_client_rect(&pdom, owner);
                let (ox, oy) = playout.content_offset(&pdom, owner).unwrap_or((0.0, 0.0));
                let (w, h) = playout.content_size(&pdom, owner).unwrap_or((0.0, 0.0));
                let (fx, fy) = child_svg_dims
                    .and_then(|dims| playout.svg_subdoc_placement(&pdom, owner, dims))
                    .map_or((0.0, 0.0), |(fx, fy, _, _)| (fx, fy));
                let (x, y) = (owner_rect.x + ox + fx, owner_rect.y + oy + fy);
                dx += x;
                dy += y;
                if let Some(quad) = playout.box_quads(&pdom, owner).filter(|q| q.transformed && q.width > 0.0 && q.height > 0.0) {
                    let b = quad.border;
                    // Shoelace area of the projected border quad: a perpendicular 3D transform
                    // (e.g. rotateX(90deg)) collapses the quad to a line of zero area.
                    let area = 0.5 * (
                        (b[0] * b[3] - b[2] * b[1])
                        + (b[2] * b[5] - b[4] * b[3])
                        + (b[4] * b[7] - b[6] * b[5])
                        + (b[6] * b[1] - b[0] * b[7])
                    ).abs();
                    if !area.is_finite() || area <= 1e-4 {
                        intersection = None;
                    } else {
                        let map_rect = |r: Rect, off_x: f64, off_y: f64| -> Rect {
                            let u0 = (off_x + r.left()) / quad.width;
                            let u1 = (off_x + r.right()) / quad.width;
                            let v0 = (off_y + r.top()) / quad.height;
                            let v1 = (off_y + r.bottom()) / quad.height;
                            let pt = |u: f64, v: f64| -> (f64, f64) {
                                let w0 = (1.0 - u) * (1.0 - v);
                                let w1 = u * (1.0 - v);
                                let w2 = u * v;
                                let w3 = (1.0 - u) * v;
                                (
                                    w0 * b[0] + w1 * b[2] + w2 * b[4] + w3 * b[6],
                                    w0 * b[1] + w1 * b[3] + w2 * b[5] + w3 * b[7],
                                )
                            };
                            let pts = [pt(u0, v0), pt(u1, v0), pt(u1, v1), pt(u0, v1)];
                            let min_x = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
                            let max_x = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
                            let min_y = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                            let max_y = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                            Rect { x: min_x, y: min_y, width: max_x - min_x, height: max_y - min_y }
                        };
                        let content = map_rect(Rect { x: 0.0, y: 0.0, width: w, height: h }, ox, oy);
                        intersection = intersection
                            .map(|r| map_rect(r, ox + fx, oy + fy))
                            .and_then(|r| clip(r, scrolled(content, same_origin_scroll_margin), true, true))
                            .and_then(|r| clip_by_ancestors(&pdom, &playout, owner, None, r, scroll_margin));
                    }
                } else {
                    let content = Rect { x: owner_rect.x + ox, y: owner_rect.y + oy, width: w, height: h };
                    intersection = intersection
                        .map(|r| Rect { x: r.x + x, y: r.y + y, ..r })
                        .and_then(|r| clip(r, scrolled(content, same_origin_scroll_margin), true, true))
                        .and_then(|r| clip_by_ancestors(&pdom, &playout, owner, None, r, scroll_margin));
                }
                if !playout.is_visible(&pdom, owner) || !pdom.is_connected(owner).unwrap_or(false) {
                    intersection = None;
                }
                current_viewport = viewport(&parent, &pdom, &playout);
                drop(playout);
                drop(pdom);
                container = parent.container();
                hops.push(FrameHop { page: parent.clone(), owner, offset: (dx, dy) });
                holds.push(parent);
            }
        }
    };
    // The intersection in the target document's coordinates.
    let intersection = intersection.map(|r| Rect { x: r.x - dx, y: r.y - dy, ..r });
    (Geometry { bounds_null, ..geometry(bounds, target_rect, intersection) }, hops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observer_scrollport_excludes_reserved_gutters() {
        let rect = scrollport(800, 600, [15.0, 0.0, 15.0, 15.0]);
        assert_eq!((rect.left(), rect.top(), rect.right(), rect.bottom()), (15.0, 0.0, 785.0, 585.0));
    }

    #[test]
    fn translated_fractional_full_containment_keeps_exact_dimensions() {
        let rect = Rect { x: 1700.1, y: 10.1, width: 208.0 / 3.0, height: 20.3 };
        let bounds = Rect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let whole = clip(rect, bounds, true, true).unwrap();
        assert_eq!(whole.width, rect.width);
        assert_eq!(whole.height, rect.height);
        let partial = clip(rect, Rect { width: rect.x + 30.0, ..bounds }, true, true).unwrap();
        assert_eq!(partial.width, 30.0);
        assert_eq!(partial.height, rect.height);
        assert!(partial.width < rect.width);
    }
}
