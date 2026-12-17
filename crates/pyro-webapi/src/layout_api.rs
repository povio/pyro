//! Bindings over pyro-dom's faux layout (`pyro_dom::layout`): rects, metrics,
//! scrolling, hit testing, getComputedStyle, matchMedia and innerText.

use std::rc::Rc;

use pyro_dom::layout::Metric;
use pyro_dom::style::CheckVisibilityOptions;
use pyro_dom::NodeId;
use pyro_js::{Args, ClassDef, JsClass, JsResult, Object, Scope, Value};

use crate::node::{wrap_node, NodeData};
use crate::page::PageDom;
use crate::util::*;

/// The page whose document `n` belongs to now: an element created by one document and adopted by
/// another (a frame's, or the page's) keeps the wrapper of the page it was created in, whose layout
/// does not hold it, so its geometry reads (`getBoundingClientRect`, `offsetWidth`, ...) are the
/// current owner's (WPT pointerevents/pointerevent_pointerrawupdate_after_adoption_from_child).
fn owner_page(n: &NodeData) -> Rc<PageDom> {
    crate::input::sibling_page_of(n.page(), n.id).unwrap_or_else(|| n.page().clone())
}

/// SVG 2: an outermost `<svg>` root of an SVG subdocument (`<object>`/`<embed>`/`<iframe>`)
/// sizes to the container's CSS viewport unless styled otherwise.
fn nested_svg_root_rect(owner: &PageDom, id: NodeId, mut r: pyro_dom::layout::Rect) -> pyro_dom::layout::Rect {
    if let Some((vw, vh)) = owner.layout().nested_svg_root_viewport(&owner.dom.borrow(), id)
        .filter(|_| r.width > 0.0 || r.height > 0.0)
    {
        r.width = vw;
        r.height = vh;
    }
    r
}

/// Concrete `(x, y, width, height)` in CSS px relative to `owner`'s content-box origin when `child`
/// is an SVG subdocument embedded via `<object>` or `<embed>`.
pub fn svg_subdoc_placement(parent: &PageDom, owner: NodeId, child: &PageDom) -> Option<(f64, f64, f64, f64)> {
    let dims = {
        let dom = child.dom.try_borrow().ok()?;
        pyro_dom::layout::Layout::svg_document_intrinsic_dims(&dom, child.document())?
    };
    let dom = parent.dom.try_borrow().ok()?;
    let layout = parent.try_layout()?;
    layout.svg_subdoc_placement(&dom, owner, dims)
}

pub(crate) fn bounding_rect<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let (page, owner) = (n.page(), &owner_page(n));
    crate::animation_events::layout_flush(owner, n.id);
    let r = owner.layout().bounding_client_rect(&owner.dom.borrow(), n.id);
    let r = nested_svg_root_rect(owner, n.id, r);
    // HTML-in-Canvas: a drawable element's canvas transform places it (none: as laid out).
    let r = crate::html_in_canvas::transformed_rect(owner, n.id, r);
    crate::canvas::rect_value(s, page, false, r.layout_units())
}

pub(crate) fn client_rects<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let (page, owner) = (n.page(), &owner_page(n));
    crate::animation_events::layout_flush(owner, n.id);
    let rects = owner.layout().client_rects(&owner.dom.borrow(), n.id);
    let mut vals = pyro_js::RootedVec::new();
    for r in rects {
        let r = nested_svg_root_rect(owner, n.id, r);
        vals.push(s, crate::canvas::rect_value(s, page, false, r.layout_units())?);
    }
    crate::canvas::rect_list(s, page, &vals.iter(s).collect::<Vec<_>>())
}

/// `Range.getClientRects()` (CSSOM View): for each element the range contains whose parent it
/// does not contain, its own `getClientRects()`; for each Text node the range contains or
/// partially contains (also when its boundary points are identical), the rects of its selected
/// part, a boundary inside a surrogate pair moved out of it. In tree order; none for what has
/// no boxes (a range in a detached tree, or crossing a shadow boundary, collapses to nothing).
pub(crate) fn range_client_rects(
    page: &Rc<PageDom>,
    (start, start_offset, end, end_offset): (NodeId, u32, NodeId, u32),
) -> JsResult<Vec<pyro_dom::layout::Rect>> {
    use crate::range::compare_boundary_points_dom as compare;
    use pyro_dom::NodeType;
    crate::animation_events::layout_flush(page, start);
    let layout = page.layout();
    let dom = page.dom.borrow();
    let Ok(common) = crate::range::common_ancestor(&dom, start, end) else { return Ok(Vec::new()) };
    let length = |node: NodeId| -> JsResult<u32> {
        Ok(match dom.node_type(node).js()? {
            NodeType::Text => dom.char_length(node).js()?,
            _ => dom.child_count(node).js()?,
        })
    };
    // DOM "contained": after the start and before the end, strictly.
    let contained = |node: NodeId| -> JsResult<bool> {
        Ok(compare(&dom, (node, 0), (start, start_offset)) > 0 && compare(&dom, (node, length(node)?), (end, end_offset)) < 0)
    };
    let mut rects = Vec::new();
    let mut pending_svg = Vec::new();
    for node in dom.descendants(common).js()? {
        match dom.node_type(node).js()? {
            NodeType::Element => {
                let parent_contained = match dom.parent(node).js()? {
                    Some(parent) => contained(parent)?,
                    None => false,
                };
                if !parent_contained && contained(node)? {
                    rects.extend(layout.client_rects(&dom, node));
                }
            }
            NodeType::Text => {
                if !(node == start || node == end || contained(node)?) {
                    continue;
                }
                let len = dom.char_length(node).js()?;
                let (mut from, mut to) = (if node == start { start_offset } else { 0 }, if node == end { end_offset } else { len });
                // A boundary between the two halves of a surrogate pair is moved out of it.
                let data = dom.char_data(node).js()?;
                let units: Vec<u16> = data.encode_utf16().collect();
                let low = |i: u32| units.get(i as usize).is_some_and(|u| (0xDC00..0xE000).contains(u));
                let high = |i: u32| i > 0 && units.get(i as usize - 1).is_some_and(|u| (0xD800..0xDC00).contains(u));
                if from != to {
                    if from > 0 && low(from) && high(from) {
                        from -= 1;
                    }
                    if to < len && low(to) && high(to) {
                        to += 1;
                    }
                }
                let (a, b) = (from.min(to), to.max(from));
                let part = layout.text_range_rects(&dom, node, a, b);
                if !part.is_empty() {
                    rects.extend(part);
                } else if a < b {
                    pending_svg.push((rects.len(), node, a, b, from == 0 && to == len && len > 0));
                } else if from == 0 && to == len && len > 0 {
                    rects.extend(layout.text_rect(&dom, node));
                }
            }
            _ => {}
        }
    }
    if !pending_svg.is_empty() {
        let mut fallback = Vec::with_capacity(pending_svg.len());
        for &(_, node, _, _, full) in &pending_svg {
            fallback.push(full.then(|| layout.text_rect(&dom, node)).flatten());
        }
        drop(dom);
        drop(layout);
        let mut offset = 0usize;
        for ((idx, node, a, b, _), fb) in pending_svg.into_iter().zip(fallback) {
            if let Some(r) = svg_text_range_rect(page, node, a, b).or(fb) {
                rects.insert(idx + offset, r);
                offset += 1;
            }
        }
    }
    Ok(rects)
}

fn svg_text_range_rect(page: &Rc<PageDom>, text_node: NodeId, start: u32, end: u32) -> Option<pyro_dom::layout::Rect> {
    if start >= end {
        return None;
    }
    crate::animation_events::layout_flush(page, text_node);
    let layout = page.layout();
    let dom = page.dom.borrow();
    let mut cur = dom.parent_element(text_node).ok().flatten();
    let mut svg_text_el = None;
    while let Some(id) = cur {
        let Ok(el) = dom.element(id) else { break };
        if el.name.ns != markup5ever::ns!(svg) {
            break;
        }
        if &*el.name.local == "text" {
            svg_text_el = Some(id);
            break;
        }
        cur = dom.parent_element(id).ok().flatten();
    }
    let text_el = svg_text_el?;
    let tlayout = crate::svg_text::layout_of(page, &dom, &layout, text_el);
    let mut union: Option<(f64, f64, f64, f64)> = None;
    for (i, c) in tlayout.chars.iter().enumerate() {
        if c.cont || c.node != text_node || c.offset < start || c.offset >= end {
            continue;
        }
        let r = tlayout.extent(i);
        union = Some(match union {
            None => (r.x, r.y, r.x + r.width, r.y + r.height),
            Some((x0, y0, x1, y1)) => (x0.min(r.x), y0.min(r.y), x1.max(r.x + r.width), y1.max(r.y + r.height)),
        });
    }
    let (x0, y0, x1, y1) = union?;
    let ctm = pyro_dom::svg_geometry::screen_ctm(&dom, &layout, text_el);
    let pt = |x: f64, y: f64| (ctm[0] * x + ctm[2] * y + ctm[4], ctm[1] * x + ctm[3] * y + ctm[5]);
    let corners = [pt(x0, y0), pt(x1, y0), pt(x0, y1), pt(x1, y1)];
    let min_x = corners.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|c| c.1).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|c| c.0).fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners.iter().map(|c| c.1).fold(f64::NEG_INFINITY, f64::max);
    Some(pyro_dom::layout::Rect {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    })
}

/// Range geometry for (start container, start offset, end container, end
/// offset). A range in a text node, or selecting exactly one text node
/// (`selectNode(text)`), reports that text's line-box rect when the layout
/// has one (flow geometry); otherwise the start's element box.
pub(crate) fn range_rect<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    points: (NodeId, u32, NodeId, u32),
) -> JsResult<Value<'s>> {
    let rect = range_rect_inner(page, points)?;
    crate::canvas::rect_value(s, page, false, rect)
}

fn range_rect_inner(
    page: &Rc<PageDom>,
    (start, start_offset, end, end_offset): (NodeId, u32, NodeId, u32),
) -> JsResult<pyro_dom::layout::Rect> {
    // CSSOM View getBoundingClientRect: no rects (so a zero rect) for a range with no layout: in a
    // tree that is not in the document, or whose boundary points are in different trees (one
    // crossing a shadow boundary).
    {
        let dom = page.dom.borrow();
        if crate::range::common_ancestor(&dom, start, end).is_err() || !dom.is_connected(start).unwrap_or(false) {
            return Ok(pyro_dom::layout::Rect::default());
        }
    }
    let text = {
        let dom = page.dom.borrow();
        if dom.node_type(start).js()? == pyro_dom::NodeType::Text {
            Some(start)
        } else if start == end && end_offset == start_offset + 1 {
            dom.children(start)
                .js()?
                .nth(start_offset as usize)
                .filter(|&c| dom.node_type(c).ok() == Some(pyro_dom::NodeType::Text))
        } else {
            None
        }
    };
    if let Some(t) = text {
        // A text node in the skipped contents of a `content-visibility: hidden` ancestor has no
        // line box until a query lays them out, as an element's box query does (its parent's here).
        {
            let dom = page.dom.borrow();
            if let Some(parent) = dom.parent_element(t).js()? {
                let _ = page.layout().laid_out_box_for_query(&dom, parent);
            }
        }
        if t == start && start == end {
            if let Some(rect) = page.layout().text_range_rect(&page.dom.borrow(), t, start_offset, end_offset) {
                return Ok(rect.layout_units());
            }
            if let Some(rect) = svg_text_range_rect(page, t, start_offset.min(end_offset), end_offset.max(start_offset)) {
                return Ok(rect.layout_units());
            }
        }
        if let Some(r) = page.layout().text_rect(&page.dom.borrow(), t) {
            return Ok(r.layout_units());
        }
    }
    // A range over the children of one node (`selectNodeContents`,
    // `selectNode`): the union of their boxes, as Chromium unites the
    // selected nodes' rects (a `display: contents` child through its own
    // children; empty rects add nothing, none at all is an empty rect).
    if start == end && start_offset < end_offset {
        let dom = page.dom.borrow();
        if matches!(
            dom.node_type(start).js()?,
            pyro_dom::NodeType::Element | pyro_dom::NodeType::DocumentFragment | pyro_dom::NodeType::Document
        ) {
            let layout = page.layout();
            let children: Vec<NodeId> = dom
                .children(start)
                .js()?
                .skip(start_offset as usize)
                .take((end_offset - start_offset) as usize)
                .collect();
            let mut union = None;
            for c in children {
                unite_node_rects(&dom, &layout, c, &mut union);
            }
            return Ok(union.unwrap_or_default().layout_units());
        }
    }
    let el = {
        let dom = page.dom.borrow();
        if dom.node_type(start).js()? == pyro_dom::NodeType::Element {
            Some(start)
        } else {
            dom.parent_element(start).js()?
        }
    };
    let r = match el {
        Some(e) => page.layout().bounding_client_rect(&page.dom.borrow(), e),
        None => pyro_dom::layout::Rect::default(),
    };
    Ok(r.layout_units())
}

/// Adds `node`'s rect to `union`: a text node's line box, an element's
/// border box, a `display: contents` element's children's.
fn unite_node_rects(
    dom: &pyro_dom::Dom,
    layout: &pyro_dom::layout::Layout,
    node: NodeId,
    union: &mut Option<pyro_dom::layout::Rect>,
) {
    let rect = match dom.node_type(node) {
        Ok(pyro_dom::NodeType::Text) => layout.text_rect(dom, node),
        Ok(pyro_dom::NodeType::Element) => {
            if layout.computed_style_value(dom, node, "display") == "contents" {
                for c in dom.children(node).into_iter().flatten() {
                    unite_node_rects(dom, layout, c, union);
                }
                return;
            }
            layout.client_rect(dom, node)
        }
        _ => None,
    };
    // Blink's rect union skips empty rects.
    let Some(r) = rect.filter(|r| r.width > 0.0 && r.height > 0.0) else { return };
    *union = Some(match *union {
        None => r,
        Some(u) => {
            let (x0, y0) = (u.x.min(r.x), u.y.min(r.y));
            let (x1, y1) = ((u.x + u.width).max(r.x + r.width), (u.y + u.height).max(r.y + r.height));
            pyro_dom::layout::Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
        }
    });
}

/// Queues the `scroll` event of a completed scroll of `target` (None: the
/// viewport), followed by its `scrollend`. The scroll interrupts a smooth scroll of the box.
pub fn fire_scroll(page: &Rc<PageDom>, target: Option<NodeId>) {
    crate::smooth_scroll::cancel(page, target);
    queue_scroll(page, target, true);
}

/// A ScrollBehavior (`ScrollOptions.behavior`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ScrollBehavior {
    /// The scrolling box's `scroll-behavior` decides.
    Auto,
    Instant,
    Smooth,
}

/// A scroll write of script (a scroll method, a `scrollTop`/`scrollLeft` setter,
/// `scrollIntoView`, a fragment scroll): `boxes` (`None`: the viewport) are the boxes it scrolls
/// whether or not they move, whose smooth scrolls it interrupts; `write` scrolls instantly and
/// returns the boxes it moved. A moved box that scrolls smoothly (`behavior`, else its
/// `scroll-behavior`) goes back where it was and smooth-scrolls to where the write put it
/// (snapped there in the write's direction, [`crate::smooth_scroll`]); another fires its scroll
/// events. Returns what waits for the smooth scrolls it started, if any.
pub(crate) fn perform_scroll(
    page: &Rc<PageDom>,
    behavior: ScrollBehavior,
    boxes: &[Option<NodeId>],
    write: impl FnOnce(&pyro_dom::Dom, &mut pyro_dom::layout::Layout) -> Vec<Option<NodeId>>,
) -> Option<Rc<crate::smooth_scroll::Waiter>> {
    // A smooth scroll may head where one already running on a box goes: that no-op leaves the
    // running one alone, so those boxes are not stopped before the scroll is known.
    let running: Vec<Option<NodeId>> = boxes
        .iter()
        .copied()
        .filter(|&t| crate::smooth_scroll::running_to(page, t).is_some())
        .filter(|&t| match behavior {
            ScrollBehavior::Smooth => true,
            ScrollBehavior::Instant => false,
            ScrollBehavior::Auto => crate::smooth_scroll::css_smooth(page, t),
        })
        .collect();
    for &target in boxes {
        if !running.contains(&target) {
            crate::smooth_scroll::cancel(page, target);
        }
    }
    let before = (behavior != ScrollBehavior::Instant).then(|| page.layout.borrow().scroll_positions());
    let moved = {
        let dom = page.dom.borrow();
        let mut layout = page.layout.borrow_mut();
        write(&*dom, &mut *layout)
    };
    let mut waiter: Option<Rc<crate::smooth_scroll::Waiter>> = None;
    let moved_targets = moved.clone();
    for target in moved {
        let smooth = match behavior {
            ScrollBehavior::Smooth => true,
            ScrollBehavior::Instant => false,
            ScrollBehavior::Auto => crate::smooth_scroll::css_smooth(page, target),
        };
        let from = before
            .as_ref()
            .filter(|_| smooth)
            .map(|before| before.iter().find(|(t, _)| *t == target).map_or((0, 0), |&(_, pos)| pos));
        let Some(from) = from else {
            fire_scroll(page, target);
            continue;
        };
        let to = {
            let dom = page.dom.borrow();
            let mut layout = page.layout.borrow_mut();
            let to = layout.scroll_position(target);
            layout.set_scroll_position(&dom, target, from);
            to
        };
        let w = waiter.get_or_insert_with(crate::smooth_scroll::Waiter::new);
        // A box the write picked itself (`scrollIntoView` names no box beforehand, so `running`
        // lacks it and nothing stopped its smooth scroll) asks the same: scrolling to where the
        // running one is going lets it go on, as in Chrome (WPT cssom-view `smooth-scroll-nonstop`,
        // the `scrollIntoView` case). `start` takes any other running scroll of the box off.
        if crate::smooth_scroll::running_to(page, target) == Some(to) && crate::smooth_scroll::join(page, target, w) {
            continue;
        }
        crate::smooth_scroll::start(page, target, from, to, w);
    }
    // A box this scroll did not move (or none) still stops the smooth scroll running on it.
    for &target in &running {
        if !moved_targets.contains(&target) {
            crate::smooth_scroll::cancel(page, target);
        }
    }
    waiter
}

/// The promise a scroll method returns (Chrome's `Promise<ScrollResult>`; WPT cssom-view
/// `*-scroll-promises`, `*-scroll-promise-interruption`), fulfilled with `{interrupted}`: at once
/// for an instant scroll, else when the smooth scrolls `waiter` waits for end, `interrupted: true`
/// when another scroll of one of their boxes cut it short.
fn scroll_promise<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    waiter: Option<Rc<crate::smooth_scroll::Waiter>>,
) -> JsResult<Value<'s>> {
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    match waiter {
        Some(waiter) => crate::smooth_scroll::attach(page, &waiter, s.realm().downgrade(), deferred),
        None => {
            let o = s.object();
            o.set_atom("interrupted", s.boolean(false))?;
            deferred.resolve(s, o.value())?;
        }
    }
    Ok(promise)
}

/// The `behavior` member of a ScrollOptions dictionary `o` (a ScrollBehavior: "auto", "instant"
/// or "smooth"); another value is a TypeError.
fn scroll_behavior(o: &Object<'_>, operation: &str, interface: &str) -> JsResult<ScrollBehavior> {
    let behavior = o.get("behavior")?;
    if behavior.is_undefined() {
        return Ok(ScrollBehavior::Auto);
    }
    let b = dom_string(behavior)?;
    match b.as_str() {
        "smooth" => Ok(ScrollBehavior::Smooth),
        "instant" => Ok(ScrollBehavior::Instant),
        "auto" => Ok(ScrollBehavior::Auto),
        _ => Err(pyro_js::JsError::type_error(format!(
            "Failed to execute '{operation}' on '{interface}': The provided value '{b}' is not a valid enum value of type ScrollBehavior."
        ))),
    }
}

/// The arguments of `scroll()`, `scrollTo()` and `scrollBy()` (`optional ScrollToOptions` or
/// `unrestricted double x, unrestricted double y`): left, top and the scroll's behavior.
/// A single argument converts to the dictionary, so a number there is a TypeError.
pub(crate) fn scroll_options<T>(
    a: &Args<'_>,
    operation: &str,
    interface: &str,
    number: impl Fn(Value<'_>) -> JsResult<T>,
) -> JsResult<(Option<T>, Option<T>, ScrollBehavior)> {
    let arg = a.get(0);
    if let Some(o) = arg.as_object() {
        // Dictionary members in order: ScrollOptions' behavior, then left, top.
        let behavior = scroll_behavior(&o, operation, interface)?;
        let l = o.get_atom("left")?;
        let t = o.get_atom("top")?;
        Ok((
            (!l.is_undefined()).then(|| number(l)).transpose()?,
            (!t.is_undefined()).then(|| number(t)).transpose()?,
            behavior,
        ))
    } else if a.len() >= 2 {
        Ok((Some(number(a.get(0))?), Some(number(a.get(1))?), ScrollBehavior::Auto))
    } else if arg.is_undefined() || arg.is_null() {
        Ok((None, None, ScrollBehavior::Auto))
    } else {
        Err(pyro_js::JsError::type_error(format!(
            "Failed to execute '{operation}' on '{interface}': The provided value is not of type 'ScrollToOptions'."
        )))
    }
}

/// `Window.scroll()`, `scrollTo()` and `scrollBy()` (`by`) to `l`, `t`: returns their scroll
/// promise ([`scroll_promise`]).
pub(crate) fn window_scroll<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    (l, t, behavior): (Option<i32>, Option<i32>, ScrollBehavior),
    by: bool,
) -> JsResult<Value<'s>> {
    let waiter = perform_scroll(page, behavior, &[None], |dom, layout| {
        let moved = if by { layout.window_scroll_by(dom, l, t) } else { layout.window_scroll_to(dom, l, t) };
        moved.then_some(None).into_iter().collect()
    });
    scroll_promise(s, page, waiter)
}

pub(crate) fn queue_scroll(page: &Rc<PageDom>, target: Option<NodeId>, scrollend: bool) {
    // pyro: a scroll the page asked for (script, input, a smooth scroll's step) is a scroll to
    // report whatever offset it ends at: only a layout adjustment that undoes itself is none
    // (`scroll_back_where_reported`; `clamp_scrolls` queues those through `queue_layout_scroll`).
    page.scroll_reported.borrow_mut().remove(&(page.document(), target));
    queue_layout_scroll(page, target, scrollend);
}

/// [`queue_scroll`] for an adjustment layout made (a clamp, a re-snap, scroll anchoring): it keeps
/// the offset its last `scroll` event reported, so an adjustment brought back there fires nothing.
fn queue_layout_scroll(page: &Rc<PageDom>, target: Option<NodeId>, scrollend: bool) {
    // HTML "run the scroll steps": a scrolled target is queued once and its
    // scroll event fires in the next rendering update before animation
    // callbacks. A 16 ms fallback also delivers it when no frame was requested.
    // Chromium dispatches it in its next frame: on a page that just rendered
    // (TOS react-aria autocomplete) that
    // was 23-29 ms after Playwright's scroll step, after its click; on an
    // idle page a frame can run within ~1 ms. Fired as an immediate task, it
    // let close-on-scroll handlers close the popover before the click.
    // Scrolls that complete (instant ones: programmatic, reveal, wheel; a
    // smooth scroll's last step) are followed by `scrollend` in the same
    // update, as Chromium fires it after instant programmatic scrolls (Gap
    // 35); layout clamps and re-snaps end with `scrollend` too; a smooth scroll's other steps fire `scroll` only.
    let doc = page.document();
    let token = {
        let mut pending = page.pending_scrolls.borrow_mut();
        if let Some((_, end, _)) = pending.iter_mut().find(|(key, _, _)| *key == (doc, target)) {
            *end |= scrollend;
            return;
        }
        let token = Rc::new(());
        pending.push(((doc, target), scrollend, token.clone()));
        token
    };
    let p = page.clone();
    page.post_delayed_task(
        std::time::Duration::from_millis(16),
        Box::new(move || {
            let pending = {
                let mut pending = p.pending_scrolls.borrow_mut();
                pending.iter().position(|(_, _, entry)| Rc::ptr_eq(entry, &token)).map(|i| pending.remove(i).1)
            };
            let Some(end) = pending else { return };
            // (A scroller back where its last `scroll` left it fires none, but a scroll that ended
            // there still ends: a smooth scroll interrupted and sent back to where it started
            // reports its last step at the same offset, then its `scrollend`.)
            if !scroll_back_where_reported(&p, doc, target) {
                dispatch_scroll(&p, doc, target, "scroll");
            }
            if end {
                fire_snap_events(&p);
                dispatch_scroll(&p, doc, target, "scrollend");
            }
        }),
    );
}

/// pyro: queues `scroll` (and `scrollend`) for the scrollers a `scroll-initial-target` scrolled.
fn deliver_initial_target_scrolls(page: &Rc<PageDom>) {
    let moves = match page.layout.try_borrow_mut() {
        Ok(mut layout) => layout.take_initial_target_moves(),
        Err(_) => return,
    };
    for target in moves {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
            pyro_dom::layout::ScrollTarget::Viewport => None,
        };
        queue_layout_scroll(page, node, true);
    }
}

/// The scroll steps of a rendering update that runs ahead of the frame
/// interval ([`PageDom::request_rendering_update`]): the re-clamp a DOM
/// change owes, then the queued scroll events.
pub(crate) fn run_scroll_steps(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    // pyro: a mandatory snap container starts at a snap position (CSS Scroll Snap 1 § 6.3), from
    // the first rendering update that lays it out (checked once per DOM version).
    if let (Ok(dom), Ok(mut layout)) = (page.dom.try_borrow(), page.layout.try_borrow_mut()) {
        layout.snap_initial_positions(&dom);
    }
    deliver_initial_target_scrolls(page);
    let (checked, queued) = page.scroll_clamp.get();
    if queued {
        // The delayed task that was to do it finds nothing owed.
        page.scroll_clamp.set((checked, false));
        // (The offsets script just wrote reach the engine before the clamp lays out: this runs
        // ahead of the frame, which would push them only after its callbacks.)
        push_scroll_offsets(page);
        clamp_scrolls(page, true);
    }
    flush_pending_scrolls(page);
    // pyro: snap targets a layout change or an initial snap changed, without a scroll to report
    // them before its `scrollend`.
    fire_snap_events(page);
}

/// Runs queued scroll steps before animation-frame callbacks in a rendering update.
/// pyro: a rendering frame of `page` starts: `content-visibility: auto` relevance is determined
/// anew (what queries forced to render since the last frame no longer is).
pub fn content_visibility_frame(page: &Rc<PageDom>) {
    if let Some(layout) = page.try_layout() {
        layout.content_visibility_frame();
    }
}

/// pyro: the `contentvisibilityautostatechange` events of a rendering update of `page` (CSS
/// Contain 2 § 4.1), right after relevance is determined at its start
/// ([`content_visibility_frame`]), before its animation frame callbacks: each
/// `content-visibility: auto` element whose skipped state was determined for the first time, or
/// changed since its last event, gets one (`skipped`), in tree order. Layouts that geometry reads
/// force between frames fire none (WPT css-contain `content-visibility-with-top-layer-008`); a
/// disconnected element none either (`-auto-state-changed-removed`). A page that listens for no
/// such event lays nothing out for it.
pub fn content_visibility_events(page: &Rc<PageDom>) {
    const TYPE: &str = "contentvisibilityautostatechange";
    if page.is_disposed() {
        return;
    }
    // (Handler content attributes the parser set are registered first, as a dispatch does.)
    if crate::target::unheard(page, TYPE) {
        return;
    }
    let states = {
        let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) else { return };
        let states = layout.content_visibility_auto_states(&dom);
        // (What listeners change from here on is read again: `schedule_content_visibility_check`.)
        page.cv_auto_check.set((page.cv_auto_check.get().0, Some(layout.observation_stamp(&dom))));
        states
    };
    let mut changed: Vec<(NodeId, bool)> = {
        let mut recorded = page.cv_auto_states.borrow_mut();
        let mut next = std::collections::HashMap::with_capacity(states.len());
        let mut changed = Vec::new();
        for (id, skipped) in states {
            if recorded.get(&id) != Some(&skipped) {
                changed.push((id, skipped));
            }
            next.insert(id, skipped);
        }
        // (Elements that left the document or `content-visibility: auto` are forgotten: one that
        // comes back is determined anew.)
        *recorded = next;
        changed
    };
    if changed.is_empty() {
        return;
    }
    {
        let dom = page.dom.borrow();
        let precedes = |a: NodeId, b: NodeId| dom.compare_document_position(b, a).is_ok_and(|p| p & 0x02 != 0);
        changed.sort_by(|(a, _), (b, _)| {
            if a == b {
                std::cmp::Ordering::Equal
            } else if precedes(*a, *b) {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });
    }
    for (id, skipped) in changed {
        // (A listener may have removed a later one.)
        if !page.dom.borrow().is_connected(id).unwrap_or(false) {
            page.cv_auto_states.borrow_mut().remove(&id);
            continue;
        }
        let ev = crate::event::EventCore::trusted(
            page,
            crate::event::EventInterface::ContentVisibilityAutoStateChangeEvent,
            TYPE,
            false,
            false,
        );
        ev.fields.borrow_mut().skipped = skipped;
        crate::target::fire_at_node(page, id, &ev);
    }
}

/// pyro: after a task of `page` that listens for `contentvisibilityautostatechange`: when the DOM
/// or a scroll position changed since the states were last read, they are read again at the
/// frame interval, as a rendering update without animation frame callbacks would (pyro runs
/// frames only for them): relevance is determined, then the events fire
/// ([`content_visibility_events`]). One lookup for a page without such a listener; none queued for
/// a page whose DOM and scroll positions stay as they were (a quiet page stays idle).
pub(crate) fn schedule_content_visibility_check(page: &Rc<PageDom>) {
    const TYPE: &str = "contentvisibilityautostatechange";
    let (pending, stamp) = page.cv_auto_check.get();
    if pending || page.is_disposed() {
        return;
    }
    {
        let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) else { return };
        if !dom.listens_for(TYPE) && !dom.has_pending_inline_handlers() {
            return;
        }
        if stamp == Some(layout.observation_stamp(&dom)) {
            return;
        }
    }
    page.cv_auto_check.set((true, stamp));
    let p = page.clone();
    page.post_delayed_task(
        std::time::Duration::from_millis(16),
        Box::new(move || {
            p.cv_auto_check.set((false, p.cv_auto_check.get().1));
            // (A listener removed meanwhile: no frame to run for it.)
            if crate::target::unheard(&p, TYPE) {
                return;
            }
            content_visibility_frame(&p);
            content_visibility_events(&p);
        }),
    );
}

/// pyro: the ResizeObserver step of a rendering update of `page` (after its animation frame
/// callbacks, immediately before its ResizeObserver callbacks): elements with
/// `contain-intrinsic-size: auto` remember their sizes (CSS Sizing 4 § 5.1).
pub fn record_remembered_sizes(page: &PageDom) {
    if page.is_disposed() {
        return;
    }
    if let Some(layout) = page.try_layout() {
        let Ok(dom) = page.dom.try_borrow() else { return };
        layout.record_remembered_sizes(&dom);
    }
}

/// pyro: the scroll steps of an animation frame of `page` (HTML "update the rendering"): a
/// mandatory snap container not yet snapped snaps (CSS Scroll Snap 1 § 6.3: at its first layout,
/// before script that waits a frame scrolls it), running smooth scrolls advance a frame, the
/// queued scroll events fire, and so do the snap events of snap targets that changed without a
/// scroll to report them (the initial snap's, as Chromium; CSS Scroll Snap 2 § 5.1).
pub fn run_frame_scroll_steps(page: &Rc<PageDom>, deliver_scrolls: bool) {
    if page.is_disposed() {
        return;
    }
    // pyro: the frame's scroll offsets reach the layout engine before anything lays the document
    // out: the layout the steps below force (the visual viewport's scrollbars, the owed clamp)
    // samples the scroll-driven animations at the offsets it was told, and the animation stamp it
    // computes is kept for the rest of the task (a view timeline showed the previous frame's
    // progress; WPT scroll-animations `view-timeline-relative-ancestor`).
    push_scroll_offsets(page);
    // The resize steps for the visual viewport (its classic scrollbars changed).
    page.fire_visual_viewport_resize();
    // HTML "update the rendering": the scroll to the load's fragment is tried again.
    crate::highlights::try_fragment_scroll(page, false);
    if let (Ok(dom), Ok(mut layout)) = (page.dom.try_borrow(), page.layout.try_borrow_mut()) {
        layout.snap_initial_positions(&dom);
    }
    deliver_initial_target_scrolls(page);
    // pyro: what script changed since the offsets were last settled (a revert in a `scroll`
    // handler) is laid out and adjusted for (anchoring, clamping) before this frame's callbacks,
    // as Chromium's layout does; the delayed re-clamp would come after callbacks that wait two
    // frames (WPT scroll-anchoring `after-scrollable-range-shrinkage-*`).
    let owed = {
        let (checked, queued) = page.scroll_clamp.get();
        queued
            || (page.dom.try_borrow().is_ok_and(|dom| checked != Some(dom.version_raw()))
                && page.layout.try_borrow().is_ok_and(|layout| layout.has_scroll_offsets() || layout.snap_owed()))
    };
    if owed {
        let (checked, _) = page.scroll_clamp.get();
        page.scroll_clamp.set((checked, false));
        // The frame's scroll offsets reach the layout engine first (scroll timelines, scroll
        // markers, `position-try` fallbacks that follow a scroller): the clamp lays the document
        // out, and a layout made with the offsets of before the script scroll left the first frame
        // after it showing the old fallback and active marker (WPT css-anchor-position
        // `anchor-scroll-position-try-003`, css-overflow `scroll-marker-controls-scroll-tracking-003`).
        if let Some(layout) = page.try_layout() {
            if layout.push_scroll() {
                layout.set_scroll_pushed_at(crate::event::page_now_ms(page));
            }
        }
        clamp_scrolls(page, true);
        if let Some(layout) = page.try_layout() {
            if layout.push_scroll() {
                layout.set_scroll_pushed_at(crate::event::page_now_ms(page));
            }
        }
    }
    crate::smooth_scroll::step(page);
    if deliver_scrolls {
        flush_pending_scrolls(page);
    }
    fire_snap_events(page);
}

/// pyro: tells the layout engine the scroll offsets as they are now (scroll timelines, scroll
/// markers, `position-try` fallbacks that follow a scroller) before a layout a clamp or a frame
/// forces: that layout would choose with the offsets of the last push.
fn push_scroll_offsets(page: &Rc<PageDom>) {
    if let Some(layout) = page.try_layout() {
        if layout.push_scroll() {
            layout.set_scroll_pushed_at(crate::event::page_now_ms(page));
        }
    }
}

pub fn flush_pending_scrolls(page: &Rc<PageDom>) {
    let pending = std::mem::take(&mut *page.pending_scrolls.borrow_mut());
    for ((doc, target), end, _) in pending {
        if !scroll_back_where_reported(page, doc, target) {
            dispatch_scroll(page, doc, target, "scroll");
        }
        if end {
            fire_snap_events(page);
            dispatch_scroll(page, doc, target, "scrollend");
        }
    }
}

/// pyro: whether the scroller is where its last `scroll` event left it: an adjustment that was
/// made and undone before the rendering update (scroll anchoring over a toggled `display`, as
/// WPT scroll-anchoring `infinite-scroll-event`) is no scroll, and Chromium reports none; its
/// handler would otherwise toggle again, every frame.
fn scroll_back_where_reported(page: &Rc<PageDom>, doc: NodeId, target: Option<NodeId>) -> bool {
    let Some(reported) = page.scroll_reported.borrow().get(&(doc, target)).copied() else { return false };
    let Ok(layout) = page.layout.try_borrow() else { return false };
    let now = match target {
        Some(el) => (layout.scroll_left(el), layout.scroll_top(el)),
        None => (layout.scroll_x(), layout.scroll_y()),
    };
    now == reported
}

/// pyro: CSS Scroll Snap 2 § 5.1: `scrollsnapchanging`, then `scrollsnapchange`, at each scroller
/// whose snap targets changed since they were last reported (a scroll's, before its
/// `scrollend`, as Chromium; a layout change's in the rendering update that re-snaps it): at the
/// document for the viewport, bubbling, at the element otherwise, not; never cancelable. A
/// scroller that stopped snapping reports `(null, null)`.
pub(crate) fn fire_snap_events(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    let changes = match (page.dom.try_borrow(), page.layout.try_borrow_mut()) {
        (Ok(dom), Ok(mut layout)) => layout.take_snap_changes(&dom),
        _ => return,
    };
    let doc = page.document();
    for (scroller, targets, changing, changed) in changes {
        for (ty, fire) in [("scrollsnapchanging", changing), ("scrollsnapchange", changed)] {
            if !fire || page.is_disposed() || crate::target::unheard(page, ty) {
                continue;
            }
            let Some(key) = page.dom.borrow().node_key(scroller.unwrap_or(doc)) else { continue };
            let iface = crate::event::EventInterface::SnapEvent;
            let ev = crate::event::EventCore::trusted(page, iface, ty, scroller.is_none(), false);
            crate::event::set_snap_targets(page, &mut ev.fields.borrow_mut(), targets);
            crate::target::fire(page, key, &ev);
        }
    }
}

/// pyro: queues `scroll` and `scrollend` at the originating element of each scroll marker group
/// that scrolled to keep its active marker in view, after the scroll that moved the marker
/// (Chromium scrolls the group smoothly; WPT css-overflow
/// `scroll-marker-group-keeps-active-in-view`).
fn deliver_scroll_group_moves(page: &Rc<PageDom>) {
    let moves = match (page.dom.try_borrow(), page.try_layout()) {
        (Ok(dom), Some(layout)) => layout.style().take_scroll_group_moves(&dom),
        _ => Vec::new(),
    };
    for owner in moves {
        let p = page.clone();
        page.post_delayed_task(std::time::Duration::from_millis(20), Box::new(move || queue_scroll(&p, Some(owner), true)));
    }
}

fn dispatch_scroll(p: &Rc<PageDom>, doc: NodeId, target: Option<NodeId>, kind: &str) {
    if p.is_disposed() || p.document() != doc {
        return;
    }
    if kind == "scroll" {
        if let Ok(layout) = p.layout.try_borrow() {
            let now = match target {
                Some(el) => (layout.scroll_left(el), layout.scroll_top(el)),
                None => (layout.scroll_x(), layout.scroll_y()),
            };
            p.scroll_reported.borrow_mut().insert((doc, target), now);
        }
    }
    match target {
        Some(el) => {
            let connected = {
                let dom = p.dom.borrow();
                dom.is_connected(el).unwrap_or(false) && dom.node_document(el).ok() == Some(doc)
            };
            if connected {
                // (The scroll targets and offsets are the engine's before the handlers read the
                // active scroll marker.)
                if kind == "scrollend" {
                    if let Ok(layout) = p.layout.try_borrow() {
                        layout.push_scroll();
                    }
                }
                crate::input::fire_simple(p, el, kind, false, false);
                // (A scroll can move the active scroll marker: the layout engine follows it.)
                if kind == "scrollend" {
                    if let Some(layout) = p.try_layout() {
                        layout.push_scroll();
                    }
                    crate::animation_events::layout_flush(p, el);
                    deliver_scroll_group_moves(p);
                }
            }
        }
        None => {
            if kind == "scrollend" {
                if let Ok(layout) = p.layout.try_borrow() {
                    layout.push_scroll();
                }
            }
            crate::input::fire_simple(p, doc, kind, true, false);
        }
    }
}

/// Re-clamps scroll offsets that the current layout no longer reaches and
/// fires their `scroll` events: `now` (a rendering update) dispatches them
/// at once, otherwise (a script read) at the next frame like other scrolls.
pub(crate) fn clamp_scrolls(page: &Rc<PageDom>, now: bool) {
    // pyro: a scroll marker group that scrolled to keep its active marker in view: its scroll
    // events go to its originating element, after the scroll that moved the marker (Chromium
    // scrolls the group smoothly; WPT css-overflow `scroll-marker-group-keeps-active-in-view`).
    deliver_scroll_group_moves(page);
    // pyro: a mandatory snap container starts at a snap position (CSS Scroll Snap 1 § 6.3).
    if let (Ok(dom), Ok(mut layout)) = (page.dom.try_borrow(), page.layout.try_borrow_mut()) {
        layout.snap_initial_positions(&dom);
    }
    deliver_initial_target_scrolls(page);
    // (A document with snap containers re-snaps unsnapped ones though nothing is scrolled.)
    if !page.layout.borrow().has_scroll_offsets() && !page.layout.borrow().snap_owed() {
        return;
    }
    let before = page.layout.borrow().scroll_positions();
    let (moved, unsnapped) = {
        let dom = page.dom.borrow();
        let mut layout = page.layout.borrow_mut();
        let moved = layout.clamp_scroll_offsets(&dom);
        let unsnapped = layout.take_unsnapped_moves();
        page.scroll_clamp.set((Some(dom.version()), page.scroll_clamp.get().1));
        (moved, unsnapped)
    };
    let doc = page.document();
    // A clamp or re-snap is a scroll that finished: `scroll` is followed by `scrollend` (Chromium;
    // WPT `scrollend-event-fired-after-layout-clamping`, `scrollend-event-fired-for-mandatory-snap-
    // point-after-load`). `moved` holds only real offset changes.
    let mut ended = Vec::new();
    for target in moved {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
            pyro_dom::layout::ScrollTarget::Viewport => None,
        };
        if unsnapped.contains(&target) && crate::smooth_scroll::css_smooth(page, node) {
            let from = before.iter().find(|(t, _)| *t == node).map_or((0, 0), |&(_, pos)| pos);
            let to = {
                let dom = page.dom.borrow();
                let mut layout = page.layout.borrow_mut();
                let to = layout.scroll_position(node);
                if to != from {
                    layout.set_scroll_position(&dom, node, from);
                }
                to
            };
            if to != from {
                let w = crate::smooth_scroll::Waiter::new();
                crate::smooth_scroll::start(page, node, from, to, &w);
                continue;
            }
        }
        if !now {
            queue_layout_scroll(page, node, true);
        } else if scroll_back_where_reported(page, doc, node) {
            // (A queued `scroll` finds the same at its flush.)
            continue;
        } else if page.pending_scrolls.borrow().iter().any(|(key, _, _)| *key == (doc, node)) {
            // Its queued `scroll` is still to come: let it carry the `scrollend`.
            queue_layout_scroll(page, node, true);
        } else {
            dispatch_scroll(page, doc, node, "scroll");
            ended.push(node);
        }
    }
    // pyro: a re-snap's snap events, after its `scroll` (a script read's at the next rendering
    // update).
    if now {
        fire_snap_events(page);
        for node in ended {
            dispatch_scroll(page, doc, node, "scrollend");
        }
    }
}

/// pyro: a script read of geometry (`getBoundingClientRect`, `offsetTop`, ...) lays out, which
/// adjusts the scroll offsets of the scrollers whose anchor moved (CSS Scroll Anchoring 1 § 3;
/// Chromium does it in layout, before the read returns; WPT `contain-paint-offscreen-container`
/// reads a rect after the change). The `scroll` events follow at the next frame.
pub(crate) fn apply_owed_scroll_anchors(page: &Rc<PageDom>) {
    let owed = match (page.dom.try_borrow(), page.layout.try_borrow()) {
        (Ok(dom), Ok(layout)) => layout.scroll_anchors_owed(&dom),
        _ => false,
    };
    // (A caller that still holds the layout cannot have it adjusted here: the next frame does.)
    if owed && page.layout.try_borrow_mut().is_ok() {
        clamp_scrolls(page, false);
    }
}

/// After a task that changed the DOM while something is scrolled: re-clamp
/// at the next frame (16 ms, the scroll event cadence), when Chromium's
/// rendering update would lay out without any script read.
pub(crate) fn schedule_scroll_clamp(page: &Rc<PageDom>) {
    let (checked, queued) = page.scroll_clamp.get();
    if queued || page.is_disposed() {
        return;
    }
    // (A document with snap containers re-snaps unsnapped ones though nothing is scrolled.)
    let owed = {
        let layout = page.layout.borrow();
        layout.has_scroll_offsets() || layout.snap_owed()
    };
    if !owed {
        return;
    }
    if checked == Some(page.dom.borrow().version_raw()) {
        return;
    }
    page.scroll_clamp.set((checked, true));
    let p = page.clone();
    page.post_delayed_task(
        std::time::Duration::from_millis(16),
        Box::new(move || {
            // Not owed any more when a rendering update ran ahead of it.
            let (checked, queued) = p.scroll_clamp.get();
            p.scroll_clamp.set((checked, false));
            if queued && !p.is_disposed() {
                push_scroll_offsets(&p);
                clamp_scrolls(&p, true);
            }
        }),
    );
}

/// `scrollIntoView(arg)`: `(boolean or ScrollIntoViewOptions)`; `true`, a
/// missing argument and `{}` align block start / inline nearest, `false`
/// block end / inline nearest. Each box it scrolls scrolls smoothly when `behavior` (else the
/// box's `scroll-behavior`) says so ([`perform_scroll`]). Returns a scroll promise
/// ([`scroll_promise`]).
pub(crate) fn scroll_into_view<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    use pyro_dom::layout::ScrollAlign;
    let arg = a.get(0);
    let (mut block, mut inline) = (ScrollAlign::Start, ScrollAlign::Nearest);
    let (mut block_explicit, mut inline_explicit) = (false, false);
    let mut behavior = ScrollBehavior::Auto;
    let mut nearest = false;
    if let Some(o) = arg.as_object() {
        // Dictionary members in lexicographic order: behavior, block, container, inline.
        behavior = scroll_behavior(&o, "scrollIntoView", "Element")?;
        let position = |k: &str, out: &mut ScrollAlign| -> JsResult<bool> {
            let v = o.get(k)?;
            if v.is_undefined() {
                return Ok(false);
            }
            let text = dom_string(v)?;
            *out = ScrollAlign::parse(&text).ok_or_else(|| {
                pyro_js::JsError::type_error(format!(
                    "Failed to execute 'scrollIntoView' on 'Element': The provided value '{text}' is not a valid enum value of type ScrollLogicalPosition."
                ))
            })?;
            Ok(true)
        };
        block_explicit = position("block", &mut block)?;
        // ScrollIntoViewContainer: "all" (the default) or "nearest".
        let container = o.get("container")?;
        if !container.is_undefined() {
            let text = dom_string(container)?;
            nearest = match text.as_str() {
                "all" => false,
                "nearest" => true,
                _ => {
                    return Err(pyro_js::JsError::type_error(format!(
                        "Failed to execute 'scrollIntoView' on 'Element': The provided value '{text}' is not a valid enum value of type ScrollIntoViewContainer."
                    )))
                }
            };
        }
        inline_explicit = position("inline", &mut inline)?;
    } else if !arg.is_undefined() && !arg.is_null() {
        block_explicit = true;
        if !arg.to_bool() {
            block = ScrollAlign::End;
        }
    }
    let page = &owner_page(n);
    let waiter = perform_scroll(page, behavior, &[], |dom, layout| {
        layout
            .scroll_into_view_script_targets(
                dom,
                n.id,
                block,
                inline,
                [!block_explicit, !inline_explicit],
                nearest,
            )
            .iter()
            .map(scroll_target_node)
            .collect()
    });
    if !nearest {
        let mut rect = {
            let dom = page.dom.borrow();
            let layout = page.layout();
            if layout.is_visible(&dom, n.id) {
                Some(layout.bounding_client_rect(&dom, n.id))
            } else {
                None
            }
        };
        let mut cur = page.clone();
        while let (Some(r), crate::page::FrameContainer::Frame(parent, owner)) = (rect, cur.container()) {
            if !crate::geometry_utils::same_origin(&cur, &parent)
                || !crate::permissions_policy::feature_allowed(&cur, "vertical-scroll")
            {
                break;
            }
            let placement = cur.frame_viewport_placement();
            let (fx, fy) = placement.map_or((0.0, 0.0), |(fx, fy, _, _)| (fx, fy));
            let mapped = {
                let dom = parent.dom.borrow();
                let layout = parent.layout();
                let owner_rect = layout.bounding_client_rect(&dom, owner);
                let (ox, oy) = layout.content_offset(&dom, owner).unwrap_or((0.0, 0.0));
                pyro_dom::layout::Rect {
                    x: owner_rect.x + ox + fx + r.x,
                    y: owner_rect.y + oy + fy + r.y,
                    width: r.width,
                    height: r.height,
                }
            };
            let _ = perform_scroll(&parent, behavior, &[], |dom, layout| {
                layout
                    .scroll_into_view_rect_script_targets(
                        dom,
                        owner,
                        mapped,
                        block,
                        inline,
                        [!block_explicit, !inline_explicit],
                        false,
                    )
                    .iter()
                    .map(scroll_target_node)
                    .collect()
            });
            rect = {
                let dom = parent.dom.borrow();
                let layout = parent.layout();
                let owner_rect = layout.bounding_client_rect(&dom, owner);
                let (ox, oy) = layout.content_offset(&dom, owner).unwrap_or((0.0, 0.0));
                Some(pyro_dom::layout::Rect {
                    x: owner_rect.x + ox + fx + r.x,
                    y: owner_rect.y + oy + fy + r.y,
                    width: r.width,
                    height: r.height,
                })
            };
            cur = parent;
        }
    }
    scroll_promise(s, page, waiter)
}

fn scroll_target_node(target: &pyro_dom::layout::ScrollTarget) -> Option<NodeId> {
    match *target {
        pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
        pyro_dom::layout::ScrollTarget::Viewport => None,
    }
}

pub(crate) fn scroll_into_view_if_needed<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let center_if_needed = a.get(0).is_undefined() || a.get(0).to_bool();
    let page = &owner_page(n);
    let moved =
        page.layout.borrow_mut().scroll_into_view_if_needed_script_targets(&page.dom.borrow(), n.id, center_if_needed);
    fire_scroll_targets(page, moved);
    Ok(s.undefined())
}

/// The viewport's scroll position (CSS px), for a history entry to persist.
pub fn viewport_scroll(page: &Rc<PageDom>) -> (i32, i32) {
    let layout = page.layout.borrow();
    (layout.scroll_x() as i32, layout.scroll_y() as i32)
}

/// Scrolls the viewport back to a history entry's persisted position: smoothly under the root's
/// `scroll-behavior: smooth`, as Chrome (WPT cssom-view `scroll-behavior-smooth-navigation`).
pub fn restore_viewport_scroll(page: &Rc<PageDom>, (x, y): (i32, i32)) {
    crate::animation_events::layout_flush(page, page.document());
    perform_scroll(page, ScrollBehavior::Auto, &[None], |dom, layout| {
        layout.window_scroll_to(dom, Some(x), Some(y)).then_some(None).into_iter().collect()
    });
}

/// HTML "scroll to the fragment", after a same-document navigation to `fragment` (the URL's
/// fragment, percent-encoded): the indicated part of the document is scrolled into view (block
/// start, inline nearest), or the top of the document for an empty fragment or `top`. Nothing
/// moves when no element is indicated.
pub fn scroll_to_fragment(page: &Rc<PageDom>, fragment: &str) {
    scroll_to_fragment_or(page, fragment, false);
}

/// [`scroll_to_fragment`] of a document load, which tries again until it can: true when there is
/// nothing more to do (the top of the document, or an element was scrolled to), false when no
/// element is indicated (yet).
pub fn try_scroll_to_fragment(page: &Rc<PageDom>, fragment: &str) -> bool {
    let decoded = percent_encoding::percent_decode_str(fragment).decode_utf8_lossy();
    if fragment.is_empty() || decoded.eq_ignore_ascii_case("top") {
        return true;
    }
    scroll_to_fragment_or(page, fragment, false)
}

/// URL Fragment Text Directives "scroll a range into view": the element holding the text a
/// directive matched (`node`, a text node) is centered in the viewport, as Chrome does, and so
/// is each same-origin ancestor frame's element showing it (a cross-origin parent is not
/// scrolled: it would learn where the text is).
pub fn scroll_to_text_match(page: &Rc<PageDom>, node: NodeId) {
    let el = {
        let dom = page.dom.borrow();
        if dom.node_type(node).ok() == Some(pyro_dom::NodeType::Element) { Some(node) } else { dom.parent_element(node).ok().flatten() }
    };
    let Some(el) = el else { return };
    scroll_centered(page, el);
    let mut current = page.clone();
    while let Some(crate::page::FrameContainer::Frame(parent, owner)) = current.hooks().map(|h| h.container()) {
        if parent.origin_key() != current.origin_key() {
            break;
        }
        scroll_centered(&parent, owner);
        current = parent;
    }
}

/// `el` scrolled into the center of every scrolling box around it, the viewport included.
fn scroll_centered(page: &Rc<PageDom>, el: NodeId) {
    use pyro_dom::layout::ScrollAlign;
    crate::animation_events::layout_flush(page, page.document());
    perform_scroll(page, ScrollBehavior::Auto, &[], |dom, layout| {
        layout
            .scroll_into_view_aligned_script_targets(dom, el, ScrollAlign::Center, ScrollAlign::Center)
            .iter()
            .map(scroll_target_node)
            .collect()
    });
}

/// [`scroll_to_fragment`] that, with `top_if_missing`, also scrolls to the top of the document
/// when no element is indicated (the Navigation API's "process scroll behavior", which Chrome
/// does for a missing fragment as for an empty one).
/// Scrolls an element (such as an `<iframe>` whose document scrolled to a fragment) into view
/// in its own document (`ScrollAlign::Start`, `ScrollAlign::Nearest`).
pub fn scroll_element_into_view(page: &Rc<PageDom>, el: NodeId) {
    use pyro_dom::layout::ScrollAlign;
    let doc = page.document();
    crate::animation_events::layout_flush(page, doc);
    if !page.dom.borrow().is_connected(el).unwrap_or(false) {
        return;
    }
    let mut scrolled = false;
    perform_scroll(page, ScrollBehavior::Auto, &[], |dom, layout| {
        let targets: Vec<_> = layout
            .scroll_into_view_aligned_script_targets(dom, el, ScrollAlign::Start, ScrollAlign::Nearest)
            .iter()
            .map(scroll_target_node)
            .collect();
        scrolled = !targets.is_empty();
        targets
    });
    if !scrolled {
        // Fallback for an HTML element (e.g. `<iframe>`) inside an SVG `<foreignObject x y>`:
        // Taffy may not reflect the SVG `<foreignObject>`'s x/y offset on the child box.
        let fo_pos = {
            let dom = page.dom.borrow();
            let mut cur = Some(el);
            let mut found = None;
            while let Some(n) = cur {
                if let Ok(e) = dom.element(n) {
                    if &*e.name.ns == "http://www.w3.org/2000/svg"
                        && str::eq_ignore_ascii_case(&e.name.local, "foreignobject")
                    {
                        let x = dom
                            .get_attribute(n, "x")
                            .ok()
                            .flatten()
                            .and_then(|s| s.trim().parse::<f64>().ok())
                            .map(|v| v.round() as i32);
                        let y = dom
                            .get_attribute(n, "y")
                            .ok()
                            .flatten()
                            .and_then(|s| s.trim().parse::<f64>().ok())
                            .map(|v| v.round() as i32);
                        if x.is_some() || y.is_some() {
                            found = Some((x, y));
                            break;
                        }
                    }
                }
                cur = dom.parent(n).ok().flatten();
            }
            found
        };
        if let Some((x, y)) = fo_pos {
            perform_scroll(page, ScrollBehavior::Auto, &[None], |dom, layout| {
                layout.window_scroll_to(dom, x, y).then_some(None).into_iter().collect()
            });
        }
    }
}

pub fn scroll_to_fragment_or_top(page: &Rc<PageDom>, fragment: &str) {
    scroll_to_fragment_or(page, fragment, true);
}

fn scroll_to_fragment_or(page: &Rc<PageDom>, fragment: &str, top_if_missing: bool) -> bool {
    use pyro_dom::layout::ScrollAlign;
    let doc = page.document();
    let decoded = percent_encoding::percent_decode_str(fragment).decode_utf8_lossy().into_owned();
    crate::animation_events::layout_flush(page, doc);
    let target = {
        let dom = page.dom.borrow();
        // HTML "find a potential indicated element": an element with the id, else the first `a`
        // with the name, for the fragment as it is, then percent-decoded.
        let find = |name: &str| {
            if name.is_empty() {
                return None;
            }
            dom.get_element_by_id(doc, name).ok().flatten().or_else(|| {
                dom.descendants(doc).ok().into_iter().flatten().find(|&n| {
                    dom.element(n).is_ok_and(|e| &*e.local_name() == "a")
                        && dom.get_attribute(n, "name").ok().flatten().is_some_and(|value| value == name)
                })
            })
        };
        find(fragment).or_else(|| find(&decoded))
    };
    // HTML "scroll to the fragment": the ancestor revealing algorithm runs on the target before
    // it is scrolled to; `beforematch` handlers may move, remove or hide it, so layout is
    // brought up to date again and a target no longer connected is not scrolled to.
    let target = target.filter(|&el| {
        reveal_ancestors(page, el);
        crate::animation_events::layout_flush(page, doc);
        page.dom.borrow().is_connected(el).unwrap_or(false)
    });
    // (Scrolled with behavior `auto`: the boxes' `scroll-behavior` decides.)
    match target {
        Some(el) => {
            // SVG 2 / HTML "scroll to the fragment": scrolling to an SVG element inside an
            // SVG document does not scroll the SVG document or its ancestor frames (HTML
            // elements inside `<foreignObject>` still scroll normally).
            let svg_target_in_svg_doc = {
                let dom = page.dom.borrow();
                let is_svg_doc = dom
                    .document_element(doc)
                    .ok()
                    .flatten()
                    .and_then(|root| dom.element(root).ok())
                    .is_some_and(|e| &*e.name.ns == "http://www.w3.org/2000/svg");
                let is_svg_el = dom.element(el).ok().is_some_and(|e| &*e.name.ns == "http://www.w3.org/2000/svg");
                is_svg_doc && is_svg_el
            };
            if svg_target_in_svg_doc {
                return true;
            }
            perform_scroll(page, ScrollBehavior::Auto, &[], |dom, layout| {
                layout
                    .scroll_into_view_aligned_script_targets(dom, el, ScrollAlign::Start, ScrollAlign::Nearest)
                    .iter()
                    .map(scroll_target_node)
                    .collect()
            });
            if let Some(hooks) = page.hooks() {
                hooks.scroll_frame_into_view();
            }
            // HTML: then "run the focusing steps for target, with the Document's viewport as the
            // fallback target": a focusable target takes focus (focus events fire), else the
            // viewport does, which leaves the document without a focused element (WPT
            // focus-changes-after-scroll-to-fragment).
            let focusable = {
                let layout = page.layout();
                let dom = page.dom.borrow();
                crate::input::is_focusable_area(&layout, &dom, el)
            };
            if focusable {
                crate::input::focus_element(page, el);
            } else {
                let focused = page.dom.borrow().focused(doc).ok().flatten();
                if let Some(focused) = focused {
                    crate::input::blur_element(page, focused);
                }
                page.sequential_start.set(Some(el));
                page.sequential_start_range.borrow_mut().take();
                page.sequential_start_tabindex.set(None);
                page.sequential_start_column.set(None);
            }
            true
        }
        None if top_if_missing || fragment.is_empty() || decoded.eq_ignore_ascii_case("top") => {
            perform_scroll(page, ScrollBehavior::Auto, &[None], |dom, layout| {
                layout.window_scroll_to(dom, Some(0), Some(0)).then_some(None).into_iter().collect()
            });
            true
        }
        None => false,
    }
}

/// HTML "ancestor revealing algorithm" on `node`: walking up the flat tree (a shadow root's
/// host stands for the root), the `hidden=until-found` elements and the closed `<details>`
/// whose content holds the walk are collected first, innermost first; then each closed
/// `<details>` opens, and each `hidden=until-found` element gets a bubbling `beforematch` and
/// loses its `hidden` attribute. The run stops at an element no longer connected, a `<details>`
/// already open, or an element whose `hidden` left the until-found state before its turn
/// (WPT html/editing/the-hidden-attribute).
pub fn reveal_ancestors(page: &Rc<PageDom>, node: NodeId) {
    use markup5ever::local_name;
    enum Reveal {
        Details(NodeId),
        UntilFound(NodeId),
    }
    fn until_found(dom: &pyro_dom::Dom, id: NodeId) -> bool {
        dom.element(id)
            .is_ok_and(|e| e.is_html() && e.attr("hidden").is_some_and(|v| v.eq_ignore_ascii_case("until-found")))
    }
    // `child` is in the content slot of `parent`, a closed `<details>`: any child but its
    // first `<summary>`.
    fn in_closed_details(dom: &pyro_dom::Dom, child: NodeId, parent: NodeId) -> bool {
        let Ok(p) = dom.element(parent) else { return false };
        if !p.is_html() || p.name.local != local_name!("details") || p.attr_local(&local_name!("open")).is_some() {
            return false;
        }
        let is_summary =
            |id: &NodeId| dom.element(*id).is_ok_and(|c| c.is_html() && c.name.local == local_name!("summary"));
        dom.children(parent).ok().and_then(|mut c| c.find(is_summary)) != Some(child)
    }
    let reveal = {
        let dom = page.dom.borrow();
        let mut reveal = Vec::new();
        let mut current = node;
        while let Some(parent) = dom.parent(current).ok().flatten() {
            if until_found(&dom, current) {
                reveal.push(Reveal::UntilFound(current));
            }
            if in_closed_details(&dom, current, parent) {
                reveal.push(Reveal::Details(parent));
            }
            current = dom.fragment_host(parent).ok().flatten().unwrap_or(parent);
        }
        reveal
    };
    for step in reveal {
        match step {
            Reveal::Details(details) => {
                let mut dom = page.dom.borrow_mut();
                if !dom.is_connected(details).unwrap_or(false)
                    || dom.get_attribute(details, "open").ok().flatten().is_some()
                {
                    return;
                }
                let _ = dom.set_attribute(details, "open", "");
            }
            Reveal::UntilFound(el) => {
                {
                    let dom = page.dom.borrow();
                    if !dom.is_connected(el).unwrap_or(false) || !until_found(&dom, el) {
                        return;
                    }
                }
                crate::input::fire_simple(page, el, "beforematch", true, false);
                let _ = page.dom.borrow_mut().remove_attribute(el, "hidden");
            }
        }
    }
}

fn fire_scroll_targets(page: &Rc<PageDom>, moved: Vec<pyro_dom::layout::ScrollTarget>) {
    for target in moved {
        fire_scroll(page, scroll_target_node(&target));
    }
}

/// `checkVisibility(options)`: `checkOpacity` / `opacityProperty` add the
/// opacity:0 test, `checkVisibilityCSS` / `visibilityProperty` the
/// visibility test, `contentVisibilityAuto` the `content-visibility: auto` skipped contents test
/// (CSSOM View, CheckVisibilityOptions).
pub(crate) fn check_visibility<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let mut opts = CheckVisibilityOptions::default();
    let mut content_visibility_auto = false;
    let arg = a.get(0);
    if !arg.is_undefined() && !arg.is_null() {
        let o = arg.as_object().ok_or_else(|| {
            pyro_js::JsError::type_error("Failed to execute 'checkVisibility': options is not an object.")
        })?;
        // Dictionary members are read in lexicographic order.
        let flag = |k: &str| o.get(k).map(|v| v.to_bool());
        let check_opacity = flag("checkOpacity")?;
        let check_visibility_css = flag("checkVisibilityCSS")?;
        content_visibility_auto = flag("contentVisibilityAuto")?;
        let opacity_property = flag("opacityProperty")?;
        let visibility_property = flag("visibilityProperty")?;
        opts.check_opacity = check_opacity || opacity_property;
        opts.check_visibility = check_visibility_css || visibility_property;
    }
    let page = &owner_page(n);
    let v = page.layout().check_visibility_script(&page.dom.borrow(), n.id, opts, content_visibility_auto);
    Ok(s.boolean(v))
}

/// pyro: the effective `zoom` of the element `el` (1 without a style): its scroll offsets are
/// laid out in its zoomed px, and script reads and writes them in its own CSS px, as Chromium
/// does (WPT cssom-view `scrollTo-zoom`).
fn element_zoom(page: &PageDom, el: NodeId) -> f64 {
    let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) else { return 1.0 };
    layout
        .style()
        .stylo_style(&dom, el)
        .map(|style| style.effective_zoom.value() as f64)
        .filter(|zoom| zoom.is_finite() && *zoom > 0.0)
        .unwrap_or(1.0)
}

/// CSSOM View: whether `el`'s scroll offsets are the viewport's, so that its
/// `scrollTop`, `scrollLeft` and `scroll*()` read and move the window: the
/// page document's `scrollingElement` (the document element, or the body
/// element in quirks mode).
fn scroll_role(page: &PageDom, el: NodeId) -> pyro_dom::layout::ScrollRole {
    use pyro_dom::layout::ScrollRole;
    let layout = page.layout();
    let dom = page.dom.borrow();
    let doc = page.document();
    if dom.node_document(el).ok() != Some(doc) {
        return ScrollRole::Element;
    }
    let quirks = dom.document_data(doc).is_ok_and(|d| d.quirks == pyro_dom::QuirksMode::Quirks);
    // The document's `scrollingElement` candidates only: an element elsewhere scrolls as itself.
    layout.scroll_role(&dom, el, quirks)
}

/// `Element.scroll()`, `scrollTo()` (`operation`) and `scrollBy()` (`by`): returns a scroll
/// promise ([`scroll_promise`]).
pub(crate) fn scroll_to<'s>(
    s: &Scope<'s>,
    n: &NodeData,
    a: Args<'s>,
    operation: &str,
    by: bool,
) -> JsResult<Value<'s>> {
    let (l, t, behavior) = scroll_options(&a, operation, "Element", to_scroll_number)?;
    let page = n.page();
    let role = scroll_role(page, n.id);
    // CSSOM View scroll(): the root element in quirks mode, a body whose overflow went to the viewport:
    // "terminate these steps".
    if role == pyro_dom::layout::ScrollRole::Nothing {
        return scroll_promise(s, page, None);
    }
    let viewport = role == pyro_dom::layout::ScrollRole::Viewport;
    let zoom = if viewport { 1.0 } else { element_zoom(page, n.id) };
    let (css_l, css_t) = (l, t);
    let (l, t) = (l.map(|v| round_scroll_offset(v * zoom)), t.map(|v| round_scroll_offset(v * zoom)));
    let target = (!viewport).then_some(n.id);
    let waiter = perform_scroll(page, behavior, &[target], |dom, layout| {
        let moved = match (viewport, by) {
            (true, true) => layout.window_scroll_by(dom, l, t),
            (true, false) => layout.window_scroll_to(dom, l, t),
            (false, true) => layout.element_scroll_by(dom, n.id, l, t),
            (false, false) => layout.element_scroll_to(dom, n.id, l, t),
        };
        // pyro: what script asked for reads back (a zoomed element's fractional offset).
        if !viewport && !by {
            layout.note_css_scroll(n.id, css_l, css_t, zoom);
        }
        moved.then_some(target).into_iter().collect()
    });
    scroll_promise(s, page, waiter)
}

pub(crate) enum PageScrollDir {
    Up,
    Down,
    Left,
    Right,
    BlockStart,
    BlockEnd,
    InlineStart,
    InlineEnd,
}

/// Executes an HTML `command` page-scroll action (`page-up`, `page-block-end`, etc.) on `target`.
pub(crate) fn command_page_scroll(page: &Rc<PageDom>, target: NodeId, dir: PageScrollDir) {
    use PageScrollDir::*;
    crate::animation_events::layout_flush(page, target);
    let role = scroll_role(page, target);
    if role == pyro_dom::layout::ScrollRole::Nothing {
        return;
    }
    let viewport = role == pyro_dom::layout::ScrollRole::Viewport;
    let (cw, ch, wm, rtl) = {
        let dom = page.dom.borrow();
        if !dom.is_connected(target).unwrap_or(false) {
            return;
        }
        let layout = page.layout();
        let cw = layout.client_width(&dom, target);
        let ch = layout.client_height(&dom, target);
        if cw <= 0.0 && ch <= 0.0 {
            return;
        }
        let wm = layout.computed_style_value(&dom, target, "writing-mode");
        let rtl = layout.computed_style_value(&dom, target, "direction") == "rtl";
        (cw, ch, wm, rtl)
    };
    let step_x = ((cw * 0.875).round() as i32).max(1);
    let step_y = ((ch * 0.875).round() as i32).max(1);
    let (dx, dy) = match dir {
        Up => (None, Some(-step_y)),
        Down => (None, Some(step_y)),
        Left => (Some(-step_x), None),
        Right => (Some(step_x), None),
        BlockStart | BlockEnd => {
            let end = matches!(dir, BlockEnd);
            match wm.as_str() {
                "vertical-rl" | "sideways-rl" => (Some(if end { -step_x } else { step_x }), None),
                "vertical-lr" | "sideways-lr" => (Some(if end { step_x } else { -step_x }), None),
                _ => (None, Some(if end { step_y } else { -step_y })),
            }
        }
        InlineStart | InlineEnd => {
            let end = matches!(dir, InlineEnd);
            let forward = if rtl { !end } else { end };
            match wm.as_str() {
                "vertical-rl" | "vertical-lr" => (None, Some(if forward { step_y } else { -step_y })),
                "sideways-lr" => (None, Some(if forward { -step_y } else { step_y })),
                _ => (Some(if forward { step_x } else { -step_x }), None),
            }
        }
    };
    let box_target = (!viewport).then_some(target);
    perform_scroll(page, ScrollBehavior::Auto, &[box_target], |dom, layout| {
        let moved = if viewport {
            layout.window_scroll_by(dom, dx, dy)
        } else {
            layout.element_scroll_by(dom, target, dx, dy)
        };
        moved.then_some(box_target).into_iter().collect()
    });
}

pub(crate) fn scroll_get<'s>(s: &Scope<'s>, n: &NodeData, top: bool) -> JsResult<Value<'s>> {
    // Reading a scroll offset sees the current layout (clamped to it).
    crate::animation_events::layout_flush(n.page(), n.id);
    clamp_scrolls(n.page(), false);
    let role = scroll_role(n.page(), n.id);
    // CSSOM View scrollTop/scrollLeft: zero for the root element in quirks mode and a body with no scrolling box.
    if role == pyro_dom::layout::ScrollRole::Nothing {
        return Ok(s.number(0.0));
    }
    let viewport = role == pyro_dom::layout::ScrollRole::Viewport;
    let layout = n.page().layout();
    if !viewport && !layout.axis_scrolls(&n.page().dom.borrow(), n.id, if top { pyro_dom::layout::Axis::Height } else { pyro_dom::layout::Axis::Width }) {
        return Ok(s.number(0.0));
    }
    Ok(s.number(match (viewport, top) {
        (true, true) => layout.scroll_y() as f64,
        (true, false) => layout.scroll_x() as f64,
        // Negative on an axis that scrolls from its end (right-to-left, reversed flex).
        (false, true) => layout.css_scroll(n.id, true, element_zoom(n.page(), n.id)),
        (false, false) => layout.css_scroll(n.id, false, element_zoom(n.page(), n.id)),
    }))
}

pub(crate) fn scroll_set(_s: &Scope<'_>, n: &NodeData, v: Value<'_>, top: bool) -> JsResult<()> {
    let value = to_scroll_number(v)?;
    let page = n.page();
    let role = scroll_role(page, n.id);
    if role == pyro_dom::layout::ScrollRole::Nothing {
        return Ok(());
    }
    let viewport = role == pyro_dom::layout::ScrollRole::Viewport;
    let zoom = if viewport { 1.0 } else { element_zoom(page, n.id) };
    let css = value;
    let value = round_scroll_offset(value * zoom);
    let target = (!viewport).then_some(n.id);
    // (Behavior `auto`: smooth under the box's `scroll-behavior: smooth`.)
    perform_scroll(page, ScrollBehavior::Auto, &[target], |dom, layout| {
        let moved = match (viewport, top) {
            (true, true) => layout.window_scroll_to(dom, None, Some(value)),
            (true, false) => layout.window_scroll_to(dom, Some(value), None),
            (false, true) => layout.set_scroll_top(dom, n.id, value),
            (false, false) => layout.set_scroll_left(dom, n.id, value),
        };
        if !viewport {
            let (x, y) = if top { (None, Some(css)) } else { (Some(css), None) };
            layout.note_css_scroll(n.id, x, y, zoom);
        }
        moved.then_some(target).into_iter().collect()
    });
    Ok(())
}

pub(crate) fn metric<'s>(s: &Scope<'s>, n: &NodeData, which: &str) -> JsResult<Value<'s>> {
    let page = &owner_page(n);
    crate::animation_events::layout_flush(page, n.id);
    let dom = page.dom.borrow();
    let l = page.layout();
    let metric = match which {
        "scrollWidth" => Metric::ScrollWidth,
        "scrollHeight" => Metric::ScrollHeight,
        "clientWidth" => Metric::ClientWidth,
        "clientHeight" => Metric::ClientHeight,
        "offsetTop" => Metric::OffsetTop,
        "offsetLeft" => Metric::OffsetLeft,
        "offsetWidth" => Metric::OffsetWidth,
        "offsetHeight" => Metric::OffsetHeight,
        _ => return Ok(s.number(0.0)),
    };
    let v = l.metric_css(&dom, n.id, metric);
    Ok(s.number(v))
}

/// `Element.currentCSSZoom` (CSSOM View): the element's effective `zoom`, 1 where it is not rendered.
pub(crate) fn current_css_zoom<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = &owner_page(n);
    crate::animation_events::layout_flush(page, n.id);
    let zoom = page.layout().effective_zoom(&page.dom.borrow(), n.id);
    Ok(s.number(zoom))
}

pub(crate) fn offset_parent<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let owner = &owner_page(n);
    let p = owner.layout().offset_parent(&owner.dom.borrow(), n.id);
    opt_node(s, n.page(), p)
}

pub(crate) fn inner_text<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    let dom = page.dom.borrow();
    let layout = page.layout();
    if layout.style().has_content_visibility_auto()
        || layout
            .style()
            .pseudo_text_transform(&dom, n.id, pyro_dom::style::PseudoElement::FirstLine)
            .is_some()
    {
        let _ = layout.synced_geometry_source(&dom);
    }
    let t = dom.inner_text(layout.style(), n.id).js()?;
    Ok(s.string(&t))
}

/// `HTMLElement.innerText`'s setter: the text of a `<script>` set through it is not trusted
/// ([`set_script_inner_text`] is `HTMLScriptElement.innerText`).
pub(crate) fn set_inner_text(_s: &Scope<'_>, n: &NodeData, v: Value<'_>) -> JsResult<()> {
    let text = null_to_empty(v)?;
    n.page().dom.borrow_mut().set_inner_text(n.id, &text).js()
}

/// `HTMLScriptElement.innerText`'s setter, a Trusted Types sink ("HTMLScriptElement innerText"):
/// the script is trusted with the compliant text ([[ScriptText]]).
pub(crate) fn set_script_inner_text(s: &Scope<'_>, n: &NodeData, v: Value<'_>) -> JsResult<()> {
    let text = crate::trusted_types::compliant_string(s, n.page(), crate::trusted_types::Kind::Script, v, "HTMLScriptElement innerText", true)?;
    let mut dom = n.page().dom.borrow_mut();
    dom.set_script_text(n.id, &text);
    dom.set_inner_text(n.id, &text).js()
}

pub(crate) fn set_outer_text(_s: &Scope<'_>, n: &NodeData, v: Value<'_>) -> JsResult<()> {
    let text = null_to_empty(v)?;
    n.page().dom.borrow_mut().set_outer_text(n.id, &text).js()
}

/// Element hit-testing for CDP input (top-most element at the point).
pub fn hit_test(page: &PageDom, x: f64, y: f64) -> Option<NodeId> {
    if page.dom.borrow().drawable_canvas_seen() {
        let hits = page.layout().elements_from_point(&page.dom.borrow(), x, y);
        return crate::html_in_canvas::adjust_hits(page, x, y, hits).into_iter().next();
    }
    page.layout().element_from_point(&page.dom.borrow(), x, y)
}

/// [`hit_test`] without image maps: the element whose box holds the point
/// (a usemap image, not its `area`).
pub fn hit_test_box(page: &PageDom, x: f64, y: f64) -> Option<NodeId> {
    page.layout().box_from_point(&page.dom.borrow(), x, y)
}

/// The `double x, double y` of `elementFromPoint`/`elementsFromPoint` (CSSOM View: plain `double`,
/// not `unrestricted`): both are required and a non-finite one (NaN included, which is what an
/// absent argument passed on as `undefined` converts to) is a TypeError (WPT `elementFromPoint-parameters`).
fn point_args(a: &Args<'_>, what: &str) -> JsResult<(f64, f64)> {
    a.require(2, what)?;
    let (x, y) = (a.get(0).to_number()?, a.get(1).to_number()?);
    if !x.is_finite() || !y.is_finite() {
        return Err(pyro_js::JsError::type_error(format!(
            "Failed to execute '{what}': The provided double value is non-finite."
        )));
    }
    Ok((x, y))
}

pub(crate) fn element_from_point<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let (x, y) = point_args(&a, "Document.elementFromPoint")?;
    let page = n.page();
    if n.id != page.document() {
        return Ok(s.null());
    }
    // Retargeted against the document: a hit inside a shadow tree is its
    // outermost host (CDP's `hit_test` stays un-retargeted, as Chrome's).
    let hit = if page.dom.borrow().drawable_canvas_seen() {
        // HTML-in-Canvas: the first of the hits a drawable canvas's drawn elements adjust.
        let hits = page.layout().elements_from_point(&page.dom.borrow(), x, y);
        crate::html_in_canvas::adjust_hits(page, x, y, hits).into_iter().next()
    } else {
        hit_test(page, x, y)
    };
    // CSSOM View "elementFromPoint": a point in the viewport that no box takes (the root and every
    // box `pointer-events: none`) is the root element's; only a point outside the viewport is null
    // (WPT pointerevents/pointerevent_root_hit_test).
    let hit = hit.or_else(|| {
        let (vw, vh) = {
            let layout = page.layout();
            (layout.viewport().width as f64, layout.viewport().height as f64)
        };
        if x >= 0.0 && y >= 0.0 && x < vw && y < vh {
            page.dom.borrow().document_element(page.document()).ok().flatten()
        } else {
            None
        }
    });
    let hit = hit.and_then(|h| page.dom.borrow().retarget_node(h, n.id));
    opt_node(s, page, hit)
}

/// If `(x, y)` hits fallback text inside a `display: contents` `<slot>` under `hit`, return that `<slot>`.
fn hit_slot_fallback(page: &PageDom, hit: NodeId, x: f64, y: f64) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let (node, _, _) = page.layout().caret_from_point(&dom, hit, x, y, &|_| true)?;
    if dom.node_type(node).ok() != Some(pyro_dom::NodeType::Text) {
        return None;
    }
    let parent = dom.parent_element(node).ok().flatten()?;
    dom.element(parent)
        .is_ok_and(|e| e.is_html() && &*e.name.local == "slot")
        .then_some(parent)
}

/// `ShadowRoot.elementFromPoint`: the document's hit, retargeted against
/// the shadow root (a host's for anything deeper, null outside its tree).
pub(crate) fn shadow_element_from_point<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let (x, y) = point_args(&a, "ShadowRoot.elementFromPoint")?;
    let page = n.page();
    let hit = hit_test(page, x, y).map(|h| hit_slot_fallback(page, h, x, y).unwrap_or(h));
    let retargeted = hit.and_then(|h| page.dom.borrow().retarget_node(h, n.id));
    opt_node(s, page, retargeted)
}

pub(crate) fn shadow_elements_from_point<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let (x, y) = point_args(&a, "ShadowRoot.elementsFromPoint")?;
    let page = n.page();
    let ids = page.layout().elements_from_point(&page.dom.borrow(), x, y);
    let slot_hit = ids.first().and_then(|&h| hit_slot_fallback(page, h, x, y));
    let mut out: Vec<NodeId> = Vec::new();
    {
        let dom = page.dom.borrow();
        if let Some(slot) = slot_hit.and_then(|h| dom.retarget_node(h, n.id)) {
            out.push(slot);
        }
        for id in ids {
            if let Some(r) = dom.retarget_node(id, n.id) {
                if out.last() != Some(&r) {
                    out.push(r);
                }
            }
        }
    }
    let mut vals = pyro_js::RootedVec::new();
    for id in out {
        vals.push(s, wrap_node(s, page, id)?.value());
    }
    Ok(s.array(&vals.iter(s).collect::<Vec<_>>())?.value())
}

pub(crate) fn elements_from_point<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let (x, y) = point_args(&a, "Document.elementsFromPoint")?;
    let page = n.page();
    let mut ids =
        if n.id == page.document() { page.layout().elements_from_point(&page.dom.borrow(), x, y) } else { Vec::new() };
    // HTML-in-Canvas: a drawable canvas's drawn elements, where they were drawn.
    let mut ids = crate::html_in_canvas::adjust_hits(page, x, y, std::mem::take(&mut ids));
    {
        // Retarget each hit against the document, dropping the repeats a
        // shadow tree's nodes collapse to (its host, once).
        let dom = page.dom.borrow();
        let mut out: Vec<NodeId> = Vec::with_capacity(ids.len());
        for id in ids.drain(..) {
            if let Some(r) = dom.retarget_node(id, n.id) {
                if out.last() != Some(&r) {
                    out.push(r);
                }
            }
        }
        ids = out;
    }
    let mut vals = pyro_js::RootedVec::new();
    for id in ids {
        vals.push(s, wrap_node(s, page, id)?.value());
    }
    Ok(s.array(&vals.iter(s).collect::<Vec<_>>())?.value())
}

/// Read-only computed style (`getComputedStyle`).
pub struct ComputedData {
    el: crate::collections::NodeHold,
    /// The `pseudoElt` argument, parsed.
    pseudo: pyro_dom::stylo::PseudoArg,
    /// Cached `(style_stamp, has_display, custom_names)` so iterating
    /// `getComputedStyle(el)` does not re-query `display` and custom property
    /// names on every index.
    list_cache: std::cell::RefCell<Option<((u64, u64, u32, u32), bool, Option<Rc<Vec<String>>>)>>,
    /// Cached `(observation_stamp, can_compute)` for same-document element queries
    /// when `animation_events` is already idle at that stamp.
    resolved_cache: std::cell::Cell<Option<((u64, u64, u32, u32), bool)>>,
    /// Small per-stamp cache of resolved property values `(stamp, [(prop, value)])`.
    prop_cache: std::cell::RefCell<Option<((u64, u64, u32, u32), Vec<(String, std::borrow::Cow<'static, str>)>)>>,
}

impl ComputedData {
    fn rendered_document(&self) -> Option<Rc<PageDom>> {
        rendered_document_for(&self.el)
    }

    /// The computed value of `name` for the element or its pseudo-element.
    pub(crate) fn value(&self, s: &Scope<'_>, name: &str) -> std::borrow::Cow<'static, str> {
        use pyro_dom::stylo::PseudoArg;
        use std::borrow::Cow;
        if matches!(self.pseudo, PseudoArg::Invalid) {
            return Cow::Borrowed("");
        }
        let home = &self.el.page;
        if !home.is_nested_frame() {
            if matches!(self.pseudo, PseudoArg::Element) {
                let dom = home.dom.borrow();
                let fast_layout = !dom.has_pending_style_checks()
                    && home.dirty_style_sheets.borrow().is_empty()
                    && home.dirty_constructed_sheets.borrow().is_empty();
                let layout = if fast_layout { home.layout.borrow() } else { home.layout() };
                let stamp = layout.style().observation_stamp(&dom);
                if home.animation_events.is_idle_at(&dom, stamp) {
                    if let Some((cached_stamp, can_compute)) = self.resolved_cache.get() {
                        if cached_stamp == stamp {
                            if !can_compute {
                                return Cow::Borrowed("");
                            }
                            {
                                let pc = self.prop_cache.borrow();
                                if let Some((pstamp, entries)) = pc.as_ref() {
                                    if *pstamp == stamp {
                                        if let Some((_, v)) = entries.iter().find(|(k, _)| k == name) {
                                            return v.clone();
                                        }
                                    }
                                }
                            }
                            let val = layout.computed_style_value_resolved_cow(&dom, self.el.id, name);
                            let mut pc = self.prop_cache.borrow_mut();
                            match pc.as_mut() {
                                Some((pstamp, entries)) if *pstamp == stamp => {
                                    if entries.len() < 32 {
                                        entries.push((name.to_owned(), val.clone()));
                                    }
                                }
                                _ => {
                                    let mut entries = Vec::with_capacity(8);
                                    entries.push((name.to_owned(), val.clone()));
                                    *pc = Some((stamp, entries));
                                }
                            }
                            return val;
                        }
                    }
                    if dom.owner_document(self.el.id).ok().flatten() == Some(home.document()) {
                        let can_compute = layout.can_compute_style(&dom, self.el.id);
                        self.resolved_cache.set(Some((stamp, can_compute)));
                        if !can_compute {
                            return Cow::Borrowed("");
                        }
                        let val = layout.computed_style_value_resolved_cow(&dom, self.el.id, name);
                        let mut entries = Vec::with_capacity(8);
                        entries.push((name.to_owned(), val.clone()));
                        *self.prop_cache.borrow_mut() = Some((stamp, entries));
                        return val;
                    }
                }
            }
            if home.dom.borrow().owner_document(self.el.id).ok().flatten() == Some(home.document()) {
                return match &self.pseudo {
                    PseudoArg::Element => {
                        crate::animation_events::observe(home, self.el.id);
                        home.layout().computed_style_value_cow(&home.dom.borrow(), self.el.id, name)
                    }
                    PseudoArg::Pseudo(pseudo) => {
                        if pseudo.transition_argument().is_some()
                            || *pseudo == pyro_dom::stylo::PseudoElement::ViewTransition
                        {
                            crate::view_transition::sync_if_active(s, home, self.el.id);
                        }
                        crate::animation_events::observe(home, self.el.id);
                        Cow::Owned(home.layout().computed_pseudo_style_value(&home.dom.borrow(), self.el.id, pseudo, name))
                    }
                    PseudoArg::NestedPseudo(outer, inner) => {
                        crate::animation_events::observe(home, self.el.id);
                        Cow::Owned(home.layout().computed_nested_pseudo_style_value(&home.dom.borrow(), self.el.id, outer, inner, name))
                    }
                    PseudoArg::Invalid => Cow::Borrowed(""),
                };
            }
        }
        let Some(page) = self.rendered_document() else { return Cow::Borrowed("") };
        match &self.pseudo {
            PseudoArg::Element => {
                crate::animation_events::observe(&page, self.el.id);
                page.layout().computed_style_value_cow(&page.dom.borrow(), self.el.id, name)
            }
            PseudoArg::Pseudo(pseudo) => {
                // A style flush too: the pseudo-element's transitions start at it.
                if pseudo.transition_argument().is_some()
                    || *pseudo == pyro_dom::stylo::PseudoElement::ViewTransition
                {
                    crate::view_transition::sync_if_active(s, &page, self.el.id);
                }
                crate::animation_events::observe(&page, self.el.id);
                Cow::Owned(page.layout().computed_pseudo_style_value(&page.dom.borrow(), self.el.id, pseudo, name))
            }
            PseudoArg::NestedPseudo(outer, inner) => {
                crate::animation_events::observe(&page, self.el.id);
                Cow::Owned(page.layout().computed_nested_pseudo_style_value(&page.dom.borrow(), self.el.id, outer, inner, name))
            }
            PseudoArg::Invalid => Cow::Borrowed(""),
        }
    }
}

/// A computed value as a JavaScript string: the realm's one string for a
/// keyword (`block`, `none`, `auto`: the same few dozen texts come back for
/// every element), a new string for anything else (lengths, colours, lists:
/// mostly distinct, where a shared string would cost more than it saves).
pub(crate) fn computed_string<'s>(s: &Scope<'s>, value: &str) -> Value<'s> {
    if !value.is_empty() && value.len() <= 24 && value.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        s.text_string(value)
    } else {
        s.string(value)
    }
}

/// A computed style's CSS properties, one getter each: Chrome's names
/// ([`crate::computed_properties`]), then its `epub*` aliases. Each entry is
/// the property whose value the getter reads. The engine's longhands Chrome
/// lacks (`line-clamp`, `mask-border-*`, `font-width`, ...) are not among them:
/// feature detection (`'lineClamp' in style`) must not find them.
pub(crate) fn computed_property_names() -> &'static [&'static str] {
    static NAMES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = crate::computed_properties::COMPUTED_PROPERTIES.to_vec();
        names.extend(crate::computed_properties::EPUB_ALIASES.iter().map(|&(_, property)| property));
        names
    })
}

/// Whether `name` (lowercase) is one of Chrome's computed properties.
pub(crate) fn chrome_computed_property(name: &str) -> bool {
    crate::computed_properties::COMPUTED_PROPERTIES.binary_search(&name).is_ok()
}

/// The engine's longhands a computed style lists (its indexed properties): those
/// Chrome has.
fn listed_longhands() -> &'static [&'static str] {
    static NAMES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names: Vec<&'static str> = pyro_dom::stylo::longhand_names()
            .iter()
            .copied()
            .filter(|name| chrome_computed_property(name))
            .collect();
        // CSSOM "getComputedStyle": lexicographic order, vendor-prefixed (`-webkit-*`) names after the standard ones.
        names.sort_unstable_by_key(|&name| (name.starts_with('-'), name));
        names.dedup();
        names
    })
}

/// Getter of the property `computed_property_names()[I]` (under each of its
/// names): an attribute of `CSSStyleDeclaration.prototype`, read through the
/// inline cache like any other, with the property chosen when the class is
/// defined. The getters are made by index, [`MAX_PROPERTIES`] of them.
fn property_getter<'s, const I: usize>(s: &Scope<'s>, c: &crate::css::StyleData) -> JsResult<Value<'s>> {
    let property = computed_property_names()[I];
    let Some(c) = c.as_computed() else {
        return Ok(s.string(""));
    };
    Ok(computed_string(s, &c.value(s, property)))
}

type ComputedGetter = for<'s> fn(&Scope<'s>, &crate::css::StyleData) -> JsResult<Value<'s>>;

macro_rules! property_getters_block {
    ($b:literal; $($i:literal),*) => { [ $( property_getter::<{ $b * 16 + $i }> as ComputedGetter ),* ] };
}
macro_rules! property_getters {
    ($($b:literal),*) => {
        [ $( property_getters_block!($b; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15) ),* ]
    };
}

/// Room for the property list; the class definition asserts that it fits.
const MAX_PROPERTIES: usize = 864;
/// The getters by property index, in blocks of 16.
static PROPERTY_GETTERS: [[ComputedGetter; 16]; MAX_PROPERTIES / 16] = property_getters!(
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
    31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53
);

/// The attribute names of each entry of [`computed_property_names`], each
/// with whether `for..in` lists it, as Chrome has them: the camel-cased name
/// (CSSOM "camel-cased attribute": `background-color` -> `backgroundColor`,
/// `-webkit-text-security` -> `webkitTextSecurity`) is listed; the dashed
/// name and, for a `-webkit-` property, the "webkit-cased attribute"
/// (`WebkitTextSecurity`) are found by name only; `float` is also
/// `cssFloat`, an attribute of the interface; the `epub*` aliases are found
/// by name only.
pub(crate) fn property_attribute_names() -> &'static [Vec<(&'static str, bool)>] {
    static NAMES: std::sync::OnceLock<Vec<Vec<(&'static str, bool)>>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let camel = |name: &str, upper_first: bool| {
            let mut out = String::with_capacity(name.len());
            let mut upper = upper_first;
            for ch in name.chars() {
                if ch == '-' {
                    upper = upper_first || !out.is_empty();
                } else if upper {
                    out.push(ch.to_ascii_uppercase());
                    upper = false;
                } else {
                    out.push(ch);
                }
            }
            out
        };
        let leak = |n: String| -> &'static str { Box::leak(n.into_boxed_str()) };
        let properties = computed_property_names();
        let ordinary = properties.len() - crate::computed_properties::EPUB_ALIASES.len();
        let mut all: Vec<Vec<(&'static str, bool)>> = properties[..ordinary]
            .iter()
            .map(|&name| {
                let mut names = Vec::with_capacity(3);
                let lower = camel(name, false);
                if lower == name {
                    names.push((name, true));
                } else {
                    names.push((leak(lower), true));
                    names.push((name, false));
                }
                if name == "float" {
                    names.push(("cssFloat", true));
                }
                if name.starts_with("-webkit-") {
                    names.push((leak(camel(name, true)), false));
                }
                names
            })
            .collect();
        all.extend(crate::computed_properties::EPUB_ALIASES.iter().map(|&(alias, _)| vec![(alias, false)]));
        all
    })
}

/// Every name of [`property_attribute_names`], with its property's index (a
/// name defined twice: the later, as on the prototype).
fn property_index_by_name() -> &'static rustc_hash::FxHashMap<&'static str, usize> {
    static INDEX: std::sync::OnceLock<rustc_hash::FxHashMap<&'static str, usize>> = std::sync::OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index = rustc_hash::FxHashMap::default();
        for (i, names) in property_attribute_names().iter().enumerate() {
            for &(name, _) in names {
                index.insert(name, i);
            }
        }
        index
    })
}

pub struct ComputedStyle;
impl JsClass for ComputedStyle {
    // CSSOM: a computed style is a `CSSStyleProperties` whose prototype is `CSSStyleProperties.prototype`.
    const NAME: &'static str = "CSSStyleProperties";
    type Data = crate::css::StyleData;
    type Parent = crate::css::CssStyleProperties;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
        let names = property_attribute_names();
        assert!(names.len() <= MAX_PROPERTIES, "CSS properties beyond the getter table: raise MAX_PROPERTIES");
        let mut own = Vec::with_capacity(names.len() * 2);
        for names in names.iter() {
            for &(name, enumerable) in names {
                // Chrome has the properties as named properties of the object
                // itself: the camel-cased names listed and enumerable, the
                // dashed and `Webkit` names own but unlisted, the `epub*`
                // aliases listed by getOwnPropertyNames only; `cssFloat` is
                // an attribute of the interface. The values stay with the
                // prototype's accessors, so reads stay inline-cached.
                let how = if name == "cssFloat" {
                    continue;
                } else if crate::computed_properties::EPUB_ALIASES.iter().any(|&(alias, _)| alias == name) {
                    pyro_js::OwnName::LISTED_HIDDEN
                } else if enumerable {
                    pyro_js::OwnName::ENUMERABLE
                } else {
                    pyro_js::OwnName::UNLISTED
                };
                own.push((name, how));
            }
        }
        // In Chrome's order: by code unit.
        own.sort_unstable_by_key(|&(name, _)| name);
        for (name, how) in own {
            def.own_property_name(name, how);
        }
        // An own name's value (a descriptor, spread, `Object.entries`) is
        // the property's, as Chrome's named property is, not whatever the
        // prototype chain holds after `Object.setPrototypeOf`.
        def.own_property_value(|s, c, name| {
            let Some(&i) = property_index_by_name().get(name) else { return Ok(None) };
            Ok(Some(PROPERTY_GETTERS[i / 16][i % 16](s, c)?))
        });
        def.named(false, |s, c, name| {
            let Some(&i) = property_index_by_name().get(name) else { return Ok(None) };
            Ok(Some(PROPERTY_GETTERS[i / 16][i % 16](s, c)?))
        });
    }
}

pub(crate) fn computed_length(c: &ComputedData) -> usize {
    if c.pseudo == pyro_dom::stylo::PseudoArg::Invalid {
        return 0;
    }
    let Some(page) = c.rendered_document() else { return 0 };
    let dom = page.dom.borrow();
    let layout = page.layout();
    let stamp = layout.style().observation_stamp(&dom);
    {
        let cache = c.list_cache.borrow();
        if let Some((cached_stamp, has_display, Some(names))) = &*cache {
            if *cached_stamp == stamp {
                return if *has_display { listed_longhands().len() + names.len() } else { 0 };
            }
        }
    }
    let has_display = !layout.computed_style_value(&dom, c.el.id, "display").is_empty();
    let names = Rc::new(if has_display {
        layout.style().computed_custom_names(&dom, c.el.id, &c.pseudo)
    } else {
        Vec::new()
    });
    *c.list_cache.borrow_mut() = Some((stamp, has_display, Some(names.clone())));
    if has_display { listed_longhands().len() + names.len() } else { 0 }
}

/// The property names a computed style lists (cached per style stamp).
fn computed_custom_names_cached(c: &ComputedData) -> Rc<Vec<String>> {
    let Some(page) = c.rendered_document() else { return Rc::new(Vec::new()) };
    let dom = page.dom.borrow();
    let layout = page.layout();
    let stamp = layout.style().observation_stamp(&dom);
    {
        let cache = c.list_cache.borrow();
        if let Some((cached_stamp, has_display, Some(names))) = &*cache {
            if *cached_stamp == stamp {
                return if *has_display { names.clone() } else { Rc::new(Vec::new()) };
            }
        }
    }
    let has_display = !layout.computed_style_value(&dom, c.el.id, "display").is_empty();
    let names = Rc::new(if has_display {
        layout.style().computed_custom_names(&dom, c.el.id, &c.pseudo)
    } else {
        Vec::new()
    });
    *c.list_cache.borrow_mut() = Some((stamp, has_display, Some(names.clone())));
    names
}

pub(crate) fn computed_item<'s>(scope: &Scope<'s>, computed: &ComputedData, index: usize) -> Option<Value<'s>> {
    if computed.pseudo == pyro_dom::stylo::PseudoArg::Invalid {
        return None;
    }
    let home = &computed.el.page;
    if !home.is_nested_frame() {
        let dom = home.dom.borrow();
        if !dom.has_pending_style_checks()
            && home.dirty_style_sheets.borrow().is_empty()
            && home.dirty_constructed_sheets.borrow().is_empty()
        {
            let layout = home.layout.borrow();
            let stamp = layout.style().observation_stamp(&dom);
            if let Some((cached_stamp, has_display, ref custom)) = *computed.list_cache.borrow() {
                if cached_stamp == stamp {
                    if !has_display {
                        return None;
                    }
                    let names = listed_longhands();
                    if let Some(&name) = names.get(index) {
                        return Some(scope.interned_string((index as u64, 5), name, false));
                    }
                    if let Some(custom) = custom {
                        return custom.get(index - names.len()).map(|name| scope.string(name));
                    }
                }
            }
        }
    }
    let names = computed_names(computed);
    if let Some(&name) = names.get(index) {
        return Some(scope.interned_string((index as u64, 5), name, false));
    }
    if names.is_empty() { return None; }
    computed_custom_names_cached(computed).get(index - names.len()).map(|name| scope.string(name))
}

fn computed_names(c: &ComputedData) -> &'static [&'static str] {
    if c.pseudo == pyro_dom::stylo::PseudoArg::Invalid {
        return &[];
    }
    let home = &c.el.page;
    if !home.is_nested_frame() {
        let dom = home.dom.borrow();
        if !dom.has_pending_style_checks() && dom.owner_document(c.el.id).ok().flatten() == Some(home.document()) {
            let layout = home.layout.borrow();
            let stamp = layout.style().observation_stamp(&dom);
            if let Some((cached_stamp, has_display, _)) = &*c.list_cache.borrow() {
                if *cached_stamp == stamp {
                    return if *has_display { listed_longhands() } else { &[] };
                }
            }
        }
    }
    let Some(page) = c.rendered_document() else { return &[] };
    let dom = page.dom.borrow();
    let layout = page.layout();
    let stamp = layout.style().observation_stamp(&dom);
    {
        let cache = c.list_cache.borrow();
        if let Some((cached_stamp, has_display, _)) = &*cache {
            if *cached_stamp == stamp {
                return if *has_display { listed_longhands() } else { &[] };
            }
        }
    }
    let has_display = !layout.computed_style_value(&dom, c.el.id, "display").is_empty();
    *c.list_cache.borrow_mut() = Some((stamp, has_display, None));
    if !has_display {
        return &[];
    }
    listed_longhands()
}

/// `window.getComputedStyle(el, pseudoElt)`.
pub fn get_computed_style<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: NodeId,
    pseudo_elt: Value<'s>,
) -> JsResult<Object<'s>> {
    let pseudo = if pseudo_elt.is_undefined() || pseudo_elt.is_null() {
        pyro_dom::stylo::PseudoArg::Element
    } else {
        pyro_dom::stylo::parse_pseudo_arg(&dom_string(pseudo_elt)?)
    };
    let obj = s.wrap::<ComputedStyle>(
        crate::css::StyleData::new_computed(ComputedData {
            el: crate::collections::NodeHold::new(page, el)?,
            pseudo,
            list_cache: std::cell::RefCell::new(None),
            resolved_cache: std::cell::Cell::new(None),
            prop_cache: std::cell::RefCell::new(None),
        }),
        None,
    )?;
    let proto = s.class_prototype::<crate::css::CssStyleProperties>()?;
    obj.set_prototype(proto);
    Ok(obj)
}

/// A live `MediaQueryList` (`PageDom::media_queries`): its target, query
/// text and the `matches` it last reported, so an emulation change fires
/// `change` only on the lists it flipped.
pub struct MediaQueryEntry {
    pub(crate) target: pyro_dom::events::TargetKey,
    pub(crate) query: Rc<pyro_dom::cssom::MediaQueryList>,
    pub(crate) media: String,
    pub(crate) last: std::cell::Cell<bool>,
}

/// `MediaQueryList`: an EventTarget whose `change` fires when the embedder's
/// viewport or media emulation flips `matches`. Each call creates a fresh
/// object, kept alive while it has change listeners.
pub struct MqlData {
    target: crate::target::EventTargetData,
    query: Rc<pyro_dom::cssom::MediaQueryList>,
    media: String,
}

impl Drop for MqlData {
    fn drop(&mut self) {
        let key = self.target.key;
        if let Ok(mut lists) = self.target.page.media_queries.try_borrow_mut() {
            lists.retain(|e| e.target != key);
        }
    }
}

pub struct MediaQueryList;
impl JsClass for MediaQueryList {
    const NAME: &'static str = "MediaQueryList";
    type Data = MqlData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &MqlData| &d.target);
        def.getter("media", |s, m| Ok(s.string(&m.media)));
        def.getter("matches", |s, m| {
            let dom = m.target.page.dom.borrow();
            let layout = m.target.page.layout();
            layout.style().sync_page_color_scheme(&dom);
            Ok(s.boolean(layout.style().matches_media_list(&m.query)))
        });
        // Legacy aliases of addEventListener/removeEventListener('change').
        def.method("addListener", 1, |s, m, a| {
            a.require(1, "MediaQueryList.addListener")?;
            mql_listener(s, m, "addEventListener", a.get(0))
        });
        def.method("removeListener", 1, |s, m, a| {
            a.require(1, "MediaQueryList.removeListener")?;
            mql_listener(s, m, "removeEventListener", a.get(0))
        });
        def.accessor(
            "onchange",
            |s, m| crate::target::event_handler(s, &m.target, "change"),
            |s, m, v| crate::target::set_event_handler(s, &m.target, "change", v),
        );
    }
}

fn mql_listener<'s>(s: &Scope<'s>, m: &MqlData, method: &str, listener: Value<'s>) -> JsResult<Value<'s>> {
    let object = crate::target::target_object(s, &m.target.page, m.target.key)?
        .ok_or_else(|| pyro_js::JsError::Type("Illegal invocation".into()))?;
    let f = object.get(method)?.as_object().filter(|f| f.is_function());
    if let Some(f) = f {
        f.call(Some(object), &[s.string("change"), listener])?;
    }
    Ok(s.undefined())
}

/// `window.matchMedia(query)`.
pub fn match_media<'s>(s: &Scope<'s>, page: &Rc<PageDom>, query: String) -> JsResult<Object<'s>> {
    let target = crate::target::EventTargetData::new(page);
    let key = target.wrapper_identity();
    let query = Rc::new(pyro_dom::cssom::MediaQueryList::parse(&query));
    let media = query.media();
    let last = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        layout.style().sync_page_color_scheme(&dom);
        layout.style().matches_media_list(&query)
    };
    page.media_queries.borrow_mut().push(MediaQueryEntry {
        target: target.key,
        query: query.clone(),
        media: media.clone(),
        last: std::cell::Cell::new(last),
    });
    s.wrap::<MediaQueryList>(MqlData { target, query, media }, key)
}

pub(crate) fn sync_media_listener(s: &Scope<'_>, object: Object<'_>) {
    let (page, key) = if let Some(list) = s.unwrap::<MediaQueryList>(object.value()) {
        (list.target.page.clone(), list.target.key)
    } else if let Some(cql) = s.unwrap::<ContainerQueryList>(object.value()) {
        (cql.target.page.clone(), cql.target.key)
    } else {
        return;
    };
    if page.dom.borrow().has_listener_for(key, "change") {
        crate::target::pin_target(s, &page, key, object);
    } else {
        crate::target::unpin_target(s, &page, key);
    }
}

/// Resolves the rendered `PageDom` currently owning `el` (including adopted documents
/// in the same frame tree), or `None` if in an inactive document or hidden iframe.
pub(crate) fn rendered_document_for(el: &crate::collections::NodeHold) -> Option<Rc<PageDom>> {
    let home = &el.page;
    let document = home.dom.borrow().owner_document(el.id).ok().flatten()?;
    let page = if home.document() == document {
        home.clone()
    } else {
        home.hooks()?.frame_tree().into_iter().find(|other| {
            other.document() == document && Rc::ptr_eq(&other.dom, &home.dom)
        })?
    };
    let mut frame = page.clone();
    while frame.is_nested_frame() {
        let crate::page::FrameContainer::Frame(parent, owner) = frame.container() else { return None };
        parent.layout().client_rect(&parent.dom.borrow(), owner)?;
        frame = parent;
    }
    Some(page)
}

/// Evaluates `query` for `el`, returning `None` when `el` belongs to an inactive document.
pub(crate) fn evaluate_container_query(
    el: &crate::collections::NodeHold,
    query: &pyro_dom::cssom::ContainerQueryList,
) -> Option<bool> {
    let page = rendered_document_for(el)?;
    let layout = page.layout();
    let dom = page.dom.borrow();
    Some(layout.matches_container_list(&dom, el.id, query))
}

/// A live `ContainerQueryList` (`PageDom::container_queries`): its target,
/// element hold, parsed query list, and last `matches` reported.
pub struct ContainerQueryEntry {
    pub(crate) target: pyro_dom::events::TargetKey,
    pub(crate) el: crate::collections::NodeHold,
    pub(crate) query: Rc<pyro_dom::cssom::ContainerQueryList>,
    pub(crate) last: std::cell::Cell<bool>,
}

/// `ContainerQueryList`: an EventTarget returned by `Element.matchContainer(query)`.
pub struct CqlData {
    target: crate::target::EventTargetData,
    el: crate::collections::NodeHold,
    query: Rc<pyro_dom::cssom::ContainerQueryList>,
}

impl Drop for CqlData {
    fn drop(&mut self) {
        let key = self.target.key;
        if let Ok(mut lists) = self.target.page.container_queries.try_borrow_mut() {
            lists.retain(|e| e.target != key);
        }
    }
}

pub struct ContainerQueryList;
impl JsClass for ContainerQueryList {
    const NAME: &'static str = "ContainerQueryList";
    type Data = CqlData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &CqlData| &d.target);
        def.getter("query", |s, c| Ok(s.string(c.query.query())));
        def.getter("matches", |s, c| Ok(s.boolean(evaluate_container_query(&c.el, &c.query).unwrap_or(false))));
        def.accessor(
            "onchange",
            |s, c| crate::target::event_handler(s, &c.target, "change"),
            |s, c, v| crate::target::set_event_handler(s, &c.target, "change", v),
        );
    }
}

/// `Element.prototype.matchContainer(query)`.
pub fn match_container<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    id: NodeId,
    query: String,
) -> JsResult<Object<'s>> {
    let parsed = pyro_dom::cssom::ContainerQueryList::parse(&query)
        .ok_or_else(|| pyro_js::JsError::dom("SyntaxError", "Invalid container query list."))?;
    let parsed = Rc::new(parsed);
    let el_hold = crate::collections::NodeHold::new(page, id)?;
    let entry_hold = crate::collections::NodeHold::new(page, id)?;
    let initial = evaluate_container_query(&el_hold, &parsed).unwrap_or(false);
    let target = crate::target::EventTargetData::new(page);
    let key = target.wrapper_identity();
    page.container_queries.borrow_mut().push(ContainerQueryEntry {
        target: target.key,
        el: entry_hold,
        query: parsed.clone(),
        last: std::cell::Cell::new(initial),
    });
    s.wrap::<ContainerQueryList>(CqlData { target, el: el_hold, query: parsed }, key)
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<ComputedStyle>();
    engine.register::<MediaQueryList>();
    engine.register::<ContainerQueryList>();
}
