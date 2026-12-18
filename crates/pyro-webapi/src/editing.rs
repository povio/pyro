//! The document selection and editing in contenteditable hosts: caret
//! placement, insertText/delete/insertParagraph with beforeinput/input, caret
//! keys and selectionchange. Modelled on headless Chromium (Playwright
//! 1.59.1) for the operations Playwright and ProseMirror-based editors use.
//!
//! The selection is per document (shared by every world's `Selection`
//! object), as in browsers. Boundary points are not adjusted by unrelated DOM
//! mutations (no live-range updates); editing operations set the caret
//! explicitly, and a boundary node that leaves the document clears the
//! selection when read.

mod character;
mod child_line;
pub(crate) mod paragraph_join;
mod target_range;
pub(crate) use target_range::rendered;
mod whitespace;
pub(crate) use whitespace::invisible_formatting_space;

use std::rc::Rc;

use pyro_dom::{Dom, NodeId, NodeType};

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;
use crate::target::fire;

/// A boundary point: (node, offset in UTF-16 units or child index).
pub type Point = (NodeId, u32);

/// The document selection: its range (shared with the Range objects script
/// holds for it) and its direction.
pub(crate) struct DocSelection {
    pub(crate) range: Rc<crate::range::RangeOwner>,
    /// The focus is the range's start.
    backward: bool,
    /// An edit can project both ends of a directed range onto one visible
    /// caret. Explicit collapse starts a fresh, directionless selection.
    pub(crate) retained_backward: Option<bool>,
    /// The Range object each realm sees as `getRangeAt(0)`.
    pub(crate) wrappers: Vec<(pyro_js::RealmId, pyro_js::Persistent)>,
    /// The nodes a selection made by a gesture, by typing or by
    /// `collapse()`/`extend()` was set on. As measured in Chromium, such a
    /// selection is gone once one of them leaves the document; a range
    /// script added follows its live boundary points instead.
    origin: Option<(crate::collections::NodeHold, crate::collections::NodeHold)>,
    /// Separate live endpoints for shadow selections, which can span trees
    /// and follow removal of a shadow host. The exposed Range stays in one tree.
    pub(crate) composed: Option<Rc<crate::range::RangeOwner>>,
    pub(crate) cross_tree: bool,
    pub(crate) directionless: bool,
}

// ----- selection state ----------------------------------------------------------

pub(crate) fn connected(page: &PageDom, node: NodeId) -> bool {
    let dom = page.dom.borrow();
    dom.is_connected(node).unwrap_or(false) && dom.node_document(node).ok() == Some(page.document())
}

/// (anchor, focus), or None when there is no selection.
pub fn selection(page: &PageDom) -> Option<(Point, Point)> {
    let sel = page.selection.borrow();
    let s = sel.as_ref()?;
    let (start, end) = (s.range.live.start(), s.range.live.end());
    let (a, f) = if s.backward { (end, start) } else { (start, end) };
    let origin = s.origin.as_ref().map(|(a, f)| (a.id, f.id));
    let cross_tree = s.composed.as_ref().filter(|_| s.cross_tree).map(|r| (r.live.start(), r.live.end()));
    let shadow_host_removed = !s.cross_tree
        && s.composed.as_ref().is_some_and(|c| {
            let dom = page.dom.borrow();
            dom.root_node(c.live.start().0, false).ok() != dom.root_node(a.0, false).ok()
                || dom.root_node(c.live.end().0, false).ok() != dom.root_node(f.0, false).ok()
        });
    drop(sel);
    if shadow_host_removed {
        return None;
    }
    if origin.is_some_and(|(a, f)| !connected(page, a) || !connected(page, f)) {
        return None;
    }
    if let Some(points) = cross_tree {
        return Some(points);
    }
    (connected(page, a.0) && connected(page, f.0)).then_some((a, f))
}

/// Legacy Selection endpoint getters expose the single-tree live range.
pub(crate) fn legacy_endpoints(page: &PageDom) -> Option<(Point, Point)> {
    let points = selection(page)?;
    let state = page.selection.borrow();
    let selection = state.as_ref()?;
    if selection.cross_tree {
        return Some((selection.range.live.start(), selection.range.live.end()));
    }
    Some(points)
}

/// Composed snapshots follow live boundary adjustments even when a gesture
/// selection's original node was removed and its legacy getters are empty.
pub(crate) fn composed_points(page: &PageDom) -> Option<(Point, Point)> {
    let selection = page.selection.borrow();
    let sel = selection.as_ref()?;
    let range = &sel.range.live;
    let mut points = (range.start(), range.end());
    if let Some(shadow) = &sel.composed {
        if sel.cross_tree || !connected(page, points.0.0) || !connected(page, points.1.0) {
            points = (shadow.live.start(), shadow.live.end());
        }
    }
    (connected(page, points.0.0) && connected(page, points.1.0)).then_some(points)
}

/// Keep a collapsed shadow caret available to composed snapshots after its
/// host is removed. The live Range held by script remains in its own tree.
pub(crate) fn track_composed_caret(page: &Rc<PageDom>) {
    let mut slot = page.selection.borrow_mut();
    let Some(sel) = slot.as_mut() else { return };
    let caret = sel.range.live.start();
    if sel.composed.is_some() || sel.range.live.end() != caret
        || page.dom.borrow().root_node(caret.0, false).ok() == Some(page.document())
    {
        return;
    }
    if let Ok(composed) = crate::range::RangeOwner::new(page, caret, caret) {
        composed.live.track_shadow_host_removal();
        sel.composed = Some(composed);
    }
}

/// (start, end) in document order.
pub fn selection_range(page: &PageDom) -> Option<(Point, Point)> {
    let (a, f) = selection(page)?;
    Some(if compare(page, a, f) <= 0 { (a, f) } else { (f, a) })
}

/// (start, end) in composed (flat-tree) order, preserving cross-shadow-boundary selections for painting.
pub fn composed_selection_range(page: &PageDom) -> Option<(Point, Point)> {
    let (a, f) = composed_points(page)?;
    let dom = page.dom.borrow();
    let order = crate::range::composed_order(&dom, a, f)
        .unwrap_or_else(|_| crate::range::compare_boundary_points_dom(&dom, a, f));
    Some(if order <= 0 { (a, f) } else { (f, a) })
}

/// Selects from `anchor` to `focus` with a new range (as `collapse()` and
/// `extend()` do).
pub fn set_selection(page: &Rc<PageDom>, anchor: Point, focus: Point) {
    set_selection_points(page, anchor, focus, None);
}

pub(crate) fn set_adjusted_caret(page: &Rc<PageDom>, caret: Point, backward: bool) {
    set_selection_points(page, caret, caret, Some(backward));
}

pub(crate) fn set_directionless_selection(page: &Rc<PageDom>, anchor: Point, focus: Point) {
    set_selection_points(page, anchor, focus, None);
    if anchor != focus {
        if let Some(sel) = page.selection.borrow_mut().as_mut() {
            sel.directionless = true;
        }
    }
}

fn set_selection_points(page: &Rc<PageDom>, anchor: Point, focus: Point, retained_backward: Option<bool>) {
    page.last_selected_control.set(None);
    let changed = selection(page) != Some((anchor, focus));
    let same_tree = {
        let dom = page.dom.borrow();
        dom.root_node(anchor.0, false).ok() == dom.root_node(focus.0, false).ok()
    };
    let backward = if same_tree {
        compare(page, anchor, focus) > 0
    } else {
        crate::range::composed_order(&page.dom.borrow(), anchor, focus).is_ok_and(|order| order > 0)
    };
    let (start, end) = match (same_tree, backward) {
        (false, true) => (anchor, anchor),
        (false, false) => (focus, focus),
        (true, true) => (focus, anchor),
        (true, false) => (anchor, focus),
    };
    let cross_tree = !same_tree;
    let in_shadow = cross_tree || page.dom.borrow().root_node(anchor.0, false).ok() != Some(page.document());
    let composed = if in_shadow {
        let Ok(range) = crate::range::RangeOwner::new(page, anchor, focus) else { return };
        range.live.track_shadow_host_removal();
        Some(range)
    } else {
        None
    };
    let Ok(range) = crate::range::RangeOwner::new(page, start, end) else { return };
    let origin = None;
    let old = page.selection.replace(Some(DocSelection { range, backward, retained_backward, wrappers: Vec::new(), origin, composed, cross_tree, directionless: false }));
    drop(old);
    sync_selection_hint(page);
    if changed {
        page.typing_values.take();
        queue_selectionchange(page);
    }
}

/// Retarget the selection after an edit while maintaining its associated
/// live Range and any Range objects already held by script.
pub(crate) fn retarget_selection(page:&Rc<PageDom>, anchor:Point, focus:Point) {
    let previous=selection(page);
    let backward=compare(page,anchor,focus)>0;
    let (start,end)=if backward{(focus,anchor)}else{(anchor,focus)};
    let mut slot=page.selection.borrow_mut();
    let Some(current)=slot.as_mut() else{return};
    if page.dom.borrow_mut().set_live_range(&current.range.live,start,end).is_err(){return;}
    current.backward=backward;
    current.retained_backward=None;
    current.cross_tree=false;
    current.composed=None;
    current.directionless=false;
    if current.origin.is_some() {
        current.origin=crate::collections::NodeHold::new(page,anchor.0).ok()
            .zip(crate::collections::NodeHold::new(page,focus.0).ok());
    }
    drop(slot);
    if previous!=Some((anchor,focus)){queue_selectionchange(page);}
}

/// `addRange()`: `range` becomes the selection's range, `wrapper` being the
/// Range object script passed in its realm.
pub(crate) fn set_selection_range(
    page: &Rc<PageDom>,
    range: Rc<crate::range::RangeOwner>,
    wrapper: Option<(pyro_js::RealmId, pyro_js::Persistent)>,
) {
    let selection = DocSelection {
        range,
        backward: false,
        retained_backward: None,
        wrappers: wrapper.into_iter().collect(),
        origin: None,
        cross_tree: false,
        composed: None,
        directionless: false,
    };
    page.typing_values.take();
    let old = page.selection.replace(Some(selection));
    drop(old);
    sync_selection_hint(page);
    queue_selectionchange(page);
}

/// pyro: tells the document the selection's live range, which `content-visibility: auto`
/// relevance follows (`Dom::set_selection_hint`).
fn sync_selection_hint(page: &Rc<PageDom>) {
    let range = page.selection.borrow().as_ref().map(|s| s.range.live.clone());
    // (A caller that holds the DOM leaves the hint as it was: relevance follows the selection at
    // the next change.)
    if let Ok(mut dom) = page.dom.try_borrow_mut() {
        dom.set_selection_hint(range.as_ref());
    }
}

pub(crate) fn selection_endpoints(page: &PageDom) -> Option<(Point, Point)> {
    let sel = page.selection.borrow();
    let s = sel.as_ref()?;
    Some((s.range.live.start(), s.range.live.end()))
}

pub(crate) fn snap_selection_after_move_before(
    page: &Rc<PageDom>,
    moved: NodeId,
    old_start: Point,
    old_end: Point,
) {
    let Some((new_start, new_end)) = selection_endpoints(page) else { return };
    if new_start == old_start && new_end == old_end {
        return;
    }
    let has_visible_text = |dom: &Dom, n: NodeId| -> Option<u32> {
        if !is_text(dom, n) {
            return None;
        }
        let s = dom.text_content_ref(n).ok().flatten()?;
        (!s.trim().is_empty()).then_some(s.encode_utf16().count() as u32)
    };
    let snap = |dom: &Dom, pt: Point| -> Point {
        if is_text(dom, pt.0) {
            return pt;
        }
        let Ok(children) = dom.children(pt.0) else { return pt };
        let kids: Vec<NodeId> = children.collect();
        let k = (pt.1 as usize).min(kids.len());
        for &c in kids[..k].iter().rev() {
            if let Ok(desc) = dom.descendants(c) {
                let mut last = None;
                for d in desc {
                    if let Some(len) = has_visible_text(dom, d) {
                        last = Some((d, len));
                    }
                }
                if let Some(found) = last {
                    return found;
                }
            }
        }
        for &c in &kids[k..] {
            if let Ok(desc) = dom.descendants(c) {
                for d in desc {
                    if has_visible_text(dom, d).is_some() {
                        return (d, 0);
                    }
                }
            }
        }
        pt
    };
    let (snapped_start, snapped_end) = {
        let dom = page.dom.borrow();
        let s = if new_start != old_start { snap(&dom, new_start) } else { new_start };
        let e = if new_end != old_end { snap(&dom, new_end) } else { new_end };
        (s, e)
    };
    // If `end` was moved before `start` (inverting the selection), collapse to `start`.
    let (final_start, final_end) = if new_start == old_start && new_end != old_end && compare(page, (moved, 0), snapped_start) <= 0 {
        (snapped_start, snapped_start)
    } else if compare(page, snapped_start, snapped_end) > 0 {
        (snapped_end, snapped_end)
    } else {
        (snapped_start, snapped_end)
    };
    let sel = page.selection.borrow();
    if let Some(s) = sel.as_ref() {
        let _ = page.dom.borrow_mut().set_live_range(&s.range.live, final_start, final_end);
    }
}

pub fn clear_selection(page: &Rc<PageDom>) {
    page.typing_values.take();
    let old = page.selection.take();
    if old.is_some() {
        drop(old);
        sync_selection_hint(page);
        queue_selectionchange(page);
    }
}

/// `selectionchange` at the document, coalesced into one pending task.
pub(crate) fn queue_selectionchange(page: &Rc<PageDom>) {
    queue_selectionchange_at(page, None);
}

/// A text control's selectionchange bubbles from the control, even if
/// several controls changed during the same task.
pub(crate) fn queue_control_selectionchange(page: &Rc<PageDom>, control: NodeId) {
    // Chromium reports changes inside a shadow tree on the document.
    let in_shadow = {
        let dom = page.dom.borrow();
        dom.shadow_root_count() != 0 && dom.root_node(control, false).and_then(|root| dom.is_shadow_root(root)).unwrap_or(false)
    };
    queue_selectionchange_at(page, (!in_shadow).then_some(control));
}

fn queue_selectionchange_at(page: &Rc<PageDom>, target: Option<NodeId>) {
    let doc = page.document();
    let at = target.unwrap_or(doc);
    if !page.selectionchange_pending.borrow_mut().insert(at) {
        return;
    }
    let p = page.clone();
    page.post_task(Box::new(move || {
        p.selectionchange_pending.borrow_mut().remove(&at);
        if !p.is_disposed() && p.document() == doc {
            crate::input::fire_simple(&p, at, "selectionchange", target.is_some(), false);
        }
    }));
}

/// Boundary point comparison: -1, 0, 1.
pub fn compare(page: &PageDom, a: Point, b: Point) -> i8 {
    crate::range::compare_boundary_points(page, a, b).unwrap_or(0)
}

// ----- editing hosts -------------------------------------------------------------

pub(crate) fn editable_attr(dom: &Dom, el: NodeId) -> Option<bool> {
    let v = dom.get_attribute(el, "contenteditable").ok().flatten()?;
    Some(match v.to_ascii_lowercase().as_str() {
        "" | "true" | "plaintext-only" => true,
        "false" => false,
        _ => return None,
    })
}

/// Whether `node` is editable content (inside a contenteditable element).
pub fn is_editable(dom: &Dom, node: NodeId) -> bool {
    let mut cur = if dom.node_type(node).ok() == Some(NodeType::Element) {
        Some(node)
    } else {
        dom.parent_element(node).ok().flatten()
    };
    if cur.is_some_and(|el| dom.is_inert(el)) {
        return false;
    }
    while let Some(c) = cur {
        if let Some(v) = editable_attr(dom, c) {
            return v;
        }
        cur = dom.parent_element(c).ok().flatten();
    }
    in_design_mode_content(dom, node)
}

/// Whether `node` is content a designMode document makes editable: the document element and
/// what is in it, in the document's own tree (not a shadow tree).
pub fn in_design_mode_content(dom: &Dom, node: NodeId) -> bool {
    let Ok(doc) = dom.node_document(node) else { return false };
    if !dom.design_mode(doc) {
        return false;
    }
    dom.document_element(doc).ok().flatten().is_some_and(|root| dom.contains(root, node).unwrap_or(false))
}

/// The editing host of `node`: the outermost editable ancestor-or-self.
pub fn editing_host(dom: &Dom, node: NodeId) -> Option<NodeId> {
    if !is_editable(dom, node) {
        return None;
    }
    let mut host = None;
    let mut cur = if dom.node_type(node).ok() == Some(NodeType::Element) {
        Some(node)
    } else {
        dom.parent_element(node).ok().flatten()
    };
    while let Some(c) = cur {
        if !is_editable(dom, c) {
            break;
        }
        host = Some(c);
        cur = dom.parent_element(c).ok().flatten();
    }
    host
}

pub(crate) fn local(dom: &Dom, n: NodeId) -> String {
    dom.element(n).map(|e| e.local_name().to_string()).unwrap_or_default()
}

pub(crate) fn is_text(dom: &Dom, n: NodeId) -> bool {
    matches!(dom.node_type(n), Ok(NodeType::Text | NodeType::CDataSection))
}

/// Elements a caret descends into (not void/replaced ones).
pub(crate) fn is_container(dom: &Dom, n: NodeId) -> bool {
    dom.element(n).is_ok_and(|el| {
        !(el.is_html() && pyro_dom::serialize::is_void(el.local_name()))
            && !matches!(el.local_name().as_ref(), "iframe" | "video" | "canvas" | "svg")
    })
}

/// Elements rendered as atomic replaced/widget boxes for deletion (including
/// `<object>` with `data`/`type`, `<meter>`, `<progress>`, and `<audio>`), which
/// `is_container` treats separately from split/insertParagraph boundaries.
pub(crate) fn is_atomic_replaced(dom: &Dom, n: NodeId) -> bool {
    !is_container(dom, n)
        || dom.element(n).is_ok_and(|el| {
            matches!(&**el.local_name(), "meter" | "progress" | "audio")
                || (&**el.local_name() == "object"
                    && (dom.has_attribute(n, "data").unwrap_or(false)
                        || dom.has_attribute(n, "type").unwrap_or(false)))
        })
}

const BLOCKS: &[&str] = &[
    "p",
    "div",
    "li",
    "ul",
    "ol",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "pre",
    "section",
    "article",
    "header",
    "footer",
    "td",
    "th",
    "dd",
    "dt",
];

pub(crate) fn is_block(dom: &Dom, n: NodeId) -> bool {
    BLOCKS.contains(&local(dom, n).as_str())
}

pub(crate) fn is_layout_block(page: &PageDom, dom: &Dom, n: NodeId) -> bool {
    if !is_container(dom, n)
        || matches!(local(dom, n).as_str(), "html" | "head" | "body")
        || (in_text_only_element(dom, n) && local(dom, n) != "xmp")
    {
        return false;
    }
    let display = page.layout().computed_style_value(dom, n, "display");
    if display.is_empty() {
        return is_block(dom, n);
    }
    if matches!(
        display.as_str(),
        "inline" | "inline-block" | "inline-flex" | "inline-grid" | "inline-table" | "contents" | "none"
    ) {
        return false;
    }
    is_block(dom, n)
        || matches!(
            display.as_str(),
            "block" | "flow-root" | "list-item" | "flex" | "grid" | "table-cell" | "table-caption"
        )
}

pub(crate) fn enclosing_html(dom: &Dom, mut node: NodeId, names: &[&str]) -> Option<NodeId> {
    loop {
        if dom.element(node).is_ok_and(|e| e.is_html() && names.contains(&&**e.local_name())) { return Some(node); }
        node = dom.parent_element(node).ok()??;
    }
}

/// The block containing `node` inside `host` (the host itself when none).
pub(crate) fn block_of(dom: &Dom, node: NodeId, host: NodeId) -> NodeId {
    let mut cur = if is_text(dom, node) { dom.parent(node).ok().flatten() } else { Some(node) };
    while let Some(c) = cur {
        if c == host || is_block(dom, c) {
            return c;
        }
        cur = dom.parent(c).ok().flatten();
    }
    host
}

pub(crate) fn layout_block_of(page: &PageDom, dom: &Dom, node: NodeId, host: NodeId) -> NodeId {
    let mut cur = if is_text(dom, node) { dom.parent(node).ok().flatten() } else { Some(node) };
    while let Some(c) = cur {
        if c == host || is_layout_block(page, dom, c) {
            return c;
        }
        cur = dom.parent(c).ok().flatten();
    }
    host
}

pub(crate) fn len(dom: &Dom, n: NodeId) -> u32 {
    if is_text(dom, n) {
        dom.char_length(n).unwrap_or(0)
    } else {
        dom.child_count(n).unwrap_or(0)
    }
}

/// A position moved forward into the first leaf at it (text start or
/// before a void element).
pub(crate) fn deep_forward(dom: &Dom, (mut n, mut off): Point) -> Point {
    loop {
        if is_text(dom, n) || off >= dom.child_count(n).unwrap_or(0) {
            return (n, off);
        }
        let Some(c) = dom.child_at(n, off).ok().flatten() else { return (n, off) };
        if is_text(dom, c) {
            return (c, 0);
        }
        if !is_container(dom, c) {
            return (n, off);
        }
        (n, off) = (c, 0);
    }
}

/// A position moved backward into the last leaf before it.
pub(crate) fn deep_backward(dom: &Dom, (mut n, mut off): Point) -> Point {
    loop {
        if is_text(dom, n) || off == 0 {
            return (n, off);
        }
        let Some(c) = dom.child_at(n, off - 1).ok().flatten() else { return (n, off) };
        if is_text(dom, c) {
            return (c, len(dom, c));
        }
        if !is_container(dom, c) {
            return (n, off);
        }
        (n, off) = (c, len(dom, c));
    }
}

/// Descend into a nearby leaf only while each edge stays in the same
/// editing host. A non-editable child is an atomic boundary for typing.
fn editable_edge(dom: &Dom, mut point: Point, forward: bool) -> Point {
    let host = editing_host(dom, point.0);
    while !is_text(dom, point.0) {
        let index = if forward { Some(point.1) } else { point.1.checked_sub(1) };
        let Some(child) = index.and_then(|i| dom.child_at(point.0, i).ok().flatten()) else { break };
        if (!is_text(dom, child) && !is_container(dom, child)) || editing_host(dom, child) != host {
            break;
        }
        point = (child, if forward { 0 } else { len(dom, child) });
    }
    point
}

pub fn host_start(dom: &Dom, host: NodeId) -> Point {
    editable_edge(dom, (host, 0), true)
}

pub fn host_end(dom: &Dom, host: NodeId) -> Point {
    editable_edge(dom, (host, len(dom, host)), false)
}

/// Next/previous text node after/before `n` in tree order inside `within`.
fn adjacent_text(dom: &Dom, n: NodeId, within: NodeId, forward: bool) -> Option<NodeId> {
    let all: Vec<NodeId> = dom.descendants(within).ok()?.filter(|&d| is_text(dom, d)).collect();
    let i = all.iter().position(|&t| t == n);
    match (i, forward) {
        (Some(i), true) => all.get(i + 1).copied(),
        (Some(i), false) => i.checked_sub(1).map(|j| all[j]),
        (None, true) => all.into_iter().find(|&t| crate::range::compare_boundary_points_dom(dom, (t, 0), (n, 0)) > 0),
        (None, false) => {
            all.into_iter().rev().find(|&t| crate::range::compare_boundary_points_dom(dom, (t, 0), (n, 0)) < 0)
        }
    }
}

// ----- events ------------------------------------------------------------------------

pub(crate) fn input_event(
    page: &Rc<PageDom>,
    host: NodeId,
    ty: &str,
    input_type: &str,
    data: Option<&str>,
    cancelable: bool,
) -> bool {
    input_event_with(page, host, ty, input_type, data, None, cancelable)
}

/// An InputEvent, with `InputEvent.dataTransfer` (paste and insertHTML in
/// editable content).
pub(crate) fn input_event_with(
    page: &Rc<PageDom>,
    host: NodeId,
    ty: &str,
    input_type: &str,
    data: Option<&str>,
    transfer: Option<&crate::data_transfer::NativeTransfer>,
    cancelable: bool,
) -> bool {
    let Some(key) = page.dom.borrow().node_key(host) else { return true };
    if ty == "beforeinput" && SCRIPT_COMMANDS.with(|c| c.get() != 0) {
        return true;
    }
    let ev = EventCore::trusted(page, EventInterface::InputEvent, ty, true, cancelable);
    {
        let mut f = ev.fields.borrow_mut();
        if ty == "beforeinput" && (page.dom.borrow().listens_for(ty) || page.dom.borrow().has_pending_inline_handlers()) {
            f.editing_range = target_range::for_input(page, host, input_type).map(|range| Box::new((key, range)));
        }
        f.input_type = input_type.to_owned();
        f.data = data.map(str::to_owned);
        f.data_transfer = transfer.map(|t| t.reference.clone());
    }
    let proceed = fire(page, key, &ev);
    proceed
}

/// beforeinput, then the edit, then input (when the edit ran).
fn edit(page: &Rc<PageDom>, host: NodeId, input_type: &str, data: Option<&str>, op: impl FnOnce(&Rc<PageDom>)) {
    edit_with(page, host, input_type, data, None, op);
}

/// [`edit`] with `InputEvent.dataTransfer` on both events. The host's state
/// before the edit becomes an undo step (`crate::edit_commands`).
pub(crate) fn edit_with(
    page: &Rc<PageDom>,
    host: NodeId,
    input_type: &str,
    data: Option<&str>,
    transfer: Option<&crate::data_transfer::NativeTransfer>,
    op: impl FnOnce(&Rc<PageDom>),
) {
    if before_edit(page, host, input_type, data, transfer) {
        apply_edit(page, host, input_type, data, transfer, op);
    }
}

thread_local! {
    /// How many `document.execCommand` host commands are running ([`without_beforeinput`]).
    static SCRIPT_COMMANDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static SPAN_TARGET_RANGE: std::cell::Cell<Option<(NodeId, Point, Point)>> = const { std::cell::Cell::new(None) };
}

pub(super) fn span_target_range(host: NodeId) -> Option<(Point, Point)> {
    SPAN_TARGET_RANGE.with(|r| r.get().and_then(|(h, s, e)| (h == host).then_some((s, e))))
}

/// Runs `f`, a script's editing command, whose edits fire `input` but no `beforeinput`
/// (Input Events: execCommand is not user input).
pub(crate) fn without_beforeinput<R>(f: impl FnOnce() -> R) -> R {
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            SCRIPT_COMMANDS.with(|c| c.set(c.get() - 1));
        }
    }
    SCRIPT_COMMANDS.with(|c| c.set(c.get() + 1));
    let _running = Running;
    f()
}

/// [`crate::thread_state::reset_thread`]'s part: a command is counted only while it runs.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    SCRIPT_COMMANDS.with(|c| c.get() != 0).then_some("editing::SCRIPT_COMMANDS")
}

pub(super) fn is_user_input() -> bool {
    SCRIPT_COMMANDS.with(|c| c.get() == 0)
}

fn before_edit(
    page: &Rc<PageDom>,
    host: NodeId,
    input_type: &str,
    data: Option<&str>,
    transfer: Option<&crate::data_transfer::NativeTransfer>,
) -> bool {
    if selection_range(page).is_none() {
        return false;
    }
    let doc = page.document();
    if !input_event_with(page, host, "beforeinput", input_type, data, transfer, true)
        || page.document() != doc
        || !connected(page, host)
    {
        return false;
    }
    let text_data = match input_type {
        "insertText" => data,
        "insertLineBreak" | "insertParagraph" => Some("\n"),
        _ => None,
    };
    if !SCRIPT_COMMANDS.with(|c| c.get() != 0) {
        if let Some(text) = text_data {
            if !crate::input::fire_text_input(page, host, text)
                || page.document() != doc
                || !connected(page, host)
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn apply_edit(
    page: &Rc<PageDom>,
    host: NodeId,
    input_type: &str,
    data: Option<&str>,
    transfer: Option<&crate::data_transfer::NativeTransfer>,
    op: impl FnOnce(&Rc<PageDom>),
) {
    crate::edit_commands::record_host_edit(page, host, input_type);
    op(page);
    crate::edit_commands::note_host_edited(page, host);
    input_event_with(page, host, "input", input_type, data, transfer, false);
}

/// The current caret/selection inside `host`, defaulting to its start.
pub(crate) fn host_range(page: &PageDom, host: NodeId) -> (Point, Point) {
    let dom = page.dom.borrow();
    match selection_range(page) {
        Some((s, e)) if editing_host(&dom, s.0) == Some(host) && editing_host(&dom, e.0) == Some(host) => (s, e),
        _ => {
            let p = host_start(&dom, host);
            (p, p)
        }
    }
}

// ----- operations ---------------------------------------------------------------------

/// A block left without content gets Chrome's `<br>` placeholder; returns
/// the caret for it.
pub(crate) fn placeholder_if_empty(dom: &mut Dom, block: NodeId) -> Option<Point> {
    placeholder_if_empty_in(None, dom, block)
}

fn placeholder_if_empty_in(page: Option<&PageDom>, dom: &mut Dom, block: NodeId) -> Option<Point> {
    let block_box = page.map_or_else(|| is_block(dom, block), |p| is_layout_block(p, dom, block));
    let has_content = dom.descendants(block).ok()?.any(|d| {
        d != block
            && (is_text(dom, d) && dom.char_length(d).unwrap_or(0) > 0
                || (dom.node_type(d).ok() == Some(NodeType::Element)
                    && (!is_container(dom, d) || html_select(dom, d) || editable_attr(dom, d) == Some(false))))
    });
    if has_content {
        return None;
    }
    let mut target = block;
    if plaintext_at(dom, block) {
        loop {
            let children: Vec<NodeId> = dom.children(target).ok()?.collect();
            let non_empty: Vec<NodeId> = children
                .iter()
                .copied()
                .filter(|&c| !(is_text(dom, c) && dom.char_length(c).unwrap_or(0) == 0))
                .collect();
            if non_empty.len() == 1
                && paragraph_join::formatting_element(dom, non_empty[0])
                && is_editable(dom, non_empty[0])
            {
                for k in children {
                    if k != non_empty[0] {
                        let _ = dom.remove_child(target, k);
                    }
                }
                target = non_empty[0];
            } else {
                break;
            }
        }
    }
    let kids: Vec<NodeId> = dom.children(target).ok()?.collect();
    for k in kids {
        if dom.node_type(k).ok() != Some(NodeType::Comment) {
            let _ = dom.remove_child(target, k);
        }
    }
    // Inline editing hosts (e.g. `<span contenteditable>`) do not get a `<br>` placeholder when emptied.
    if !block_box {
        return Some((target, 0));
    }
    let doc = dom.node_document(target).ok()?;
    let br = dom.create_element(doc, "br").ok()?;
    dom.append_child(target, br).ok()?;
    Some((target, 0))
}

/// Deletes [start, end) inside `host`, merging the end block into the start
/// block, and returns the caret. With `placeholder`, a block left empty gets
/// `<br>`; text replacing the selection skips it and reuses the text node.
pub(crate) fn delete_range(dom: &mut Dom, host: NodeId, start: Point, end: Point, placeholder: bool) -> Point {
    delete_range_with_merging(dom, host, start, end, placeholder, true)
}

fn delete_range_in(page: &PageDom, dom: &mut Dom, host: NodeId, start: Point, end: Point, placeholder: bool) -> Point {
    delete_range_with_merging_in(Some(page), dom, host, start, end, placeholder, true)
}

/// Removes an emptied text node and any inline formatting wrappers left empty
/// above it (staying below `host` and `block`), returning the insertion point
/// where the removed subtree stood.
fn prune_empty_inline(dom: &mut Dom, host: NodeId, block: NodeId, text: NodeId) -> Option<Point> {
    prune_empty_inline_ex(dom, host, block, text, false)
}

fn prune_empty_inline_ex(dom: &mut Dom, host: NodeId, block: NodeId, text: NodeId, keep_link: bool) -> Option<Point> {
    if !is_text(dom, text) || len(dom, text) != 0 {
        return None;
    }
    let parent = dom.parent(text).ok()??;
    let plaintext = plaintext_at(dom, host);
    let protected = |dom: &Dom, n: NodeId| {
        matches!(local(dom, n).as_str(), "body" | "head" | "html")
            || (keep_link && local(dom, n) == "a" && dom.has_attribute(n, "href").unwrap_or(false))
            || (plaintext && paragraph_join::formatting_element(dom, n))
    };
    if parent == host || parent == block || is_block(dom, parent) {
        return None;
    }
    let idx = dom.index_in_parent(text).unwrap_or(0);
    let _ = dom.remove_child(parent, text);
    let mut cur = parent;
    let mut fallback = (parent, idx);
    while cur != host && cur != block && !is_block(dom, cur) && !protected(dom, cur) && dom.child_count(cur).ok() == Some(0) {
        let Ok(Some(gp)) = dom.parent(cur) else { break };
        let idx = dom.index_in_parent(cur).unwrap_or(0);
        let _ = dom.remove_child(gp, cur);
        fallback = (gp, idx);
        cur = gp;
    }
    Some(fallback)
}

fn delete_range_with_merging(
    dom: &mut Dom,
    host: NodeId,
    start: Point,
    end: Point,
    placeholder: bool,
    merge_blocks: bool,
) -> Point {
    delete_range_with_merging_in(None, dom, host, start, end, placeholder, merge_blocks)
}

fn ancestor_named(dom: &Dom, host: NodeId, mut n: NodeId, tags: &[&str]) -> Option<NodeId> {
    loop {
        if tags.contains(&local(dom, n).as_str()) {
            return Some(n);
        }
        if n == host {
            return None;
        }
        n = dom.parent_element(n).ok()??;
    }
}

fn list_depth(dom: &Dom, host: NodeId, mut n: NodeId) -> u32 {
    let mut depth = 0;
    while n != host {
        if matches!(local(dom, n).as_str(), "ol" | "ul" | "dl") {
            depth += 1;
        }
        let Ok(Some(p)) = dom.parent_element(n) else { break };
        n = p;
    }
    depth
}

fn block_has_later_line(page: &PageDom, dom: &Dom, block: NodeId) -> bool {
    dom.descendants(block).ok().is_some_and(|ds| {
        ds.skip(1).any(|n| {
            if is_text(dom, n) {
                dom.char_data(n).is_ok_and(|s| s.contains('\n'))
                    && crate::edit_commands::newlines_significant_in(page, dom, n)
            } else {
                local(dom, n) == "br"
                    || is_block(dom, n)
                    || page.layout().computed_style_value(dom, n, "display") == "block"
            }
        })
    })
}

fn delete_range_with_merging_in(
    page: Option<&PageDom>,
    dom: &mut Dom,
    host: NodeId,
    start: Point,
    end: Point,
    placeholder: bool,
    merge_blocks: bool,
) -> Point {
    let selected_child = (start.0 == end.0 && end.1.checked_sub(start.1) == Some(1))
        .then(|| dom.child_at(start.0, start.1).ok().flatten()).flatten();
    if let Some(child) = selected_child.filter(|&el| html_select(dom, el) && editing_host(dom, el) == Some(host)) {
        let _ = dom.remove_child(start.0, child);
        if let Some(previous) = text_before_control(dom, host, start) { return previous; }
        let next = deep_forward(dom, start);
        return if editing_host(dom, next.0) == Some(host) && is_text(dom, next.0) && !inside_select(dom, next.0) {
            next
        } else {
            start
        };
    }
    if let Some(ul) = selected_child.filter(|&el| {
        !matches!(local(dom, start.0).as_str(), "ul" | "ol")
            && matches!(local(dom, el).as_str(), "ul" | "ol")
            && is_editable(dom, el)
            && editing_host(dom, el) == Some(host)
    }) {
        let has_locked = dom.children(ul).ok().is_some_and(|mut cs| cs.any(|c| !is_editable(dom, c)));
        if has_locked {
            let kids: Vec<NodeId> = dom.children(ul).map(|c| c.collect()).unwrap_or_default();
            for k in kids {
                let _ = dom.remove_child(ul, k);
            }
            if let Ok(doc) = dom.node_document(ul) {
                if let (Ok(li), Ok(br)) = (dom.create_element(doc, "li"), dom.create_element(doc, "br")) {
                    let _ = dom.append_child(li, br);
                    let _ = dom.append_child(ul, li);
                    return (li, 0);
                }
            }
        } else if dom.children(ul).ok().is_some_and(|mut cs| cs.all(|c| local(dom, c) == "li" && placeholder_block(dom, c))) {
            let _ = dom.remove_child(start.0, ul);
            if placeholder && start.0 != host && dom.child_count(start.0).ok() == Some(0) {
                if let Some(caret) = placeholder_if_empty_in(page, dom, start.0) {
                    return caret;
                }
            }
            return start;
        }
    }
    if start.0 == end.0 && !is_text(dom, start.0) && end.1 > start.1 && matches!(local(dom, start.0).as_str(), "ul" | "ol") {
        let list = start.0;
        let count = len(dom, list);
        if end.1 < count {
            let items: Option<Vec<NodeId>> = (start.1..end.1)
                .map(|i| {
                    dom.child_at(list, i).ok().flatten().filter(|&n| {
                        local(dom, n) == "li" && is_editable(dom, n) && editing_host(dom, n) == Some(host)
                    })
                })
                .collect();
            if let Some(items) = items {
                for item in items.into_iter().rev() {
                    let _ = dom.remove_child(list, item);
                }
                return deep_forward(dom, start);
            }
        } else if end.1 == start.1 + 1 && end.1 == count {
            if let Some(child) = selected_child.filter(|&n| {
                matches!(local(dom, n).as_str(), "ul" | "ol")
                    && is_editable(dom, n)
                    && editing_host(dom, n) == Some(host)
                    && dom.child_count(n).ok() == Some(1)
                    && dom.first_child(n).ok().flatten().is_some_and(|li| {
                        local(dom, li) == "li" && placeholder_block(dom, li)
                    })
            }) {
                if let Ok(doc) = dom.node_document(list) {
                    if let (Ok(li), Ok(br)) = (dom.create_element(doc, "li"), dom.create_element(doc, "br")) {
                        let _ = dom.append_child(li, br);
                        let _ = dom.insert_before(list, li, Some(child));
                        let _ = dom.remove_child(list, child);
                        return (li, 0);
                    }
                }
            }
        }
    }
    if start.0 == end.0 && !is_text(dom, start.0) && end.1 > start.1 {
        let kids: Option<Vec<NodeId>> = (start.1..end.1)
            .map(|i| dom.child_at(start.0, i).ok().flatten())
            .collect();
        let all_editable_blocks = kids.as_ref().is_some_and(|nodes| {
            nodes.iter().all(|&c| {
                let tag = local(dom, c);
                let block_el = is_block(dom, c) || page.is_some_and(|p| is_layout_block(p, dom, c));
                block_el
                    && !matches!(tag.as_str(), "ul" | "ol" | "dl" | "li" | "dt" | "dd" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th")
                    && is_editable(dom, c)
                    && editing_host(dom, c) == Some(host)
                    && dom.descendants(c).ok().is_some_and(|mut ds| ds.all(|d| is_editable(dom, d)))
            })
        });
        if all_editable_blocks {
            if let Some(nodes) = kids {
                for c in nodes {
                    let _ = dom.remove_child(start.0, c);
                }
                return start;
            }
        }
    }
    if merge_blocks && !is_text(dom, start.0) {
        if let Some(child) = dom.child_at(start.0, start.1).ok().flatten().filter(|&c| {
            let tag = local(dom, c);
            let block_el = is_block(dom, c) || page.is_some_and(|p| is_layout_block(p, dom, c));
            block_el
                && !matches!(tag.as_str(), "ul" | "ol" | "dl" | "li" | "dt" | "dd" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th")
                && is_editable(dom, c)
                && editing_host(dom, c) == Some(host)
                && dom.contains(c, end.0).unwrap_or(false)
                && dom.descendants(c).ok().is_some_and(|mut ds| ds.all(|d| is_editable(dom, d)))
                && (end == (c, len(dom, c)) || end == editable_edge(dom, (c, len(dom, c)), false))
        }) {
            if let Ok(doc) = dom.node_document(start.0) {
                if placeholder {
                    if let Ok(br) = dom.create_element(doc, "br") {
                        let _ = dom.insert_before(start.0, br, Some(child));
                    }
                }
                let _ = dom.remove_child(start.0, child);
                return start;
            }
        }
    }
    let (orig_start, orig_end) = (start, end);
    let (start, end) = if merge_blocks {
        page.map_or((start, end), |p| target_range::trim_collapsed_boundary_ws(p, dom, host, start, end))
    } else {
        (start, end)
    };
    let start = if editing_host(dom, start.0) == Some(host) {
        editable_edge(dom, start, true)
    } else {
        deep_forward(dom, start)
    };
    let end = if editing_host(dom, end.0) == Some(host) {
        editable_edge(dom, end, false)
    } else {
        deep_backward(dom, end)
    };
    let block_at = |dom: &Dom, n| page.map_or_else(|| block_of(dom, n, host), |p| layout_block_of(p, dom, n, host));
    let orig_start_block = block_at(dom, orig_start.0);
    let orig_end_block = block_at(dom, orig_end.0);
    let crossed = crate::range::compare_boundary_points_dom(dom, start, end) >= 0;
    let merge_crossed = crossed && merge_blocks && orig_start != orig_end && orig_start_block != orig_end_block;
    if crossed && !merge_crossed {
        return start;
    }
    let start_table = ancestor_named(dom, host, start.0, &["table"]);
    let end_table = ancestor_named(dom, host, end.0, &["table"]);
    let start_block = if merge_crossed { orig_start_block } else { block_at(dom, start.0) };
    let mut end_block = if merge_crossed { orig_end_block } else { block_at(dom, end.0) };
    if merge_crossed
        && orig_start.0 == start_block
        && dom.child_at(orig_start.0, orig_start.1).ok().flatten() == Some(end_block)
        && orig_end == editable_edge(dom, (end_block, 0), true)
    {
        if let Some(br) = dom
            .prev_sibling(end_block)
            .ok()
            .flatten()
            .filter(|&n| local(dom, n) == "br" && is_editable(dom, n))
        {
            let br_prev = dom.prev_sibling(br).ok().flatten();
            let _ = dom.remove_child(start_block, br);
            if br_prev.is_some_and(|p| local(dom, p) == "br" || is_block(dom, p)) {
                return orig_end;
            }
        }
    }
    if !crossed && merge_blocks && start_block == end_block && orig_start_block != orig_end_block && orig_end_block == host {
        end_block = orig_end_block;
    }
    let mut start_fallback = None;
    if !crossed && start.0 == end.0 && is_text(dom, start.0) {
        let _ = dom.replace_data(start.0, start.1, end.1 - start.1, "");
        if merge_blocks
            && start_block != end_block
            && len(dom, start.0) == 0
            && dom.contains(end_block, start_block).unwrap_or(false)
        {
            let mut branch = start_block;
            while let Ok(Some(parent)) = dom.parent(branch) {
                if parent == end_block { break; }
                branch = parent;
            }
            let mut next = dom.next_sibling(branch).ok().flatten();
            let can_pull_inline = next.is_some_and(|n| {
                let is_blk = page.map_or_else(|| is_block(dom, n), |p| is_layout_block(p, dom, n));
                !is_blk && is_editable(dom, n) && !html_select(dom, n) && local(dom, n) != "br"
            });
            if can_pull_inline {
                let _ = prune_empty_inline(dom, host, start_block, start.0);
                while let Some(child) = next {
                    let is_blk = page.map_or_else(|| is_block(dom, child), |p| is_layout_block(p, dom, child));
                    if is_blk || !is_editable(dom, child) { break; }
                    if local(dom, child) == "br" {
                        let _ = dom.remove_child(end_block, child);
                        break;
                    }
                    next = dom.next_sibling(child).ok().flatten();
                    if dom.append_child(start_block, child).is_err() { break; }
                }
                return deep_forward(dom, (start_block, 0));
            }
        }
        if placeholder && len(dom, start.0) == 0 {
            if let Some(fallback) = prune_empty_inline(dom, host, start_block, start.0) {
                if let Some(caret) = placeholder_if_empty_in(page, dom, start_block) {
                    return caret;
                }
                return fallback;
            }
            if let Ok(Some(parent)) = dom.parent(start.0) {
                if parent == start_block {
                    if let Some(caret) = br_for_empty_anonymous_line(dom, parent, start.0) {
                        return caret;
                    }
                }
            }
        }
    } else {
        // Compute nodes strictly between start and end while end is still connected.
        let between: Vec<NodeId> = if crossed {
            Vec::new()
        } else {
            dom.descendants(host)
                .map(|d| d.collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .filter(|&n| {
                    n != host
                        && ((is_editable(dom, n) && editing_host(dom, n) == Some(host))
                            || (merge_blocks
                                && dom
                                    .parent(n)
                                    .ok()
                                    .flatten()
                                    .is_some_and(|p| is_editable(dom, p) && editing_host(dom, p) == Some(host))))
                        && crate::range::compare_boundary_points_dom(dom, (n, 0), start) > 0
                        && crate::range::compare_boundary_points_dom(dom, (n, len(dom, n)), end) < 0
                        && !dom.contains(n, start.0).unwrap_or(false)
                        && !dom.contains(n, end.0).unwrap_or(false)
                        && !(matches!(local(dom, n).as_str(), "td" | "th" | "tr" | "tbody" | "thead" | "tfoot")
                            && ancestor_named(dom, host, n, &["table"])
                                .is_some_and(|t| Some(t) == start_table || Some(t) == end_table))
                })
                .collect()
        };
        let start_at_block_begin = start == editable_edge(dom, (start_block, 0), true);
        let start_at_anon_begin = start_block == host
            && start.1 == 0
            && {
                let mut branch = start.0;
                while let Ok(Some(p)) = dom.parent(branch) {
                    if p == host { break; }
                    branch = p;
                }
                branch == host || dom.prev_sibling(branch).ok().flatten().is_none_or(|p| is_block(dom, p))
            };
        if !crossed {
            if is_text(dom, start.0) && is_editable(dom, start.0) {
                let _ = dom.replace_data(start.0, start.1, u32::MAX, "");
            }
            if is_text(dom, end.0) && is_editable(dom, end.0) {
                let _ = dom.replace_data(end.0, 0, end.1, "");
            }
        }
        // Prune empty inline wrappers left behind when end.0 (e.g. a single space inside
        // `<span style="white-space:pre;"> </span>` or trailing link/font span) was emptied.
        if is_text(dom, end.0) && is_editable(dom, end.0) && len(dom, end.0) == 0 {
            let prune_block = if start_block == end_block { start_block } else { end_block };
            if let Some(fallback) = prune_empty_inline(dom, host, prune_block, end.0) {
                if !dom.is_connected(start.0).unwrap_or(false) && start_fallback.is_none() {
                    start_fallback = Some(fallback);
                }
            } else if !merge_blocks {
                if let Ok(Some(p)) = dom.parent(end.0) {
                    if p != host {
                        let _ = dom.remove_child(p, end.0);
                    }
                }
            }
        }
        // Remove everything strictly between the two points.
        let mut emptied_parents = Vec::new();
        for n in between {
            if let Ok(Some(p)) = dom.parent(n) {
                if dom.is_connected(n).unwrap_or(false) && dom.remove_child(p, n).is_ok() {
                    emptied_parents.push(p);
                }
            }
        }
        let mut emptied_cells = Vec::new();
        for p in emptied_parents {
            if matches!(local(dom, p).as_str(), "td" | "th") {
                emptied_cells.push(p);
            }
            if p != end_block || !merge_blocks {
                if let Some(fallback) = prune_empty_ancestors_point(dom, host, start_block, p) {
                    if !dom.is_connected(start.0).unwrap_or(false) && start_fallback.is_none() {
                        start_fallback = Some(fallback);
                    }
                }
            }
        }
        if placeholder && is_text(dom, start.0) && len(dom, start.0) == 0 {
            let nested_start = dom
                .parent(start.0)
                .ok()
                .flatten()
                .filter(|&p| p != host && p != start_block)
                .and_then(|p| dom.parent(p).ok().flatten())
                .is_some_and(|gp| gp != host && gp != start_block);
            if start_block != end_block || nested_start {
                start_fallback = prune_empty_inline_ex(dom, host, start_block, start.0, start_block == end_block);
            }
        }
        let merge_ok = merge_blocks
            && start_block != end_block
            && dom.is_connected(end_block).unwrap_or(false)
            && !(local(dom, end_block) == "li" && start_at_anon_begin)
            && !(matches!(local(dom, start_block).as_str(), "td" | "th")
                && !dom.contains(start_block, end_block).unwrap_or(false))
            && !(matches!(local(dom, end_block).as_str(), "td" | "th")
                && !dom.contains(end_block, start_block).unwrap_or(false));
        if merge_ok {
            if dom.contains(end_block, start_block).unwrap_or(false) {
                // The end lies in an anonymous line of an ancestor block
                // (possibly the editing host). Join that line to the start
                // block, leaving the ancestor and subsequent lines intact.
                let mut branch = start_block;
                while let Ok(Some(parent)) = dom.parent(branch) {
                    if parent == end_block { break; }
                    branch = parent;
                }
                let mut next = dom.next_sibling(branch).ok().flatten();
                if orig_start != orig_end
                    && next.is_some_and(|n| {
                        !page.map_or_else(|| is_block(dom, n), |p| is_layout_block(p, dom, n)) && is_editable(dom, n)
                    })
                {
                    if let Some(br) = dom.last_child(start_block).ok().flatten().filter(|&b| {
                        local(dom, b) == "br" && dom.prev_sibling(b).ok().flatten().is_some()
                    }) {
                        let _ = dom.remove_child(start_block, br);
                    }
                }
                while let Some(child) = next {
                    let is_blk = page.map_or_else(|| is_block(dom, child), |p| is_layout_block(p, dom, child));
                    if is_blk || !is_editable(dom, child) { break; }
                    if local(dom, child) == "br" {
                        let _ = dom.remove_child(end_block, child);
                        break;
                    }
                    next = dom.next_sibling(child).ok().flatten();
                    if dom.append_child(start_block, child).is_err() { break; }
                }
                let start_emptied = dom
                    .children(start_block)
                    .ok()
                    .is_some_and(|mut cs| cs.all(|c| is_text(dom, c) && len(dom, c) == 0));
                if start_at_block_begin
                    && end_block == host
                    && start_emptied
                    && dom.child_count(host).ok() == Some(1)
                {
                    let _ = dom.remove_child(host, start_block);
                }
            } else {
                let is_item = |n| matches!(local(dom, n).as_str(), "li" | "dt" | "dd");
                let start_emptied = dom
                    .children(start_block)
                    .ok()
                    .is_some_and(|mut cs| cs.all(|c| is_text(dom, c) && len(dom, c) == 0));
                let end_emptied = dom
                    .children(end_block)
                    .ok()
                    .is_some_and(|mut cs| cs.all(|c| is_text(dom, c) && len(dom, c) == 0));
                let keep_end_item = !dom.contains(start_block, end_block).unwrap_or(false)
                    && start_emptied
                    && !end_emptied
                    && ((local(dom, start_block) == "li"
                        && local(dom, end_block) == "li"
                        && list_depth(dom, host, end_block) > list_depth(dom, host, start_block))
                        || (local(dom, start_block) == "dt"
                            && matches!(local(dom, end_block).as_str(), "dd" | "li")
                            && start_at_block_begin));
                if keep_end_item {
                    if let Ok(Some(p)) = dom.parent(start_block) {
                        let _ = dom.remove_child(p, start_block);
                        prune_empty_ancestors(dom, host, end_block, p);
                    }
                    if placeholder {
                        if let Some(caret) = placeholder_if_empty_in(page, dom, end_block) {
                            return caret;
                        }
                    }
                    return deep_forward(dom, (end_block, 0));
                }
                let before = dom.contains(start_block, end_block).unwrap_or(false).then(|| {
                    let mut branch = end_block;
                    while let Ok(Some(parent)) = dom.parent(branch) {
                        if parent == start_block { break; }
                        branch = parent;
                    }
                    branch
                });
                let split_first_line = page.is_some_and(|p| block_has_later_line(p, dom, end_block))
                    && (before.is_some()
                        || (is_item(start_block)
                            && is_item(end_block)
                            && dom.parent(start_block).ok().flatten() != dom.parent(end_block).ok().flatten()));
                let end_parent = dom.parent(end_block).ok().flatten();
                let mut joined_first_line = false;
                if split_first_line {
                    if let Some(p) = page {
                        let seam = if dom.is_connected(start.0).unwrap_or(false) {
                            start
                        } else if let Some(fb) = start_fallback.filter(|f| dom.is_connected(f.0).unwrap_or(false)) {
                            fb
                        } else {
                            deep_backward(dom, (start_block, len(dom, start_block)))
                        };
                        joined_first_line = paragraph_join::join_first_line(p, dom, host, end_block, start_block, before, seam).is_some();
                    }
                }
                if !joined_first_line {
                    if let (Some(p), Some(b)) = (page, before) {
                        let last_in_end = editable_edge(dom, (end_block, len(dom, end_block)), false);
                        if is_text(dom, last_in_end.0) {
                            if let Some(ws_start) = target_range::trailing_collapsed_ws_start(p, dom, host, last_in_end.0) {
                                let n_len = len(dom, last_in_end.0);
                                let _ = dom.replace_data(last_in_end.0, ws_start, n_len - ws_start, "");
                            }
                        }
                        if let Ok(Some(next)) = dom.next_sibling(b) {
                            let first_after = editable_edge(dom, (next, 0), true);
                            if is_text(dom, first_after.0) {
                                if let Some(ws_end) = target_range::leading_collapsed_ws_end(p, dom, host, first_after.0) {
                                    let _ = dom.replace_data(first_after.0, 0, ws_end, "");
                                }
                            }
                        }
                    }
                    if let Some(p) = page {
                        let _ = paragraph_join::push_down_merged_block_styles(p, dom, host, start_block, end_block, (end_block, 0));
                    }
                    let kids: Vec<NodeId> = dom.children(end_block).map(|c| c.collect()).unwrap_or_default();
                    let preserve_styles = !matches!(local(dom, start_block).as_str(), "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
                        && !matches!(local(dom, end_block).as_str(), "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
                    let saved = if preserve_styles {
                        page.map(|p| paragraph_join::snapshot_styles(p, dom, &kids)).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let insert_break = before.is_some_and(|b| b == end_block)
                        && !kids.is_empty()
                        && (is_block(dom, end_block) || page.is_some_and(|p| is_layout_block(p, dom, end_block)))
                        && !kids.last().is_some_and(|&k| local(dom, k) == "br")
                        && before
                            .and_then(|b| dom.next_sibling(b).ok().flatten())
                            .is_some_and(|next| {
                                let blk = is_block(dom, next) || page.is_some_and(|p| is_layout_block(p, dom, next));
                                !blk && (dom.node_type(next).ok() == Some(NodeType::Element)
                                    || (is_text(dom, next) && len(dom, next) > 0))
                            });
                    if orig_start != orig_end && before.is_none() && !kids.is_empty() {
                        if let Some(br) = dom.last_child(start_block).ok().flatten().filter(|&b| {
                            local(dom, b) == "br" && dom.prev_sibling(b).ok().flatten().is_some()
                        }) {
                            let _ = dom.remove_child(start_block, br);
                        }
                    }
                    for k in kids {
                        let _ = dom.insert_before(start_block, k, before);
                    }
                    if insert_break {
                        if let Ok(doc) = dom.node_document(start_block) {
                            if let Ok(br) = dom.create_element(doc, "br") {
                                let _ = dom.insert_before(start_block, br, before);
                            }
                        }
                    }
                    if let Some(p) = page {
                        paragraph_join::apply_preserved_styles(p, dom, saved);
                    }
                    if let Ok(Some(p)) = dom.parent(end_block) {
                        let _ = dom.remove_child(p, end_block);
                        prune_empty_ancestors(dom, host, start_block, p);
                    }
                } else if !dom.is_connected(end_block).unwrap_or(false) {
                    if let Some(p) = end_parent {
                        prune_empty_ancestors(dom, host, start_block, p);
                    }
                }
            }
        }
        if !merge_ok && start_block != end_block && dom.is_connected(end_block).unwrap_or(false) {
            prune_empty_ancestors(dom, host, start_block, end_block);
            if matches!(local(dom, end_block).as_str(), "td" | "th") {
                let _ = placeholder_if_empty_in(page, dom, end_block);
            }
            for cell in emptied_cells {
                if dom.is_connected(cell).unwrap_or(false) {
                    let _ = placeholder_if_empty_in(page, dom, cell);
                }
            }
        }
        if (start_block != end_block || start != end)
            && !(local(dom, end_block) == "li" && start_at_anon_begin)
        {
            let anchor = if dom.is_connected(start.0).unwrap_or(false) {
                start
            } else if let Some(fb) = start_fallback.filter(|f| dom.is_connected(f.0).unwrap_or(false)) {
                fb
            } else {
                host_start(dom, host)
            };
            merge_adjacent_lists_near(dom, host, anchor);
        }
    }
    if placeholder {
        if let Some(caret) = placeholder_if_empty_in(page, dom, start_block) {
            return caret;
        }
    }
    if dom.is_connected(start.0).unwrap_or(false) {
        start
    } else if let Some(fallback) = start_fallback.filter(|f| dom.is_connected(f.0).unwrap_or(false)) {
        fallback
    } else {
        host_start(dom, host)
    }
}

/// Where inserted text goes: an existing text position, else an element
/// position.
pub(crate) fn insertion_point(dom: &Dom, caret: Point) -> Point {
    if is_text(dom, caret.0) {
        return caret;
    }
    let forward = editable_edge(dom, caret, true);
    if is_text(dom, forward.0) {
        return forward;
    }
    let backward = editable_edge(dom, caret, false);
    if is_text(dom, backward.0) { backward } else { forward }
}

pub(crate) fn insert_at(dom: &mut Dom, caret: Point, text: &str) -> Point {
    let point = insertion_point(dom, caret);
    insert_at_point(dom, point, text, true)
}

fn insert_at_point(dom: &mut Dom, (n, off): Point, text: &str, replace_placeholder: bool) -> Point {
    insert_at_point_in(None, dom, (n, off), text, replace_placeholder)
}

fn insert_at_point_in(page: Option<&PageDom>, dom: &mut Dom, (n, off): Point, text: &str, replace_placeholder: bool) -> Point {
    let units = pyro_dom::dom::utf16_len(text);
    if is_text(dom, n) {
        let _ = dom.replace_data(n, off, 0, text);
        return (n, off + units);
    }
    let Ok(doc) = dom.node_document(n) else { return (n, off) };
    let Ok(t) = dom.create_text(doc, text) else { return (n, off) };
    let before = dom.child_at(n, off).ok().flatten();
    // Typing into an empty block replaces its <br> placeholder, as does
    // typing on the empty last line after a line break (`a<br>[]<br>`).
    let placeholder = before.filter(|&b| {
        replace_placeholder && local(dom, b) == "br"
            && dom.next_sibling(b).ok().flatten().is_none()
            && (dom.child_count(n).unwrap_or(0) == 1
                || (off > 0 && dom.child_at(n, off - 1).ok().flatten().is_some_and(|p| local(dom, p) == "br")))
    });
    // Also remove a trailing <br> directly before the caret at the end of a
    // block (or followed only by empty inline boxes) when newlines are collapsible (`abc<br>{}`, `<br>{}`).
    let only_empty_inline_after = {
        let mut sib = before;
        let mut ok = true;
        while let Some(s) = sib {
            if !(is_container(dom, s)
                && dom.child_count(s).ok() == Some(0)
                && page.is_some_and(|p| p.layout().computed_style_value(dom, s, "display") == "inline"))
            {
                ok = false;
                break;
            }
            sib = dom.next_sibling(s).ok().flatten();
        }
        ok
    };
    let trailing_br = (only_empty_inline_after && replace_placeholder && off > 0
        && !page.is_some_and(|p| crate::edit_commands::newlines_significant_in(p, dom, n)))
    .then(|| dom.child_at(n, off - 1).ok().flatten())
    .flatten()
    .filter(|&b| local(dom, b) == "br");
    // The placeholder goes first, so the last mutation record is the text node's addition (as in
    // Chrome, Firefox and Safari; pages observe typing for the new text, `editing/other/
    // inserttext-last-mutation.html`).
    if let Some(br) = placeholder.or(trailing_br) {
        let insert_pos = if Some(br) == before { dom.next_sibling(br).ok().flatten() } else { before };
        let _ = dom.remove_child(n, br);
        let _ = dom.insert_before(n, t, insert_pos);
    } else {
        let _ = dom.insert_before(n, t, before);
    }
    (t, units)
}

/// A DOM selection can be inside a void element. Place typed text at its
/// editable parent boundary, retaining preceding inline formatting if possible.
fn link_formatting_edge(dom: &Dom, host: NodeId, link: NodeId, forward: bool) -> Option<Point> {
    if !dom.element(link).is_ok_and(|el| el.is_html())
        || local(dom, link) != "a"
        || !dom.has_attribute(link, "href").unwrap_or(false)
    {
        return None;
    }
    let start = if forward { (link, 0) } else { (link, len(dom, link)) };
    let edge = editable_edge(dom, start, forward);
    if edge.0 == link || editing_host(dom, edge.0) != Some(host) {
        return None;
    }
    let mut cur = if is_text(dom, edge.0) { dom.parent_element(edge.0).ok().flatten() } else { Some(edge.0) };
    let mut saw_fmt = false;
    while let Some(el) = cur {
        if el == link {
            return saw_fmt.then_some(edge);
        }
        if !paragraph_join::formatting_element(dom, el) && local(dom, el) != "font" {
            return None;
        }
        saw_fmt = true;
        cur = dom.parent_element(el).ok().flatten();
    }
    None
}

fn typing_point(page: &PageDom, dom: &Dom, host: NodeId, caret: Point) -> Option<Point> {
    if dom.child_at(caret.0, caret.1).ok().flatten().is_some_and(|n| html_select(dom, n)) {
        return Some(text_before_control(dom, host, caret).unwrap_or(caret));
    }
    let Ok(element) = dom.element(caret.0) else { return Some(insertion_point(dom, caret)) };
    if !element.is_html() || !pyro_dom::serialize::is_void(element.local_name()) {
        if !is_text(dom, caret.0) {
            if let Some(next) = dom.child_at(caret.0, caret.1).ok().flatten().filter(|&n| is_text(dom, n) && editing_host(dom, n) == Some(host)) {
                return Some((next, 0));
            }
            if let Some(prev) = caret.1.checked_sub(1).and_then(|i| dom.child_at(caret.0, i).ok().flatten()).filter(|&n| is_text(dom, n) && editing_host(dom, n) == Some(host)) {
                return Some((prev, len(dom, prev)));
            }
            if let Some(link) = dom.child_at(caret.0, caret.1).ok().flatten().and_then(|n| link_formatting_edge(dom, host, n, true)) {
                return Some(link);
            }
            if let Some(link) = caret.1.checked_sub(1).and_then(|i| dom.child_at(caret.0, i).ok().flatten()).and_then(|n| link_formatting_edge(dom, host, n, false)) {
                return Some(link);
            }
            let layout = page.layout();
            let mut next = dom.child_at(caret.0, caret.1).ok().flatten();
            let mut skipped_empty_inline = false;
            while let Some(n) = next {
                if editing_host(dom, n) != Some(host) || !is_container(dom, n) || dom.shadow_root(n).ok().flatten().is_some() {
                    break;
                }
                if layout.computed_style_value(dom, n, "display") == "inline"
                    && dom.child_count(n).ok() == Some(0)
                    && !is_atomic_replaced(dom, n)
                    && ["padding-left", "padding-right", "border-left-width", "border-right-width", "margin-left", "margin-right"]
                        .iter()
                        .all(|prop| {
                            let v = layout.computed_style_value(dom, n, prop);
                            v.is_empty() || v == "0px"
                        })
                {
                    skipped_empty_inline = true;
                    next = dom.next_sibling(n).ok().flatten();
                    continue;
                }
                if skipped_empty_inline && is_block(dom, n) {
                    return Some(editable_edge(dom, (n, 0), true));
                }
                break;
            }
        }
        return Some(caret);
    }
    if caret.0 == host {
        return None;
    }
    let parent = dom.parent(caret.0).ok()??;
    let index = dom.index_in_parent(caret.0).ok()?;
    let boundary = (parent, index);
    let tag = element.local_name().as_ref();
    let layout = page.layout();
    if layout.computed_style_value(dom, caret.0, "display") == "block" {
        return Some(boundary);
    }

    // Empty editable inline boxes between the caret and preceding text do
    // not interrupt its formatting. Stop before other hosts or inline boxes
    // that reserve space, such as inline-blocks.
    let skip_empty_span = matches!(tag, "embed" | "img" | "wbr");
    let skip_invisible_ws = matches!(tag, "br" | "embed" | "wbr");
    let mut empty_boundary = None;
    let mut previous = dom.prev_sibling(caret.0).ok().flatten();
    while let Some(node) = previous {
        if editing_host(dom, node) != Some(host) {
            break;
        }
        if is_text(dom, node) {
            let collapsible_ws = skip_invisible_ws
                && (whitespace::invisible_formatting_space(page, dom, host, node)
                    || (matches!(tag, "embed" | "wbr")
                        && whitespace::collapses(page, dom, node)
                        && dom.char_data(node).is_ok_and(|s| s.bytes().all(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r')))));
            if collapsible_ws {
                previous = dom.prev_sibling(node).ok().flatten();
                continue;
            }
            return Some((node, len(dom, node)));
        }
        if !is_container(dom, node) || dom.shadow_root(node).ok().flatten().is_some()
            || layout.computed_style_value(dom, node, "display") != "inline"
            || layout.computed_style_value(dom, node, "visibility") == "hidden"
        {
            break;
        }
        if dom.child_count(node).ok() != Some(0) {
            let end = editable_edge(dom, (node, len(dom, node)), false);
            // A descendant can have a different display or visibility.
            if is_text(dom, end.0) && dom.parent(end.0).ok().flatten() == Some(node) {
                return Some(end);
            }
            break;
        }
        if skip_empty_span {
            if let Ok(idx) = dom.index_in_parent(node) {
                empty_boundary = Some((parent, idx));
            }
        }
        previous = dom.prev_sibling(node).ok().flatten();
    }
    Some(empty_boundary.unwrap_or(boundary))
}

fn enclosing_link(dom: &Dom, host: NodeId, mut node: NodeId) -> Option<NodeId> {
    while node != host {
        if dom.element(node).is_ok_and(|el| el.is_html() && el.local_name() == &markup5ever::local_name!("a") && el.attr("href").is_some()) {
            return Some(node);
        }
        node = dom.parent(node).ok()??;
    }
    None
}

/// Typing at the outside edge of a rendered inline link does not extend its
/// destination. An interior caret and an anchor serving as the editor itself
/// remain within their original text.
fn link_typing_point(page: &PageDom, dom: &mut Dom, host: NodeId, point: Point, unwrap_empty_link: bool) -> Point {
    let Some(link) = enclosing_link(dom, host, point.0) else { return point };
    let mut first = point.1 == 0;
    let mut last = point.1 == len(dom, point.0);
    let mut node = point.0;
    let mut chain = Vec::new();
    while node != link {
        if !first && !last { return point; }
        first &= dom.prev_sibling(node).ok().flatten().is_none();
        last &= dom.next_sibling(node).ok().flatten().is_none();
        let Some(parent) = dom.parent(node).ok().flatten() else { return point };
        if parent != link {
            chain.push(parent);
        }
        node = parent;
    }
    let (Ok(Some(parent)), Ok(index)) = (dom.parent(link), dom.index_in_parent(link)) else { return point };
    if unwrap_empty_link {
        let link_empty = dom.descendants(link).ok().is_some_and(|ds| {
            ds.skip(1).all(|d| {
                if is_text(dom, d) {
                    len(dom, d) == 0
                } else {
                    is_container(dom, d) && !is_block(dom, d) && local(dom, d) != "br" && dom.element(d).is_ok_and(|e| e.is_html())
                }
            })
        });
        if link_empty {
            while let Ok(Some(child)) = dom.first_child(link) {
                let _ = dom.insert_before(parent, child, Some(link));
            }
            let _ = dom.remove_child(parent, link);
            return if point.0 == link { (parent, index) } else { point };
        }
    }
    if first == last { return point; }
    let layout = page.layout();
    let display = layout.computed_style_value(dom, link, "display");
    if !(display == "inline" || display == "contents" || display.starts_with("inline-")) {
        return point;
    }
    if !chain.is_empty()
        && chain.iter().all(|&el| {
            (paragraph_join::formatting_element(dom, el) || local(dom, el) == "font")
                && dom.prev_sibling(el).ok().flatten().is_none()
                && dom.next_sibling(el).ok().flatten().is_none()
        })
    {
        if !(dom.has_attribute(link, "style").unwrap_or(false)
            && (dom.prev_sibling(link).ok().flatten().is_some()
                || dom.next_sibling(link).ok().flatten().is_some()))
        {
            let outermost = *chain.last().unwrap();
            let innermost = *chain.first().unwrap();
            if dom.insert_before(parent, outermost, Some(link)).is_ok() {
                while let Ok(Some(child)) = dom.first_child(innermost) {
                    if dom.append_child(link, child).is_err() {
                        break;
                    }
                }
                if dom.append_child(innermost, link).is_ok() {
                    return (innermost, usize::from(last) as u32);
                }
            }
        }
        let mut cloned_outer = None;
        let mut cloned_inner = None;
        for &el in chain.iter().rev() {
            if let Ok(copy) = dom.clone_node(el, false, None) {
                if let Some(prev_inner) = cloned_inner {
                    let _ = dom.append_child(prev_inner, copy);
                } else {
                    cloned_outer = Some(copy);
                }
                cloned_inner = Some(copy);
            }
        }
        if let (Some(outer), Some(inner)) = (cloned_outer, cloned_inner) {
            let before = if first { Some(link) } else { dom.next_sibling(link).ok().flatten() };
            if dom.insert_before(parent, outer, before).is_ok() {
                return (inner, 0);
            }
        }
    }
    if first {
        // Prefer the preceding editable text on the same line. At the
        // start of the line retain the link parent's formatting context.
        let mut edge = link;
        while edge != host {
            if let Ok(Some(previous)) = dom.prev_sibling(edge) {
                let end = editable_edge(dom, (previous, len(dom, previous)), false);
                if is_text(dom, end.0) && block_of(dom, end.0, host) == block_of(dom, link, host)
                    && editing_host(dom, end.0) == Some(host) && enclosing_link(dom, host, end.0).is_none()
                    && target_range::rendered(page, dom, end.0)
                {
                    return end;
                }
                break;
            }
            let Some(container) = dom.parent(edge).ok().flatten() else { break };
            if container == host || layout.computed_style_value(dom, container, "display") != "inline" { break; }
            edge = container;
        }
    } else if let Ok(Some(next)) = dom.next_sibling(link) {
        if is_text(dom, next) { return (next, 0); }
    }
    (parent, index + u32::from(last))
}

fn text_before_control(dom: &Dom, host: NodeId, edge: Point) -> Option<Point> {
    let previous = dom.child_at(edge.0, edge.1.checked_sub(1)?).ok()??;
    (is_text(dom, previous) && editing_host(dom, previous) == Some(host)).then(|| (previous, len(dom, previous)))
}

/// DOM endpoints below a select do not expose a rendered selection direction.
pub(crate) fn inside_select(dom: &Dom, mut node: NodeId) -> bool {
    while let Ok(Some(parent)) = dom.parent_element(node) {
        if html_select(dom, parent) { return true; }
        node = parent;
    }
    false
}

/// DOM selections can reach option text that has no caret position in the
/// rendered editor. Keep edits outside the control, and treat a selection
/// of its entire contents as a selection of the atomic box.
fn select_edit_range(page: &PageDom, host: NodeId, start: Point, end: Point) -> Option<(Point, Point)> {
    let dom = &*page.dom.borrow();
    let enclosing_control = |mut node| {
        let mut found = None;
        loop {
            if dom.element(node).is_ok_and(|el| {
                el.is_html() && matches!(el.local_name().as_ref(), "select" | "optgroup" | "option")
            }) {
                found = Some(node);
                if html_select(dom, node) {
                    return found;
                }
            }
            if node == host {
                return found;
            }
            let Some(parent) = dom.parent(node).ok().flatten() else {
                return found;
            };
            node = parent;
        }
    };
    let s_ctrl = enclosing_control(start.0);
    let e_ctrl = enclosing_control(end.0);
    if (s_ctrl.is_some() && s_ctrl == e_ctrl)
        || s_ctrl.is_some_and(|c| c == host || !html_select(dom, c))
        || e_ctrl.is_some_and(|c| c == host || !html_select(dom, c))
    {
        return None;
    }
    if selection(page).is_some_and(|(anchor, _)| {
        let anc_el = if dom.node_type(anchor.0).ok() == Some(NodeType::Element) {
            Some(anchor.0)
        } else {
            dom.parent_element(anchor.0).ok().flatten()
        };
        inside_select(dom, anchor.0) || anc_el.is_some_and(|el| dom.is_inert(el))
    }) && s_ctrl.is_none()
        && e_ctrl.is_none()
    {
        return None;
    }
    let after_select = |sel: NodeId| -> Option<Point> {
        Some((dom.parent(sel).ok()??, dom.index_in_parent(sel).ok()? + 1))
    };
    let before_select = |sel: NodeId| -> Option<Point> {
        Some((dom.parent(sel).ok()??, dom.index_in_parent(sel).ok()?))
    };
    let s = if let Some(sel) = s_ctrl { after_select(sel)? } else { start };
    let e = if let Some(sel) = e_ctrl { before_select(sel)? } else { end };
    let (mut s, mut e) = (s, e);
    // When `<html contenteditable>` is the editing host and a full-document selection spans across
    // `<body>` (e.g. `selectAllChildren(document.documentElement)`), clamp edits inside `document.body`
    // so `<body>` and `<head>` are never removed.
    if s != e && dom.element(host).is_ok_and(|el| el.is_html() && &*el.name.local == "html") {
        if let Ok(Some(body)) = dom.body(page.document()) {
            let body_start = (body, 0);
            let body_end = (body, len(dom, body));
            if crate::range::compare_boundary_points_dom(dom, s, body_start) < 0
                && crate::range::compare_boundary_points_dom(dom, e, body_end) > 0
            {
                s = body_start;
                e = body_end;
            }
        }
    }
    Some((s, e))
}

/// insertText (typing, `Input.insertText`): replaces the selection.
pub fn insert_text(page: &Rc<PageDom>, host: NodeId, text: &str) {
    let (start, end) = host_range(page, host);
    let Some((start, end)) = select_edit_range(page, host, start, end) else { return };
    // Replacement and continued typing form one edit. Keep typing inside
    // the link when that edit began on selected link text.
    let keep_link = if start == end {
        !is_user_input() || page.undo.borrow().continues_host_typing(host, start)
    } else {
        let dom = page.dom.borrow();
        enclosing_link(&dom, host, start.0).is_some_and(|link| dom.contains(link, end.0).unwrap_or(false))
    };
    edit(page, host, "insertText", Some(text), |page| {
        let caret = {
            let mut dom = page.dom.borrow_mut();
            let empty_inline = crate::edit_commands::empty_bold_typing_point(page, &dom, start, end);
            let touching = crate::edit_commands::inline_value::has_pending_toggle(page, (start, end))
                && crate::edit_commands::touching_inline_text(page, &dom, start, end);
            let child_plan = (start != end && empty_inline.is_none() && !touching)
                .then(|| child_line::Deletion::plan(page, &dom, host, start, end, false))
                .flatten();
            let mut partial_first_leaf = None;
            let mut retained_wrapper = None;
            if start != end && empty_inline.is_none() && !touching && child_plan.is_none() {
                let mut first = deep_forward(&dom, start);
                if !is_text(&dom, first.0) || first.1 >= len(&dom, first.0) {
                    if let Some(leaf) = dom.descendants(host).ok().and_then(|mut ds| {
                        ds.find(|&n| {
                            is_text(&dom, n)
                                && len(&dom, n) > 0
                                && editing_host(&dom, n) == Some(host)
                                && crate::range::compare_boundary_points_dom(&dom, (n, 0), start) >= 0
                                && crate::range::compare_boundary_points_dom(&dom, (n, 0), end) < 0
                        })
                    }) {
                        first = (leaf, 0);
                    }
                }
                let atomic_before_first = dom.descendants(host).ok().is_some_and(|mut ds| {
                    ds.any(|n| {
                        n != host
                            && n != first.0
                            && is_atomic_replaced(&dom, n)
                            && editing_host(&dom, n) == Some(host)
                            && dom.parent(n).ok().flatten().zip(dom.index_in_parent(n).ok()).is_some_and(|(p, idx)| {
                                crate::range::compare_boundary_points_dom(&dom, (p, idx), start) >= 0
                                    && crate::range::compare_boundary_points_dom(&dom, (p, idx + 1), first) <= 0
                            })
                    })
                });
                if !atomic_before_first {
                    if let Some((leaf, wrapper)) = selected_style_target(page, &dom, host, start, end) {
                        crate::edit_commands::inline_value::retain_replacement_style(
                            page,
                            &dom,
                            (start, end),
                            leaf,
                            wrapper,
                        );
                        retained_wrapper = Some(wrapper);
                    } else if is_text(&dom, first.0)
                        && first.1 == 0
                        && first.0 == end.0
                        && end.1 > 0
                        && end.1 < len(&dom, first.0)
                        && layout_block_of(page, &dom, start.0, host) == layout_block_of(page, &dom, first.0, host)
                    {
                        partial_first_leaf = Some(first.0);
                    }
                }
            }
            let caret = if let Some(point) = empty_inline {
                point
            } else if start == end || touching {
                start
            } else if let Some(plan) = child_plan {
                plan.apply(page, &mut dom, host)
            } else {
                let after = delete_range_in(page, &mut dom, host, start, end, false);
                partial_first_leaf
                    .filter(|&leaf| dom.is_connected(leaf).unwrap_or(false) && len(&dom, leaf) > 0)
                    .map(|leaf| (leaf, 0))
                    .unwrap_or(after)
            };
            if retained_wrapper.is_some_and(|w| {
                dom.is_connected(w).unwrap_or(false)
                    && (w == caret.0 || dom.contains(w, caret.0).unwrap_or(false))
            }) {
                page.typing_values.take();
            }
            let mut caret = caret;
            if text.starts_with('\n') && dom.element(caret.0).is_ok_and(|el| el.is_html() && pyro_dom::serialize::is_void(el.local_name())) {
                let Some(point) = typing_point(page, &dom, host, caret) else { return };
                caret = point;
            }
            for (index, part) in text.split('\n').enumerate() {
                if index != 0 {
                    // An inserted linefeed performs insertParagraph within
                    // the same edit and undo step as the surrounding text.
                    caret = split_block(page, &mut dom, host, caret);
                }
                if !part.is_empty() {
                    let was_block_void = dom.element(caret.0).is_ok_and(|el| {
                        el.is_html()
                            && pyro_dom::serialize::is_void(el.local_name())
                            && page.layout().computed_style_value(&dom, caret.0, "display") == "block"
                    });
                    let mut point = if index == 0 && empty_inline.is_some() { caret } else {
                        let Some(point) = typing_point(page, &dom, host, caret) else { return };
                        point
                    };
                    if was_block_void && !is_text(&dom, point.0) && point.1 > 0 {
                        if let Some(prev) = dom.child_at(point.0, point.1 - 1).ok().flatten() {
                            if is_text(&dom, prev) && whitespace::invisible_formatting_space(page, &dom, host, prev) {
                                let _ = dom.remove_child(point.0, prev);
                                point.1 -= 1;
                            }
                        }
                    }
                    let point = if index == 0 && !keep_link {
                        link_typing_point(page, &mut dom, host, point, start != end)
                    } else {
                        point
                    };
                    whitespace::consume_padding_lf(page, &mut dom, host, point, start == end);
                    let point = whitespace::trim_leading_space_for_typing(page, &mut dom, point);
                    let point = if !part.starts_with(' ') {
                        whitespace::trim_space_before_lf(page, &mut dom, point)
                    } else {
                        point
                    };
                    let point = whitespace::collapse_spaces_for_typing(page, &mut dom, host, point, part);
                    let inserted_end = insert_at_point_in(Some(page), &mut dom, point, part, true);
                    consume_trailing_padding_br(page, &mut dom, host, inserted_end, part, start == end);
                    whitespace::inserted(page, &mut dom, host, inserted_end, part);
                    caret = crate::edit_commands::inline_value::format_typed(
                        page,
                        &mut dom,
                        (start, end),
                        inserted_end,
                        part,
                    )
                    .unwrap_or(inserted_end);
                }
            }
            caret
        };
        if text.ends_with('\n') {
            crate::edit_commands::inline_value::set_break_caret(page, (start, end), caret);
        } else {
            set_selection(page, caret, caret);
        }
    });
}

/// A textarea or an input whose type takes typed text.
pub(crate) fn is_text_entry_control(dom: &Dom, el: NodeId) -> bool {
    use pyro_dom::forms::InputType;
    match local(dom, el).as_str() {
        "textarea" => true,
        "input" => !matches!(
            dom.input_type(el),
            Ok(InputType::Checkbox
                | InputType::Radio
                | InputType::File
                | InputType::Submit
                | InputType::Reset
                | InputType::Button
                | InputType::Image
                | InputType::Hidden)
        ),
        _ => false,
    }
}

/// Backspace / Delete: deletes the selection, else one character (merging
/// blocks at a block edge).
pub fn delete(page: &Rc<PageDom>, host: NodeId, backward: bool) {
    let input_type = if backward { "deleteContentBackward" } else { "deleteContentForward" };
    let original_selection = selection_range(page);
    let original_owner = original_selection.and_then(|(s, e)| selection_host(&page.dom.borrow(), s, e));
    if !before_edit(page, host, input_type, None, None) { return; }
    // A moved selection may choose another host. When the listeners leave
    // it alone, retain the command's editing host (including designMode's
    // document-body editing scope).
    let Some((start, end)) = selection_range(page) else { return };
    let current_owner = selection_host(&page.dom.borrow(), start, end);
    let (host, start, end) = if original_selection == Some((start, end)) && original_owner == current_owner {
        let dom = page.dom.borrow();
        let inert_in_host = |n| {
            let el = if dom.node_type(n).ok() == Some(NodeType::Element) {
                Some(n)
            } else {
                dom.parent_element(n).ok().flatten()
            };
            el.is_some_and(|e| dom.is_inert(e)) && (n == host || dom.contains(host, n).unwrap_or(false))
        };
        let partial_in_host = (editing_host(&dom, start.0) == Some(host) && inert_in_host(end.0))
            || (editing_host(&dom, end.0) == Some(host) && inert_in_host(start.0));
        drop(dom);
        if partial_in_host {
            (host, start, end)
        } else {
            let (start, end) = host_range(page, host);
            (host, start, end)
        }
    } else {
        let Some(host) = current_owner else { return };
        (host, start, end)
    };
    let Some((mut start, mut end)) = select_edit_range(page, host, start, end) else { return };
    let control = (start == end).then(|| page.dom.borrow().child_at(start.0, start.1).ok().flatten()).flatten()
        .filter(|&node| html_select(&page.dom.borrow(), node));
    if let Some(control) = control {
        if !backward {
            end.1 += 1;
        } else {
            let plan = paragraph_join::ControlLine::before_select(page, &page.dom.borrow(), host, control);
            if let Some(plan) = plan {
                apply_edit(page, host, input_type, None, None, |page| {
                    let caret = plan.apply(&mut page.dom.borrow_mut());
                    set_selection(page, caret, caret);
                });
                return;
            }
            // A locked predecessor or the beginning of the host has no
            // editable character to remove. Keep the control and its options.
            let Some(previous) = text_before_control(&page.dom.borrow(), host, start) else { return };
            start = previous;
            end = previous;
        }
    }
    let child_line = child_line::Deletion::plan(page, &page.dom.borrow(), host, start, end, backward);
    let (start, end, span) = if let Some(plan) = &child_line {
        (start, end, Some(plan.range))
    } else if start == end {
        let (caret, span) = target_range::deletion_plan(page, &page.dom.borrow(), host, start, backward);
        (caret, caret, span)
    } else {
        (start, end, Some((start, end)))
    };
    if span.is_none()
        || span.is_some_and(|(from, to)| from == to)
        || (backward && start == end && {
            let dom = page.dom.borrow();
            matches!(local(&dom, host).as_str(), "ol" | "ul")
        })
    {
        if start == end && (!backward || {
            let dom = page.dom.borrow();
            matches!(local(&dom, host).as_str(), "ol" | "ul" | "dl")
        }) {
            let sole_empty_li = {
                let dom = page.dom.borrow();
                let li = start.0;
                let li_tag = local(&dom, li);
                let host_is_list = matches!(local(&dom, host).as_str(), "ol" | "ul" | "dl");
                !is_text(&dom, li)
                    && start.1 == 0
                    && (li_tag == "li" || (host_is_list && matches!(li_tag.as_str(), "dt" | "dd")))
                    && (placeholder_block(&dom, li) || (host_is_list && dom.child_count(li).ok() == Some(0)))
                    && dom.parent_element(li).ok().flatten().is_some_and(|list| {
                        let list_tag = local(&dom, list);
                        let matching_list = if li_tag == "li" {
                            matches!(list_tag.as_str(), "ol" | "ul")
                        } else {
                            list_tag == "dl"
                        };
                        matching_list
                            && dom.child_count(list).ok() == Some(1)
                            && dom.parent(list).ok().flatten().is_some_and(|p| {
                                !matches!(local(&dom, p).as_str(), "td" | "th")
                                    && (p == host || editing_host(&dom, p) == Some(host))
                                    && (!backward
                                        || p == host
                                        || (matches!(local(&dom, p).as_str(), "li" | "dt" | "dd")
                                            && dom.child_count(p).ok() == Some(1)))
                            })
                    })
            };
            if sole_empty_li {
                apply_edit(page, host, input_type, None, None, |page| {
                    let before = selection(page);
                    let caret = {
                        let mut dom = page.dom.borrow_mut();
                        let li = start.0;
                        let list = dom.parent_element(li).ok().flatten().unwrap_or(host);
                        let parent = dom.parent(list).ok().flatten().unwrap_or(host);
                        let idx = dom.index_in_parent(list).unwrap_or(0);
                        let _ = dom.remove_child(parent, list);
                        if matches!(local(&dom, parent).as_str(), "ol" | "ul") && dom.child_count(parent).ok() == Some(0) {
                            if let Ok(doc) = dom.node_document(parent) {
                                if let (Ok(new_li), Ok(br)) = (dom.create_element(doc, "li"), dom.create_element(doc, "br")) {
                                    let _ = dom.append_child(new_li, br);
                                    let _ = dom.append_child(parent, new_li);
                                    (new_li, 0)
                                } else { (parent, idx) }
                            } else { (parent, idx) }
                        } else if local(&dom, parent) == "dl" && dom.child_count(parent).ok() == Some(0) {
                            if let Ok(doc) = dom.node_document(parent) {
                                if let (Ok(new_dd), Ok(br)) = (dom.create_element(doc, "dd"), dom.create_element(doc, "br")) {
                                    let _ = dom.append_child(new_dd, br);
                                    let _ = dom.append_child(parent, new_dd);
                                    (new_dd, 0)
                                } else { (parent, idx) }
                            } else { (parent, idx) }
                        } else if parent != host && dom.child_count(parent).ok() == Some(0) {
                            placeholder_if_empty(&mut dom, parent).unwrap_or((parent, 0))
                        } else {
                            (parent, idx.min(dom.child_count(parent).unwrap_or(0)))
                        }
                    };
                    set_selection(page, caret, caret);
                    if before != Some((caret, caret)) {
                        queue_selectionchange(page);
                    }
                });
                return;
            }
            let sole_empty_block = (!backward).then(|| {
                let dom = page.dom.borrow();
                let block = start.0;
                if block != host
                    && start.1 == 0
                    && !is_text(&dom, block)
                    && local(&dom, block) == "div"
                    && placeholder_block(&dom, block)
                {
                    let mut top = block;
                    while let Ok(Some(p)) = dom.parent(top) {
                        if p == host {
                            break;
                        }
                        if local(&dom, p) == "div" && dom.child_count(p).ok() == Some(1) {
                            top = p;
                        } else {
                            break;
                        }
                    }
                    (dom.parent(top).ok().flatten() == Some(host) && dom.child_count(host).ok() == Some(1))
                        .then_some(top)
                } else {
                    None
                }
            }).flatten();
            if let Some(top) = sole_empty_block {
                apply_edit(page, host, input_type, None, None, |page| {
                    let before = selection(page);
                    let caret = {
                        let mut dom = page.dom.borrow_mut();
                        let _ = dom.remove_child(host, top);
                        (host, 0)
                    };
                    set_selection(page, caret, caret);
                    if before != Some((caret, caret)) {
                        queue_selectionchange(page);
                    }
                });
                return;
            }
        }
        if backward && start == end {
            let empty_cell_li = {
                let dom = page.dom.borrow();
                let li = start.0;
                dom.element(li).is_ok_and(|el| el.is_html() && &*el.name.local == "li")
                    && dom.parent_element(li).ok().flatten()
                        .filter(|&list| dom.element(list).is_ok_and(|el| el.is_html() && matches!(&*el.name.local, "ol" | "ul")))
                        .and_then(|list| dom.parent_element(list).ok().flatten())
                        .is_some_and(|cell| dom.element(cell).is_ok_and(|el| el.is_html() && matches!(&*el.name.local, "td" | "th")))
            };
            if empty_cell_li {
                apply_edit(page, host, input_type, None, None, |page| {
                    let before = selection(page);
                    let caret = {
                        let mut dom = page.dom.borrow_mut();
                        exit_empty_list_item(page, &mut dom, host, start.0)
                    };
                    if let Some(caret) = caret {
                        set_selection(page, caret, caret);
                        if before != Some((caret, caret)) {
                            queue_selectionchange(page);
                        }
                    }
                });
            }
        }
        return;
    }
    let Some((from, to)) = span else {
        return;
    };
    apply_edit(page, host, input_type, None, None, |page| {
        let before = selection(page);
        let caret = {
            let mut dom = page.dom.borrow_mut();
            let inline_space = (start == end).then(|| whitespace::delete_inline_space(page, &mut dom, host, from, to)).flatten();
            if let Some(caret) = inline_space.or_else(|| whitespace::delete_after_spaces(page, &mut dom, host, from, to)) {
                drop(dom);
                set_selection(page, caret, caret);
                if before != Some((caret, caret)) {
                    queue_selectionchange(page);
                }
                return;
            }
            let adjacent_text = start == end && from.0 == to.0 && is_text(&dom, from.0)
                && [dom.prev_sibling(from.0), dom.next_sibling(from.0)].into_iter()
                    .any(|s| s.ok().flatten().is_some_and(|n| is_text(&dom, n)));
            let rebalance = adjacent_text && whitespace::visible_before_deletion(&dom, from, to);
            let repair = if start == end { whitespace::deletion_repair(page, &dom, host, start, backward) } else { None };
            let deleted_space = start == end
                && repair.is_none()
                && from.0 == to.0
                && to.1.checked_sub(from.1) == Some(1)
                && is_text(&dom, from.0)
                && dom.substring_data(from.0, from.1, 1).is_ok_and(|s| matches!(s.as_str(), " " | "\u{a0}"));
            let deleted_other_space = deleted_space && from.0 != start.0;
            if start != end && child_line.is_none() {
                if let Some((leaf, wrapper)) = selected_style_target(page, &dom, host, start, end) {
                    crate::edit_commands::inline_value::retain_replacement_style(
                        page,
                        &dom,
                        (start, end),
                        leaf,
                        wrapper,
                    );
                }
            }
            let caret = if let Some(plan) = child_line {
                let c = plan.apply(page, &mut dom, host);
                merge_adjacent_lists_near(&mut dom, host, c);
                c
            } else if let Some(caret) = paragraph_join::at_boundary(page, &mut dom, host, start, end, backward) {
                merge_adjacent_lists_near(&mut dom, host, caret);
                caret
            } else {
                let crossed = start == end && backward
                    && layout_block_of(page, &dom, from.0, host) != layout_block_of(page, &dom, start.0, host);
                let c = delete_content(page, &mut dom, host, start, end, backward, (from, to));
                if crossed {
                    merge_adjacent_lists_near(&mut dom, host, c);
                }
                c
            };
            let adjacent = (adjacent_text && caret == from)
                .then(|| whitespace::after_text_deletion(page, &mut dom, host, caret, rebalance)).flatten();
            let repaired = adjacent.is_some() || repair.is_some();
            let caret = adjacent.unwrap_or_else(|| {
                if let Some(repair) = repair {
                    whitespace::at(page, &mut dom, host, caret, repair);
                }
                caret
            });
            let cross_element_left = is_text(&dom, caret.0)
                && caret.1 == 0
                && !dom.prev_sibling(caret.0).ok().flatten().is_some_and(|n| is_text(&dom, n));
            if (deleted_other_space && (!repaired || !rebalance)) || (deleted_space && cross_element_left) {
                let point = if is_text(&dom, caret.0)
                    && dom.char_data(caret.0).is_ok_and(|s| s.starts_with([' ', '\u{a0}']))
                {
                    Some(caret)
                } else {
                    let prev = if is_text(&dom, caret.0) && caret.1 == 0 {
                        dom.prev_sibling(caret.0).ok().flatten().and_then(|sib| {
                            if is_text(&dom, sib) {
                                Some((sib, len(&dom, sib)))
                            } else {
                                let edge = editable_edge(&dom, (sib, len(&dom, sib)), false);
                                is_text(&dom, edge.0).then_some(edge)
                            }
                        })
                    } else {
                        let edge = editable_edge(&dom, caret, false);
                        is_text(&dom, edge.0).then_some(edge)
                    };
                    prev.filter(|&(n, _)| {
                        layout_block_of(page, &dom, n, host) == layout_block_of(page, &dom, caret.0, host)
                            && dom.char_data(n).is_ok_and(|s| s.ends_with([' ', '\u{a0}']))
                    })
                    .map(|(n, _)| (n, len(&dom, n)))
                };
                if let Some(point) = point {
                    whitespace::at(page, &mut dom, host, point, whitespace::Repair::Deleted);
                }
            } else if start != end {
                let block = layout_block_of(page, &dom, caret.0, host);
                let prev = editable_edge(&dom, caret, false);
                if is_text(&dom, prev.0)
                    && prev.1 == len(&dom, prev.0)
                    && layout_block_of(page, &dom, prev.0, host) == block
                    && dom.char_data(prev.0).is_ok_and(|s| s.ends_with([' ', '\u{a0}']))
                {
                    let n = len(&dom, prev.0);
                    whitespace::at(page, &mut dom, host, (prev.0, n), whitespace::Repair::Deleted);
                }
                let mut next = editable_edge(&dom, caret, true);
                while is_text(&dom, next.0) && len(&dom, next.0) == 0 {
                    let Some(n) = self::adjacent_text(&dom, next.0, block, true) else { break };
                    next = (n, 0);
                }
                if is_text(&dom, next.0)
                    && next.1 == 0
                    && layout_block_of(page, &dom, next.0, host) == block
                    && dom.char_data(next.0).is_ok_and(|s| s.starts_with([' ', '\u{a0}']))
                {
                    whitespace::at(page, &mut dom, host, (next.0, 0), whitespace::Repair::Deleted);
                }
            }
            caret
        };
        if start != end {
            crate::edit_commands::inline_value::set_break_caret(page, (start, end), caret);
        } else {
            set_selection(page, caret, caret);
        }
        if before != Some((caret, caret)) {
            queue_selectionchange(page);
        }
    });
}

fn selection_host(dom: &Dom, start: Point, end: Point) -> Option<NodeId> {
    let host = editing_host(dom, start.0)?;
    (editing_host(dom, end.0) == Some(host)).then_some(host)
}

/// Remove editable inline elements, comments, non-rendered subtrees, or
/// empty filler containers strictly (or inclusively) between `from` and `to`.
fn remove_skipped_between(
    page: &PageDom,
    dom: &mut Dom,
    host: NodeId,
    scope: NodeId,
    from: Point,
    to: Point,
    inclusive: bool,
    remove_empty_blocks: bool,
) {
    let plaintext = plaintext_at(dom, host);
    let skipped: Vec<NodeId> = dom
        .descendants(scope)
        .map(|d| d.collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|&n| {
            let cmp_a = crate::range::compare_boundary_points_dom(dom, (n, 0), from);
            let cmp_b = crate::range::compare_boundary_points_dom(dom, (n, len(dom, n)), to);
            let in_bounds = if inclusive { cmp_a >= 0 && cmp_b <= 0 } else { cmp_a > 0 && cmp_b < 0 };
            if n == scope
                || !in_bounds
                || dom.contains(n, from.0).unwrap_or(false)
                || dom.contains(n, to.0).unwrap_or(false)
            {
                return false;
            }
            if !is_text(dom, n) && dom.node_type(n).ok() != Some(NodeType::Element) {
                return true;
            }
            if is_text(dom, n) {
                return false;
            }
            if editing_host(dom, n) != Some(host) {
                return false;
            }
            if !remove_empty_blocks && !target_range::rendered(page, dom, n) {
                return true;
            }
            if plaintext {
                return false;
            }
            if remove_empty_blocks
                && matches!(
                    local(dom, n).as_str(),
                    "title" | "style" | "script" | "noscript" | "template" | "meta" | "link" | "base"
                )
            {
                return false;
            }
            if is_container(dom, n)
                && dom.child_count(n).ok() == Some(0)
                && (remove_empty_blocks || !is_block(dom, n))
                && !matches!(local(dom, n).as_str(), "td" | "th" | "li" | "dt" | "dd" | "caption")
            {
                return true;
            }
            is_container(dom, n)
                && !is_block(dom, n)
                && local(dom, n) != "br"
                && dom.descendants(n).ok().is_some_and(|mut ds| {
                    ds.all(|d| {
                        if is_text(dom, d) {
                            len(dom, d) == 0
                        } else if dom.node_type(d).ok() != Some(NodeType::Element) {
                            true
                        } else {
                            is_container(dom, d) && !is_block(dom, d) && local(dom, d) != "br" && dom.element(d).is_ok_and(|e| e.is_html())
                        }
                    })
                })
        })
        .collect();
    for n in skipped {
        if let Ok(Some(p)) = dom.parent(n) {
            if dom.is_connected(n).unwrap_or(false) && dom.remove_child(p, n).is_ok() && remove_empty_blocks {
                prune_empty_ancestors(dom, host, host, p);
            }
        }
    }
}

fn delete_content(
    page: &PageDom,
    dom: &mut Dom,
    host: NodeId,
    start: Point,
    end: Point,
    backward: bool,
    (from, to): (Point, Point),
) -> Point {
    if start == end && backward {
        if let Some(caret) = outdent_blockquote_at_caret(page, dom, host, start) {
            return caret;
        }
        if let Some(caret) = outdent_first_list_item_at_caret(page, dom, host, start) {
            return caret;
        }
        if let Some(caret) = unwrap_link_before_caret(page, dom, host, start, from) {
            return caret;
        }
    }
    if start == end && backward && !is_text(dom, start.0) {
        if let Ok(Some(br)) = dom.child_at(start.0, start.1) {
            if local(dom, br) == "br" && is_editable(dom, br) {
                let prev = start.1.checked_sub(1).and_then(|i| dom.child_at(start.0, i).ok().flatten());
                let next = dom.next_sibling(br).ok().flatten();
                if prev.is_some_and(|p| matches!(local(dom, p).as_str(), "ol" | "ul") && next.is_some_and(|n| local(dom, n) == local(dom, p))) {
                    let _ = dom.remove_child(start.0, br);
                    merge_adjacent_lists_near(dom, host, from);
                    return from;
                }
            }
        }
    }
    if start == end && from.0 != to.0 {
        if let Some(join) = paragraph_join::NestedJoin::at(page, dom, host, start, backward) {
            return join.apply(page, dom, host).unwrap_or(start);
        }
    }
    if start == end
        && backward
        && dom.parent(to.0).ok().flatten() == Some(from.0)
        && dom.index_in_parent(to.0).ok() == Some(from.1)
        && to.1 == len(dom, to.0)
        && to.0 != host
        && placeholder_block(dom, to.0)
    {
        let sole_li = local(dom, to.0) == "li"
            && matches!(local(dom, from.0).as_str(), "ol" | "ul")
            && dom.child_count(from.0).ok() == Some(1);
        let _ = dom.remove_child(from.0, to.0);
        if from.0 != host && dom.child_count(from.0).ok() == Some(0) {
            if let Ok(Some(gp)) = dom.parent(from.0) {
                let idx = dom.index_in_parent(from.0).unwrap_or(0);
                if sole_li && matches!(local(dom, gp).as_str(), "ol" | "ul") {
                    if let Ok(doc) = dom.node_document(gp) {
                        if let (Ok(new_li), Ok(br)) = (dom.create_element(doc, "li"), dom.create_element(doc, "br")) {
                            let _ = dom.append_child(new_li, br);
                            let _ = dom.insert_before(gp, new_li, Some(from.0));
                            let _ = dom.remove_child(gp, from.0);
                            return (new_li, 0);
                        }
                    }
                }
                let _ = dom.remove_child(gp, from.0);
                if sole_li && gp != host {
                    if dom.child_count(gp).ok() == Some(0) {
                        return placeholder_if_empty_in(Some(page), dom, gp).unwrap_or((gp, 0));
                    }
                    return (gp, idx.min(dom.child_count(gp).unwrap_or(0)));
                }
                prune_empty_ancestors(dom, host, host, gp);
                return if dom.is_connected(gp).unwrap_or(false) {
                    (gp, idx.min(dom.child_count(gp).unwrap_or(0)))
                } else {
                    host_start(dom, host)
                };
            }
        }
        merge_adjacent_lists_near(dom, host, from);
        return from;
    }
    if start == end && from.0 == to.0 && is_text(dom, from.0) {
        let block = layout_block_of(page, dom, from.0, host);
        if layout_block_of(page, dom, start.0, host) == block {
            if backward && to != start {
                remove_skipped_between(page, dom, host, block, to, start, true, false);
            } else if !backward && start != from {
                remove_skipped_between(page, dom, host, block, start, from, true, false);
            }
        }
        return remove_character(page, dom, host, start, from, to);
    }
    if start == end && from.0 != to.0 && is_text(dom, from.0) && is_text(dom, to.0) && layout_block_of(page, dom, from.0, host) == layout_block_of(page, dom, to.0, host) {
        let block = block_of(dom, from.0, host);
        remove_skipped_between(page, dom, host, block, from, to, false, false);
        let _ = dom.replace_data(to.0, 0, to.1, "");
        let _ = dom.replace_data(from.0, from.1, len(dom, from.0) - from.1, "");
        merge_adjacent_lists_near(dom, host, from);
        return from;
    }
    if let Some(right_list) = adjacent_list_boundary(page, dom, host, from, to) {
        // Join the two list items across the paragraph boundary. Other
        // items keep their original list; remove an exhausted list shell.
        let caret = delete_range_in(page, dom, host, from, to, true);
        if dom.child_count(right_list).ok() == Some(0) {
            let _ = dom.remove_node(right_list);
        }
        return collapse_whitespace_only_list_item(page, dom, host, caret);
    }
    if start == end && from.0 == to.0 && !is_text(dom, from.0) && to.1 == from.1 + 1 {
        if let Ok(Some(child)) = dom.child_at(from.0, from.1) {
            if !is_container(dom, child) || is_atomic_replaced(dom, child) || !is_editable(dom, child) || dom.child_count(child).ok() == Some(0) {
                let removed_block = is_layout_block(page, dom, child);
                let removed_hr = local(dom, child) == "hr";
                let replaced = matches!(
                    local(dom, child).as_str(),
                    "img" | "canvas" | "video" | "iframe" | "object" | "meter" | "progress" | "audio"
                ) && is_editable(dom, child)
                    && page.layout().computed_style_value(dom, child, "display").starts_with("inline");
                let removed_editable = is_editable(dom, child);
                let mut fallback_left_point = None;
                if from.0 != host {
                    let mut cur = from;
                    while cur.0 != host && cur.1 == 0 {
                        let Ok(Some(p)) = dom.parent(cur.0) else { break };
                        let Ok(idx) = dom.index_in_parent(cur.0) else { break };
                        cur = (p, idx);
                    }
                    if cur != from {
                        fallback_left_point = Some(cur);
                    }
                }
                if dom.remove_child(from.0, child).is_ok() && replaced {
                    whitespace::after_replaced_element(page, dom, host, from);
                }
                if !removed_block && !removed_editable && from.1 > 0 {
                    if let Ok(Some(ws)) = dom.child_at(from.0, from.1 - 1) {
                        if is_text(dom, ws)
                            && dom.prev_sibling(ws).ok().flatten().is_none()
                            && dom.next_sibling(ws).ok().flatten().is_some_and(|n| is_layout_block(page, dom, n))
                            && whitespace::collapses(page, dom, ws)
                            && dom.char_data(ws).is_ok_and(|s| s.bytes().all(|b| b.is_ascii_whitespace()))
                        {
                            let _ = dom.remove_child(from.0, ws);
                        }
                    }
                }
                if from.0 != host && dom.child_count(from.0).ok() == Some(0) {
                    if fallback_left_point.is_none() {
                        if let (Ok(Some(gp)), Ok(idx)) = (dom.parent(from.0), dom.index_in_parent(from.0)) {
                            fallback_left_point = Some((gp, idx));
                        }
                    }
                    prune_empty_ancestors(dom, host, host, from.0);
                }
                if removed_block && !removed_hr && dom.is_connected(start.0).unwrap_or(false) {
                    let left = if dom.is_connected(from.0).unwrap_or(false) && from.1 > 0 {
                        editable_edge(dom, from, false)
                    } else if let Some(fb) = fallback_left_point.filter(|p| dom.is_connected(p.0).unwrap_or(false)) {
                        editable_edge(dom, fb, false)
                    } else {
                        editable_edge(dom, start, false)
                    };
                    let right = if dom.is_connected(from.0).unwrap_or(false) && !backward {
                        let right_seed = if !is_text(dom, from.0) && from.1 == len(dom, from.0) && from.0 != host {
                            let mut cur = from.0;
                            loop {
                                if cur == host {
                                    break from;
                                }
                                if dom.next_sibling(cur).ok().flatten().is_some() {
                                    if let (Ok(Some(p)), Ok(idx)) = (dom.parent(cur), dom.index_in_parent(cur)) {
                                        break (p, idx + 1);
                                    }
                                    break from;
                                }
                                let Ok(Some(p)) = dom.parent(cur) else { break from };
                                cur = p;
                            }
                        } else {
                            from
                        };
                        editable_edge(dom, right_seed, true)
                    } else if let Some(fb) = (!backward)
                        .then_some(fallback_left_point)
                        .flatten()
                        .filter(|p| dom.is_connected(p.0).unwrap_or(false))
                    {
                        editable_edge(dom, fb, true)
                    } else {
                        editable_edge(dom, start, true)
                    };
                    if left != right && layout_block_of(page, dom, left.0, host) != layout_block_of(page, dom, right.0, host) {
                        if let Some(merged) = merge_blocks(page, dom, host, left, right) {
                            return merged;
                        }
                    }
                }
                let anchor = if dom.is_connected(from.0).unwrap_or(false) { from } else { start };
                if backward && start == end && !is_text(dom, anchor.0) {
                    if let Some(prev) = anchor.1.checked_sub(1).and_then(|i| dom.child_at(anchor.0, i).ok().flatten()) {
                        if let Some(end_of_prev) = merge_adjacent_lists(dom, host, prev) {
                            return end_of_prev;
                        }
                    }
                }
                let crossed_block = dom.is_connected(anchor.0).unwrap_or(false)
                    && dom.is_connected(start.0).unwrap_or(false)
                    && layout_block_of(page, dom, anchor.0, host) != layout_block_of(page, dom, start.0, host);
                if from != start && dom.is_connected(from.0).unwrap_or(false)
                    && layout_block_of(page, dom, from.0, host) == layout_block_of(page, dom, start.0, host)
                {
                    let block = block_of(dom, from.0, host);
                    let (a, b) = if backward { (from, start) } else { (start, from) };
                    remove_skipped_between(page, dom, host, block, a, b, true, false);
                }
                if (backward || removed_hr) && crossed_block && dom.is_connected(start.0).unwrap_or(false) {
                    return start;
                }
                let block = layout_block_of(page, dom, anchor.0, host);
                return placeholder_if_empty_in(Some(page), dom, block).unwrap_or(anchor);
            }
        }
    }
    if start != end {
        if start.0 == end.0 && !is_text(dom, start.0) && end.1 == start.1 + 1 {
        if let Ok(Some(table)) = dom.child_at(start.0, start.1) {
            if local(dom, table) == "table" && dom.element(table).is_ok_and(|e| e.is_html()) && is_editable(dom, table) {
                let _ = dom.remove_child(start.0, table);
                return placeholder_if_empty_in(Some(page), dom, start.0).unwrap_or(start);
            }
        }
    }
    let mut caret = delete_range_in(page, dom, host, start, end, true);
        if is_text(dom, caret.0) && len(dom, caret.0) == 0 {
            if let Some(fallback) = prune_empty_inline_ex(dom, host, block_of(dom, caret.0, host), caret.0, true) {
                caret = fallback;
            }
        }
        collapse_whitespace_only_list_item(page, dom, host, caret)
    } else if from == to {
        start
    } else if layout_block_of(page, dom, from.0, host) == layout_block_of(page, dom, to.0, host) {
        delete_range_in(page, dom, host, from, to, true)
    } else if backward {
        backward_join_list_items(page, dom, host, from, to)
            .or_else(|| merge_blocks(page, dom, host, from, to))
            .unwrap_or(start)
    } else {
        merge_blocks(page, dom, host, from, to).unwrap_or(start)
    }
}

fn backward_join_list_items(
    page: &PageDom,
    dom: &mut Dom,
    host: NodeId,
    from: Point,
    to: Point,
) -> Option<Point> {
    let from_block = block_of(dom, from.0, host);
    let to_block = block_of(dom, to.0, host);
    let is_item = |n| matches!(local(dom, n).as_str(), "li" | "dt" | "dd");
    // e.g. <ol><li>foo<li><p>[]bar</ol> or <ol><li><p>foo<li><p>[]bar</ol>
    if !is_item(to_block) {
        let to_item = dom.parent_element(to_block).ok()??;
        if is_item(to_item)
            && dom.first_child(to_item).ok()? == Some(to_block)
            && dom.prev_sibling(to_item).ok()? == Some(
                if is_item(from_block) { from_block } else { dom.parent_element(from_block).ok()?? },
            )
        {
            let prev_item = dom.prev_sibling(to_item).ok()??;
            let kids: Vec<NodeId> = dom.children(to_item).map(|c| c.collect()).unwrap_or_default();
            for k in kids {
                let _ = dom.append_child(prev_item, k);
            }
            let _ = dom.remove_node(to_item);
            return Some(deep_forward(dom, (to_block, 0)));
        }
        return None;
    }
    // e.g. <ol><li>foo<li>[]bar</ol> or <dl><dt>foo<dd>[]bar</dl>
    if !is_item(from_block) || dom.next_sibling(from_block).ok()? != Some(to_block) {
        return None;
    }
    let parent = dom.parent_element(from_block).ok()??;
    if dom.parent_element(to_block).ok()? != Some(parent)
        || !matches!(local(dom, parent).as_str(), "ol" | "ul" | "menu" | "dl")
    {
        return None;
    }
    let last_rendered = dom
        .children(from_block)
        .ok()?
        .filter(|&n| !(is_text(dom, n) && len(dom, n) == 0))
        .last();
    let first_rendered = dom
        .children(to_block)
        .ok()?
        .find(|&n| !(is_text(dom, n) && len(dom, n) == 0));
    if last_rendered.is_some_and(|n| local(dom, n) == "br" || is_block(dom, n))
        || first_rendered.is_none()
        || first_rendered.is_some_and(|n| is_block(dom, n))
    {
        return None;
    }
    let old_count = dom.child_count(from_block).ok()?;
    merge_blocks(page, dom, host, from, to)?;
    if let Ok(doc) = dom.node_document(from_block) {
        if let Ok(br) = dom.create_element(doc, "br") {
            let ref_child = dom.child_at(from_block, old_count).ok().flatten();
            let _ = dom.insert_before(from_block, br, ref_child);
            return Some(deep_forward(dom, (from_block, old_count + 1)));
        }
    }
    None
}

/// If a range deletion leaves a list item containing only collapsible
/// whitespace, remove that whitespace and insert a `<br>` placeholder.
fn collapse_whitespace_only_list_item(page: &PageDom, dom: &mut Dom, host: NodeId, caret: Point) -> Point {
    let block = block_of(dom, caret.0, host);
    if block == host || local(dom, block) != "li" {
        return caret;
    }
    let children: Vec<NodeId> = dom.children(block).map(|c| c.collect()).unwrap_or_default();
    if children.is_empty() || !children.iter().all(|&n| {
        is_text(dom, n)
            && whitespace::collapses(page, dom, n)
            && dom.char_data(n).is_ok_and(|s| s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')))
    }) {
        return caret;
    }
    for n in children {
        let _ = dom.remove_child(block, n);
    }
    placeholder_if_empty(dom, block).unwrap_or(caret)
}

fn merge_adjacent_lists_near(dom: &mut Dom, host: NodeId, point: Point) {
    if !dom.is_connected(point.0).unwrap_or(false) {
        return;
    }
    if !is_text(dom, point.0) {
        if let Some(prev) = point.1.checked_sub(1).and_then(|i| dom.child_at(point.0, i).ok().flatten()) {
            let _ = merge_adjacent_lists(dom, host, prev);
        }
        if let Ok(Some(cur)) = dom.child_at(point.0, point.1) {
            if let Ok(Some(prev)) = dom.prev_sibling(cur) {
                let _ = merge_adjacent_lists(dom, host, prev);
            }
        }
    }
    let mut cur = Some(point.0);
    while let Some(node) = cur {
        if matches!(local(dom, node).as_str(), "ol" | "ul") {
            let _ = merge_adjacent_lists(dom, host, node);
        }
        if node == host {
            break;
        }
        cur = dom.parent_element(node).ok().flatten();
    }
}

fn merge_adjacent_lists(dom: &mut Dom, host: NodeId, left: NodeId) -> Option<Point> {
    let tag = local(dom, left);
    if !matches!(tag.as_str(), "ol" | "ul")
        || !dom.element(left).is_ok_and(|el| el.is_html())
        || editing_host(dom, left) != Some(host)
        || !is_editable(dom, left)
    {
        return None;
    }
    let mut last_item = None;
    let mut moved = false;
    while let Some(right) = dom.next_sibling(left).ok().flatten() {
        if local(dom, right) != tag
            || !dom.element(right).is_ok_and(|el| el.is_html())
            || editing_host(dom, right) != Some(host)
            || !is_editable(dom, right)
        {
            break;
        }
        if last_item.is_none() {
            last_item = dom.last_child(left).ok().flatten();
        }
        while let Ok(Some(child)) = dom.first_child(right) {
            if dom.append_child(left, child).is_err() {
                break;
            }
            moved = true;
        }
        if dom.child_count(right).ok() == Some(0) {
            if let Ok(Some(p)) = dom.parent(right) {
                let _ = dom.remove_child(p, right);
            }
        } else {
            break;
        }
    }
    if !moved {
        return None;
    }
    last_item.map(|item| editable_edge(dom, (item, len(dom, item)), false))
}

fn adjacent_list_boundary(page: &PageDom, dom: &Dom, host: NodeId, from: Point, to: Point) -> Option<NodeId> {
    let left = layout_block_of(page, dom, from.0, host);
    let right = layout_block_of(page, dom, to.0, host);
    if left == right || ![left, right].into_iter().all(|n| matches!(local(dom, n).as_str(), "dt" | "dd" | "li")) {
        return None;
    }
    let a = dom.parent(left).ok()??;
    let b = dom.parent(right).ok()??;
    if a == b || dom.next_sibling(a).ok()?? != b {
        return None;
    }
    [a, b].into_iter().all(|n| n != host && matches!(local(dom, n).as_str(), "dl" | "ul" | "ol")).then_some(b)
}

fn prune_empty_ancestors(dom: &mut Dom, host: NodeId, keep_block: NodeId, cur: NodeId) {
    let _ = prune_empty_ancestors_point(dom, host, keep_block, cur);
}

fn prune_empty_ancestors_point(dom: &mut Dom, host: NodeId, keep_block: NodeId, mut cur: NodeId) -> Option<Point> {
    let protected = |dom: &Dom, n: NodeId| matches!(local(dom, n).as_str(), "body" | "head" | "html" | "td" | "th");
    let mut fallback = None;
    while cur != host
        && cur != keep_block
        && !protected(dom, cur)
        && !dom.contains(cur, keep_block).unwrap_or(false)
        && dom.child_count(cur).ok() == Some(0)
    {
        let Ok(Some(gp)) = dom.parent(cur) else { break };
        let idx = dom.index_in_parent(cur).unwrap_or(0);
        let _ = dom.remove_child(gp, cur);
        fallback = Some((gp, idx));
        cur = gp;
    }
    fallback
}

fn remove_character(page: &PageDom, dom: &mut Dom, host: NodeId, _start: Point, from: Point, to: Point) -> Point {
    let _ = dom.replace_data(from.0, from.1, to.1 - from.1, "");
    if from.1 == 0
        && whitespace::collapses(page, dom, from.0)
        && !crate::edit_commands::newlines_significant_in(page, dom, from.0)
    {
        if let Ok(text) = dom.char_data(from.0) {
            if matches!(text.as_bytes().first(), Some(b'\n' | b'\r' | b'\t'))
                && (dom.prev_sibling(from.0).ok().flatten().is_none()
                    || dom.prev_sibling(from.0).ok().flatten().is_some_and(|n| is_layout_block(page, dom, n) || local(dom, n) == "br"))
            {
                let strip = text.bytes().take_while(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')).count();
                if strip > 0 {
                    let units = pyro_dom::dom::utf16_len(&text[..strip]);
                    let _ = dom.replace_data(from.0, 0, units, "");
                }
            }
        }
    }
    let block = layout_block_of(page, dom, from.0, host);
    // Prune an emptied text node and any now-empty inline wrappers up to `block`
    // (e.g. `<p>a<span>b[]</span>c</p>` or `a[]<span style="white-space:pre;"> </span>b`).
    if len(dom, from.0) == 0 {
        if let Ok(Some(parent)) = dom.parent(from.0) {
            if parent != host && parent != block && !is_layout_block(page, dom, parent) {
                let mut fallback = (parent, dom.index_in_parent(from.0).unwrap_or(0));
                let _ = dom.remove_child(parent, from.0);
                let mut cur = parent;
                let plaintext = plaintext_at(dom, host);
                while cur != host
                    && cur != block
                    && !is_layout_block(page, dom, cur)
                    && !(plaintext && paragraph_join::formatting_element(dom, cur))
                    && dom.child_count(cur).ok() == Some(0)
                {
                    let Ok(Some(gp)) = dom.parent(cur) else { break };
                    let idx = dom.index_in_parent(cur).unwrap_or(0);
                    let _ = dom.remove_child(gp, cur);
                    fallback = (gp, idx);
                    cur = gp;
                }
                return placeholder_if_empty_in(Some(page), dom, block).unwrap_or(fallback);
            }
            if [dom.prev_sibling(from.0).ok().flatten(), dom.next_sibling(from.0).ok().flatten()]
                .into_iter()
                .flatten()
                .any(|s| enclosing_link(dom, host, s).is_some())
            {
                let idx = dom.index_in_parent(from.0).unwrap_or(0);
                let _ = dom.remove_child(parent, from.0);
                return placeholder_if_empty_in(Some(page), dom, block).unwrap_or((parent, idx));
            }
        }
    }
    if len(dom, from.0) == 0 {
        if let Ok(Some(parent)) = dom.parent(from.0) {
            if parent == block {
                if let Some(caret) = br_for_empty_anonymous_line(dom, parent, from.0) {
                    return caret;
                }
            }
        }
    }
    if let Some(caret) = placeholder_if_empty_in(Some(page), dom, block) {
        return caret;
    }
    // Deleting the last character on the final line of a preserved-newline block leaves a
    // trailing `\n` that collapses in layout without a placeholder `<br>`.
    if from.1 == len(dom, from.0)
        && dom.char_data(from.0).is_ok_and(|t| t.ends_with('\n'))
        && crate::edit_commands::newlines_significant_in(page, dom, from.0)
    {
        let mut at = from.0;
        let mut at_block_end = true;
        while at != block {
            if let Ok(Some(next)) = dom.next_sibling(at) {
                if is_block(dom, next) {
                    break;
                }
                at_block_end = false;
                break;
            }
            let Ok(Some(p)) = dom.parent(at) else {
                at_block_end = false;
                break;
            };
            at = p;
        }
        if at_block_end {
            if let (Ok(Some(parent)), Ok(doc), Ok(idx)) = (dom.parent(from.0), dom.node_document(from.0), dom.index_in_parent(from.0)) {
                if let Ok(br) = dom.create_element(doc, "br") {
                    let before = dom.child_at(parent, idx + 1).ok().flatten();
                    let _ = dom.insert_before(parent, br, before);
                }
            }
        }
    }
    from
}

/// If emptying `text` leaves an anonymous line between/adjacent to non-editable block children
/// in `parent`, replace the empty text node with a `<br>` so the line remains reachable.
fn br_for_empty_anonymous_line(dom: &mut Dom, parent: NodeId, text: NodeId) -> Option<Point> {
    let prev = dom.prev_sibling(text).ok().flatten();
    let next = dom.next_sibling(text).ok().flatten();
    let has_non_editable_block = [prev, next].into_iter().flatten().any(|s| is_block(dom, s) && !is_editable(dom, s));
    let bounded = prev.is_none_or(|s| is_block(dom, s)) && next.is_none_or(|s| is_block(dom, s));
    if !has_non_editable_block || !bounded {
        return None;
    }
    let idx = dom.index_in_parent(text).ok()?;
    let doc = dom.node_document(parent).ok()?;
    let br = dom.create_element(doc, "br").ok()?;
    dom.replace_child(parent, br, text).ok()?;
    Some((parent, idx))
}

fn placeholder_block(dom: &Dom, n: NodeId) -> bool {
    let Some(host) = editing_host(dom, n) else { return false };
    is_block(dom, n) && dom.child_count(n).ok() == Some(1)
        && dom.first_child(n).ok().flatten().is_some_and(|br| local(dom, br) == "br" && editing_host(dom, br) == Some(host))
}

fn placeholder_block_in(page: &PageDom, dom: &Dom, n: NodeId) -> bool {
    let Some(host) = editing_host(dom, n) else { return false };
    if !is_layout_block(page, dom, n) {
        return false;
    }
    let Ok(nodes) = dom.descendants(n) else { return false };
    let mut br_count = 0usize;
    for d in nodes.skip(1) {
        if is_text(dom, d) {
            if len(dom, d) > 0 { return false; }
        } else if local(dom, d) == "br" && editing_host(dom, d) == Some(host) {
            br_count += 1;
            if br_count > 1 { return false; }
        } else if !is_container(dom, d)
            || is_layout_block(page, dom, d)
            || html_select(dom, d)
            || editable_attr(dom, d) == Some(false)
        {
            return false;
        }
    }
    br_count == 1
}

/// Backspace at the very start of a `<blockquote>` outdents its first line or
/// child block rather than merging the quoted block into preceding text.
fn outdent_blockquote_at_caret(_page: &PageDom, dom: &mut Dom, host: NodeId, start: Point) -> Option<Point> {
    let mut cur = if is_text(dom, start.0) { dom.parent_element(start.0).ok()? } else { Some(start.0) };
    let mut bq = None;
    while let Some(el) = cur {
        if el == host || matches!(local(dom, el).as_str(), "li" | "dt" | "dd" | "td" | "th") {
            break;
        }
        if local(dom, el) == "blockquote" && editing_host(dom, el) == Some(host) {
            bq = Some(el);
            break;
        }
        cur = dom.parent_element(el).ok().flatten();
    }
    let bq = bq?;
    if deep_forward(dom, (bq, 0)) != deep_forward(dom, start) {
        return None;
    }
    let parent = dom.parent(bq).ok()??;
    let doc = dom.node_document(bq).ok()?;
    let first_child = dom.first_child(bq).ok()??;
    let has_attrs = dom.attributes(bq).ok().is_some_and(|a| !a.is_empty());

    let copy_attrs = |dom: &mut Dom, src: NodeId, dst: NodeId| {
        let Ok(attrs) = dom.attributes(src).map(|a| a.to_vec()) else { return };
        for a in attrs {
            let ns = (!a.name.ns.is_empty()).then_some(&*a.name.ns);
            let _ = dom.set_attribute_ns(dst, ns, &a.qualified_name(), &a.value);
        }
    };
    let clear_attrs = |dom: &mut Dom, src: NodeId| {
        let Ok(attrs) = dom.attributes(src).map(|a| a.to_vec()) else { return };
        for a in attrs {
            let ns = (!a.name.ns.is_empty()).then_some(&*a.name.ns);
            let _ = dom.remove_attribute_ns(src, ns, &a.name.local);
        }
    };

    if is_block(dom, first_child) {
        if has_attrs {
            let wrapper = dom.create_element(doc, "div").ok()?;
            copy_attrs(dom, bq, wrapper);
            dom.insert_before(parent, wrapper, Some(bq)).ok()?;
            dom.append_child(wrapper, first_child).ok()?;
            if dom.child_count(bq).ok() == Some(0) {
                let _ = dom.remove_node(bq);
            } else {
                clear_attrs(dom, bq);
                let _ = dom.append_child(wrapper, bq);
            }
        } else if local(dom, first_child) == "div"
            && dom.first_child(first_child).ok().flatten().is_some_and(|c| is_block(dom, c))
            && dom.child_count(first_child).ok().unwrap_or(0) > 1
        {
            let rest: Vec<_> = dom.children(first_child).ok()?.skip(1).collect();
            let bq_rest: Vec<_> = dom.children(bq).ok()?.skip(1).collect();
            dom.insert_before(parent, first_child, Some(bq)).ok()?;
            let first_in_bq = bq_rest.first().copied();
            for n in rest {
                let _ = dom.insert_before(bq, n, first_in_bq);
            }
            if dom.child_count(bq).ok() == Some(0) {
                let _ = dom.remove_node(bq);
            } else {
                let _ = dom.append_child(first_child, bq);
            }
        } else {
            dom.insert_before(parent, first_child, Some(bq)).ok()?;
            if dom.child_count(bq).ok() == Some(0) {
                let _ = dom.remove_node(bq);
            }
        }
        return Some(start);
    }

    let mut line = Vec::new();
    let mut br_sep = None;
    let mut child = Some(first_child);
    while let Some(n) = child {
        if is_block(dom, n) {
            break;
        }
        if local(dom, n) == "br" {
            br_sep = Some(n);
            break;
        }
        line.push(n);
        child = dom.next_sibling(n).ok().flatten();
    }
    let has_more = br_sep.and_then(|b| dom.next_sibling(b).ok().flatten()).is_some()
        || (br_sep.is_none() && child.is_some());

    if has_attrs {
        let wrapper = dom.create_element(doc, "div").ok()?;
        copy_attrs(dom, bq, wrapper);
        dom.insert_before(parent, wrapper, Some(bq)).ok()?;
        for n in line {
            let _ = dom.append_child(wrapper, n);
        }
        if let Some(br) = br_sep {
            if has_more {
                let _ = dom.remove_node(br);
            } else {
                let _ = dom.append_child(wrapper, br);
            }
        }
        if dom.child_count(bq).ok() == Some(0) {
            let _ = dom.remove_node(bq);
        } else {
            clear_attrs(dom, bq);
            let _ = dom.append_child(wrapper, bq);
        }
        return Some(start);
    }

    if dom.prev_sibling(bq).ok().flatten().is_some_and(|prev| !is_block(dom, prev) && local(dom, prev) != "br") {
        let br = dom.create_element(doc, "br").ok()?;
        dom.insert_before(parent, br, Some(bq)).ok()?;
    }
    for n in line {
        let _ = dom.insert_before(parent, n, Some(bq));
    }
    if let Some(br) = br_sep {
        if has_more {
            let _ = dom.remove_node(br);
        } else {
            let _ = dom.insert_before(parent, br, Some(bq));
        }
    }
    if dom.child_count(bq).ok() == Some(0) {
        let _ = dom.remove_node(bq);
    }
    Some(start)
}

/// Backspace at the very start of the first item of a list outdents that item
/// into its outer list (or default paragraph separator) rather than merging it
/// into preceding inline content.
fn outdent_first_list_item_at_caret(page: &PageDom, dom: &mut Dom, host: NodeId, start: Point) -> Option<Point> {
    let mut cur = if is_text(dom, start.0) { dom.parent_element(start.0).ok()? } else { Some(start.0) };
    let mut item = None;
    while let Some(el) = cur {
        if el == host || matches!(local(dom, el).as_str(), "td" | "th" | "caption") {
            break;
        }
        if matches!(local(dom, el).as_str(), "li" | "dt" | "dd") && editing_host(dom, el) == Some(host) {
            item = Some(el);
            break;
        }
        cur = dom.parent_element(el).ok().flatten();
    }
    let item = item?;
    if dom.prev_sibling(item).ok()?.is_some() {
        return None;
    }
    // Check that caret lies at the start of `item` before any nested list/block,
    // without descending past an intervening block boundary inside `item` if another block precedes caret.
    if deep_forward(dom, (item, 0)) != deep_forward(dom, start) {
        return None;
    }
    let list = dom.parent_element(item).ok()??;
    if list == host || editing_host(dom, list) != Some(host) {
        return None;
    }
    let item_tag = local(dom, item);
    let list_tag = local(dom, list);
    let valid = if item_tag == "li" {
        matches!(list_tag.as_str(), "ol" | "ul")
    } else {
        list_tag == "dl"
    };
    if !valid {
        return None;
    }
    let list_parent = dom.parent_element(list).ok()??;
    if list_parent != host && editing_host(dom, list_parent) != Some(host) {
        return None;
    }
    let item_kids: Vec<NodeId> = dom.children(item).ok()?.collect();
    let saved = paragraph_join::snapshot_styles(page, dom, &item_kids);

    let caret = if item_tag == "li" && matches!(local(dom, list_parent).as_str(), "ol" | "ul") {
        // Nested list directly inside another list: lift `<li>` out before `list`.
        dom.insert_before(list_parent, item, Some(list)).ok()?;
        if dom.child_count(list).ok() == Some(0) {
            let _ = dom.remove_child(list_parent, list);
        }
        start
    } else if item_tag == "li" && local(dom, list_parent) == "li" {
        // Nested list inside a parent `<li>`: lift into parent `<li>`'s list.
        let Some(outer_list) = dom.parent_element(list_parent).ok().flatten()
            .filter(|&ol| matches!(local(dom, ol).as_str(), "ol" | "ul") && editing_host(dom, ol) == Some(host))
        else {
            return None;
        };
        let insert_ref = if dom.prev_sibling(list).ok()?.is_some() {
            dom.next_sibling(list_parent).ok()?
        } else {
            Some(list_parent)
        };
        dom.insert_before(outer_list, item, insert_ref).ok()?;
        if dom.child_count(list).ok() == Some(0) {
            let _ = dom.remove_child(list_parent, list);
        }
        if dom.child_count(list_parent).ok() == Some(0) {
            let _ = dom.remove_child(outer_list, list_parent);
        }
        start
    } else {
        // Outdent into a `defaultParagraphSeparator` block (`<div>` or `<p>`),
        // unless preceded directly by another list (whose items join across the boundary).
        if let Some(prev) = dom.prev_sibling(list).ok()? {
            if matches!(local(dom, prev).as_str(), "ol" | "ul" | "dl") {
                return None;
            }
            // Remove a single trailing `<br>` ending the preceding inline run (`foo<br><ol>...`).
            if local(dom, prev) == "br"
                && editing_host(dom, prev) == Some(host)
                && dom.prev_sibling(prev).ok()?.is_some_and(|p| local(dom, p) != "br" && !is_layout_block(page, dom, p))
            {
                let _ = dom.remove_child(list_parent, prev);
            }
        }
        let doc = dom.node_document(list).ok()?;
        let sep = dom.document_data(doc).ok()?.default_paragraph_separator;
        let para = dom.create_element(doc, sep).ok()?;
        dom.insert_before(list_parent, para, Some(list)).ok()?;
        for k in item_kids {
            let _ = dom.append_child(para, k);
        }
        let _ = dom.remove_child(list, item);
        if dom.child_count(list).ok() == Some(0) {
            let _ = dom.remove_child(list_parent, list);
        }
        if dom.contains(para, start.0).unwrap_or(false) {
            start
        } else {
            deep_forward(dom, (para, 0))
        }
    };
    paragraph_join::apply_preserved_styles(page, dom, saved);
    Some(caret)
}

fn unwrap_link_before_caret(page: &PageDom, dom: &mut Dom, host: NodeId, start: Point, from: Point) -> Option<Point> {
    if enclosing_html(dom, start.0, &["a"]).is_some_and(|a| editing_host(dom, a) == Some(host)) {
        return None;
    }
    let link = enclosing_html(dom, from.0, &["a"]).filter(|&a| {
        a != host && editing_host(dom, a) == Some(host) && is_editable(dom, a)
    })?;
    if layout_block_of(page, dom, link, host) != layout_block_of(page, dom, start.0, host) {
        return None;
    }
    if deep_backward(dom, (link, len(dom, link))).0 != from.0 {
        return None;
    }
    let parent = dom.parent(link).ok()??;
    let idx = dom.index_in_parent(link).ok()?;
    let kids: Vec<NodeId> = dom.children(link).ok()?.collect();
    let moved = kids.len() as u32;
    for k in kids {
        dom.insert_before(parent, k, Some(link)).ok()?;
    }
    dom.remove_child(parent, link).ok()?;
    let mut caret = start;
    if caret.0 == parent && caret.1 > idx {
        caret.1 = caret.1.saturating_sub(1) + moved;
    }
    Some(caret)
}

fn selected_style_target(page: &PageDom, dom: &Dom, host: NodeId, start: Point, end: Point) -> Option<(NodeId, NodeId)> {
    let mut first = deep_forward(dom, start);
    if !is_text(dom, first.0) || first.1 >= len(dom, first.0) {
        if let Some(leaf) = dom.descendants(host).ok()?.find(|&n| {
            is_text(dom, n)
                && len(dom, n) > 0
                && editing_host(dom, n) == Some(host)
                && crate::range::compare_boundary_points_dom(dom, (n, 0), start) >= 0
                && crate::range::compare_boundary_points_dom(dom, (n, 0), end) < 0
        }) {
            first = (leaf, 0);
        }
    }
    let mut last = deep_backward(dom, end);
    if is_text(dom, last.0) && last.1 == 0 {
        if let Some(leaf) = dom
            .descendants(host)
            .ok()?
            .filter(|&n| {
                is_text(dom, n)
                    && len(dom, n) > 0
                    && editing_host(dom, n) == Some(host)
                    && crate::range::compare_boundary_points_dom(dom, (n, len(dom, n)), start) > 0
                    && crate::range::compare_boundary_points_dom(dom, (n, len(dom, n)), end) <= 0
            })
            .last()
        {
            last = (leaf, len(dom, leaf));
        }
    }
    let block = layout_block_of(page, dom, first.0, host);
    let last_in_block = if layout_block_of(page, dom, last.0, host) == block {
        last
    } else {
        (block, len(dom, block))
    };
    selected_inline_wrapper(dom, block, first.0, first, last_in_block).map(|w| (first.0, w))
}

fn merge_across_body(
    page: &PageDom,
    dom: &mut Dom,
    host: NodeId,
    body: NodeId,
    first: NodeId,
    second: NodeId,
    from: Point,
    to: Point,
) -> Option<Point> {
    let from_in_body = from.0 == body || dom.contains(body, from.0).unwrap_or(false);
    let to_in_body = to.0 == body || dom.contains(body, to.0).unwrap_or(false);
    if from_in_body == to_in_body {
        return None;
    }
    let is_placeholder = |dom: &Dom, node: NodeId| {
        placeholder_block_in(page, dom, node)
            || (node == body && dom.children(body).ok().is_some_and(|cs| {
                let kids: Vec<_> = cs.collect();
                let non_empty: Vec<_> = kids.into_iter().filter(|&k| !(is_text(dom, k) && len(dom, k) == 0)).collect();
                non_empty.is_empty() || matches!(non_empty.as_slice(), &[br] if local(dom, br) == "br")
            }))
    };
    if from_in_body {
        if first != body && first != host {
            return None;
        }
        // `<body>` precedes an outside block (e.g. `<div>`): merge the block into `<body>`.
        if is_placeholder(dom, body) {
            let old: Vec<NodeId> = dom.children(body).ok()?.collect();
            for c in old {
                let _ = dom.remove_child(body, c);
            }
            let kids: Vec<NodeId> = dom.children(second).ok()?.collect();
            for k in kids {
                dom.append_child(body, k).ok()?;
            }
            if let Ok(Some(p)) = dom.parent(second) {
                let _ = dom.remove_child(p, second);
            }
            whitespace::after_join(page, dom, host, (body, 0));
            return Some(deep_forward(dom, (body, 0)));
        }
        let kids: Vec<NodeId> = dom.children(second).ok()?.collect();
        for k in kids {
            dom.append_child(body, k).ok()?;
        }
        if let Ok(Some(p)) = dom.parent(second) {
            let _ = dom.remove_child(p, second);
        }
        whitespace::after_join(page, dom, host, from);
        return Some(if dom.is_connected(from.0).unwrap_or(false) { from } else { (body, len(dom, body)) });
    }
    // Outside block (`first`) precedes `<body>` or a block inside `<body>` (`dest`):
    // prepend `first`'s contents into `dest` so `<body>` stays intact.
    let dest = if second == host { body } else { second };
    if first == host || dest == first || dom.contains(first, dest).unwrap_or(false) {
        return None;
    }
    if is_placeholder(dom, dest) {
        let old: Vec<NodeId> = dom.children(dest).ok()?.collect();
        for c in old {
            let _ = dom.remove_child(dest, c);
        }
    }
    let anchor = dom.first_child(dest).ok()?;
    let kids: Vec<NodeId> = dom.children(first).ok()?.collect();
    for k in kids {
        dom.insert_before(dest, k, anchor).ok()?;
    }
    if let Ok(Some(p)) = dom.parent(first) {
        let _ = dom.remove_child(p, first);
    }
    let seam = if dom.is_connected(from.0).unwrap_or(false) {
        from
    } else {
        deep_backward(dom, anchor.map_or((dest, len(dom, dest)), |a| (dest, dom.index_in_parent(a).unwrap_or(0))))
    };
    whitespace::after_join(page, dom, host, seam);
    Some(seam)
}

/// Merge the blocks selected by the planner. In particular, retain any
/// hidden sibling that was skipped when resolving the visible target.
fn merge_blocks(page: &PageDom, dom: &mut Dom, host: NodeId, from: Point, to: Point) -> Option<Point> {
    let mut first = layout_block_of(page, dom, from.0, host);
    let second = layout_block_of(page, dom, to.0, host);
    if first == second || in_text_only_element(dom, from.0) || in_text_only_element(dom, to.0) {
        return None;
    }
    if let Some(body) = dom.body(page.document()).ok().flatten().filter(|&b| b != host && dom.contains(host, b).unwrap_or(false)) {
        if let Some(caret) = merge_across_body(page, dom, host, body, first, second, from, to) {
            return Some(caret);
        }
    }
    let flex_grid = |n| matches!(
        page.layout().computed_style_value(dom, n, "display").as_str(),
        "flex" | "inline-flex" | "grid" | "inline-grid"
    );
    if second == host || (dom.contains(second, first).ok()? && !flex_grid(second)) {
        let container = second;
        let mut top = first;
        let mut at_end = true;
        while top != container {
            let Some(p) = dom.parent(top).ok()? else { at_end = false; break };
            if p == container { break; }
            let mut next = dom.next_sibling(top).ok()?;
            while let Some(sib) = next {
                if is_text(dom, sib) || dom.node_type(sib).ok() == Some(NodeType::Element) {
                    break;
                }
                next = dom.next_sibling(sib).ok()?;
            }
            if next.is_some() { at_end = false; break; }
            top = p;
        }
        if at_end && dom.parent(top).ok()? == Some(container) {
            let mut source = to.0;
            while source != container && dom.parent(source).ok()?? != container {
                source = dom.parent(source).ok()??;
            }
            if source == container {
                if let Ok(Some(br)) = dom.child_at(container, to.1) {
                    if local(dom, br) == "br" && editing_host(dom, br) == Some(host) {
                        let _ = dom.remove_child(container, br);
                        if !placeholder_block_in(page, dom, first) {
                            if let Some(tbr) = dom.last_child(first).ok().flatten().filter(|&b| {
                                local(dom, b) == "br"
                                    && editing_host(dom, b) == Some(host)
                                    && dom.prev_sibling(b).ok().flatten().is_some_and(|p| local(dom, p) != "br")
                            }) {
                                let _ = dom.remove_child(first, tbr);
                            }
                        }
                        return Some(if placeholder_block_in(page, dom, first) {
                            (first, 0)
                        } else {
                            deep_backward(dom, (first, len(dom, first)))
                        });
                    }
                }
                return None;
            }
            let mut seam = from;
            let mut trailing_break = None;
            let inline = dom
                .descendants(first)
                .ok()?
                .skip(1)
                .filter(|&n| is_text(dom, n) || dom.node_type(n).ok() == Some(NodeType::Element) && !is_container(dom, n))
                .collect::<Vec<_>>();
            for n in inline.into_iter().rev() {
                if !target_range::rendered(page, dom, n) {
                    continue;
                }
                if local(dom, n) == "br" && trailing_break.is_none() && editing_host(dom, n) == Some(host) {
                    trailing_break = Some(n);
                    continue;
                }
                if is_text(dom, n) && editing_host(dom, n) == Some(host) {
                    seam = (n, len(dom, n));
                }
                break;
            }
            remove_skipped_between(page, dom, host, host, from, to, false, true);
            let _ = paragraph_join::push_down_merged_block_styles(page, dom, host, first, second, to);
            let moved = paragraph_join::join_anonymous_right(page, dom, host, container, first, source, seam)?;
            if let Some(br) = trailing_break {
                let br_parent = dom.parent(br).ok().flatten();
                dom.remove_node(br).ok()?;
                if let Some(p) = br_parent {
                    prune_empty_ancestors(dom, host, first, p);
                }
            }
            return Some(moved);
        }
    }
    if dom.contains(second, first).ok()?
        && second != host
        && flex_grid(second)
    {
        let mut cur = to.0;
        let mut moved = false;
        while cur != second {
            let next_up = dom.parent(cur).ok()?;
            if is_text(dom, cur) || !is_layout_block(page, dom, cur) {
                let mut sib = Some(cur);
                while let Some(n) = sib {
                    if is_layout_block(page, dom, n) || local(dom, n) == "br" { break; }
                    let next = dom.next_sibling(n).ok()?;
                    let old_p = dom.parent(n).ok()?;
                    dom.append_child(first, n).ok()?;
                    moved = true;
                    if let Some(p) = old_p {
                        prune_empty_ancestors(dom, host, second, p);
                    }
                    sib = next;
                }
            }
            let Some(p) = next_up else { break };
            if p == second || !dom.is_connected(p).unwrap_or(false) { break; }
            cur = p;
        }
        return moved.then_some(from);
    }
    if dom.contains(first, second).ok()?
        && first != host
        && flex_grid(first)
    {
        let dest = if is_text(dom, from.0) { dom.parent(from.0).ok()?? } else { from.0 };
        let before = if is_text(dom, from.0) { dom.next_sibling(from.0).ok()? } else { None };
        let kids: Vec<NodeId> = dom.children(second).ok()?.collect();
        for k in kids {
            dom.insert_before(dest, k, before).ok()?;
        }
        if let Ok(Some(p)) = dom.parent(second) {
            let _ = dom.remove_child(p, second);
            prune_empty_ancestors(dom, host, dest, p);
        }
        return Some(from);
    }
    if !dom.contains(second, first).ok()? && (first == host || dom.contains(first, second).ok()?) {
        let container = first;
        let mut top = second;
        while let Some(p) = dom.parent(top).ok()? {
            if p == container { break; }
            top = p;
        }
        if dom.parent(top).ok()? == Some(container) {
            let mut seam = from;
            let mut br_to_remove = None;
            if let Some(mut cur) = dom.prev_sibling(top).ok()? {
                loop {
                    if local(dom, cur) == "br" && editing_host(dom, cur) == Some(host) {
                        br_to_remove = Some(cur);
                        break;
                    }
                    if is_text(dom, cur) || is_layout_block(page, dom, cur) || !is_container(dom, cur) {
                        break;
                    }
                    let Some(last_child) = dom.last_child(cur).ok()? else { break };
                    cur = last_child;
                }
            }
            if let Some(br) = br_to_remove {
                let mut before_br = dom.prev_sibling(br).ok()?;
                let mut check = br;
                while before_br.is_none() {
                    let Some(p) = dom.parent(check).ok()? else { break };
                    if p == container || is_layout_block(page, dom, p) { break; }
                    before_br = dom.prev_sibling(p).ok()?;
                    check = p;
                }
                let br_parent = dom.parent(br).ok().flatten();
                if before_br.is_none_or(|n| is_layout_block(page, dom, n) || local(dom, n) == "br") {
                    dom.remove_node(br).ok()?;
                    if let Some(p) = br_parent {
                        prune_empty_ancestors(dom, host, container, p);
                    }
                    return Some(to);
                }
                if let (Ok(Some(mut bp)), Ok(mut bi)) = (dom.parent(br), dom.index_in_parent(br)) {
                    while bi == 0 && bp != container && !is_layout_block(page, dom, bp) {
                        let Ok(Some(gp)) = dom.parent(bp) else { break };
                        bi = dom.index_in_parent(bp).unwrap_or(0);
                        bp = gp;
                    }
                    seam = deep_backward(dom, (bp, bi));
                }
                dom.remove_node(br).ok()?;
                if let Some(p) = br_parent {
                    prune_empty_ancestors(dom, host, container, p);
                }
            }
            let second_parent = dom.parent(second).ok()?;
            remove_skipped_between(page, dom, host, host, from, to, false, true);
            if placeholder_block_in(page, dom, second) || dom.child_count(second).ok() == Some(0) {
                dom.remove_node(second).ok()?;
                if let Some(p) = second_parent {
                    prune_empty_ancestors(dom, host, container, p);
                }
                whitespace::after_join(page, dom, host, seam);
                return Some(seam);
            }
            let res = paragraph_join::join_first_line(page, dom, host, second, container, Some(top), seam);
            if !dom.is_connected(second).unwrap_or(false) {
                if let Some(p) = second_parent {
                    prune_empty_ancestors(dom, host, host, p);
                }
            } else if top != second && dom.is_connected(top).unwrap_or(false) && dom.child_count(top).ok() == Some(0) {
                let _ = dom.remove_node(top);
            }
            return res;
        }
    }
    if first == host || second == host || dom.contains(first, second).ok()? || dom.contains(second, first).ok()? {
        return None;
    }
    // A nested paragraph in the preceding list item remains a child of
    // that item; append the promoted text after it rather than inside it.
    if let Some(item) = dom.parent_element(first).ok()? {
        if matches!(local(dom, item).as_str(), "li" | "dt" | "dd")
            && matches!(local(dom, second).as_str(), "li" | "dt" | "dd")
            && dom.parent(item).ok()? == dom.parent(second).ok()?
            && item != host
        {
            first = item;
        }
    }
    if !is_layout_block(page, dom, first)
        || !is_layout_block(page, dom, second)
        || [first, second].into_iter().any(|n| editing_host(dom, n) != Some(host))
    {
        return None;
    }
    if placeholder_block_in(page, dom, first)
        && first != host
        && (dom.parent(first).ok()? == dom.parent(second).ok()?
            || (!matches!(local(dom, first).as_str(), "li" | "dt" | "dd" | "td" | "th")
                && !matches!(local(dom, second).as_str(), "li" | "dt" | "dd")
                && !dom.contains(first, second).unwrap_or(false)))
        && editable_edge(dom, (second, 0), true) == editable_edge(dom, to, true)
    {
        let first_parent = dom.parent(first).ok().flatten();
        dom.remove_node(first).ok()?;
        if let Some(p) = first_parent {
            prune_empty_ancestors(dom, host, second, p);
        }
        whitespace::after_join(page, dom, host, to);
        return Some(to);
    }
    remove_skipped_between(page, dom, host, host, from, to, false, true);
    let mut from = from;
    if is_text(dom, from.0) && from.1 < len(dom, from.0) && dom.contains(first, from.0).unwrap_or(false) {
        let _ = dom.replace_data(from.0, from.1, len(dom, from.0) - from.1, "");
        if len(dom, from.0) == 0 {
            if let Ok(Some(p)) = dom.parent(from.0) {
                let idx = dom.index_in_parent(from.0).unwrap_or(0);
                let _ = dom.remove_node(from.0);
                from = (p, idx);
            }
        }
    }
    if is_text(dom, to.0) && to.1 > 0 && dom.contains(second, to.0).unwrap_or(false) {
        let _ = dom.replace_data(to.0, 0, to.1, "");
        if len(dom, to.0) == 0 {
            let _ = dom.remove_node(to.0);
        }
    }
    // An empty following paragraph contributes no line content.
    if placeholder_block_in(page, dom, second) || dom.child_count(second).ok() == Some(0) {
        if let Ok(Some(ws)) = dom.next_sibling(first) {
            if is_text(dom, ws)
                && dom.next_sibling(ws).ok().flatten() == Some(second)
                && whitespace::collapses(page, dom, ws)
                && dom.char_data(ws).ok().is_some_and(|s| s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')))
            {
                let _ = dom.remove_node(ws);
            }
        }
        let second_parent = dom.parent(second).ok()?;
        if local(dom, first) == "li"
            && local(dom, second) == "li"
            && list_depth(dom, host, second) > list_depth(dom, host, first)
        {
            if let Some(list) = second_parent.filter(|&p| matches!(local(dom, p).as_str(), "ol" | "ul") && dom.child_count(p).ok() == Some(1)) {
                if let Some(gp) = dom.parent(list).ok().flatten() {
                    if local(dom, gp) == "li" {
                        let _ = dom.remove_child(gp, list);
                        if dom.child_count(gp).ok() == Some(0) {
                            return Some(placeholder_if_empty_in(Some(page), dom, gp).unwrap_or((gp, 0)));
                        }
                    } else if matches!(local(dom, gp).as_str(), "ol" | "ul") {
                        if let Ok(doc) = dom.node_document(gp) {
                            if let (Ok(new_li), Ok(br)) = (dom.create_element(doc, "li"), dom.create_element(doc, "br")) {
                                let _ = dom.append_child(new_li, br);
                                let _ = dom.insert_before(gp, new_li, Some(list));
                                let _ = dom.remove_child(gp, list);
                                return Some((new_li, 0));
                            }
                        }
                    }
                }
            }
        }
        dom.remove_node(second).ok()?;
        if let Some(p) = second_parent {
            prune_empty_ancestors(dom, host, first, p);
        }
        if !is_text(dom, from.0) && from.1 > 0 && from.1 == len(dom, from.0) {
            if let Ok(Some(last)) = dom.child_at(from.0, from.1 - 1) {
                if local(dom, last) == "br"
                    && editing_host(dom, last) == Some(host)
                    && dom
                        .prev_sibling(last)
                        .ok()
                        .flatten()
                        .is_some_and(|prev| local(dom, prev) != "br")
                {
                    let _ = dom.remove_node(last);
                    from = deep_backward(dom, (from.0, from.1 - 1));
                } else if local(dom, last) == "br" && editing_host(dom, last) == Some(host) {
                    from = deep_backward(dom, (from.0, from.1 - 1));
                }
            }
        } else {
            let tail = dom.last_child(first).ok().flatten();
            let (ws_tail, br) = match tail {
                Some(n) if is_text(dom, n)
                    && whitespace::collapses(page, dom, n)
                    && dom.char_data(n).ok().is_some_and(|s| s.bytes().all(|b| b.is_ascii_whitespace()))
                    && page.layout().text_rect(dom, n).is_none_or(|r| r.width == 0.0) =>
                {
                    (Some(n), dom.prev_sibling(n).ok().flatten())
                }
                other => (None, other),
            };
            if let Some(br) = br.filter(|&b| {
                local(dom, b) == "br"
                    && editing_host(dom, b) == Some(host)
                    && dom.prev_sibling(b).ok().flatten().is_some()
            }) {
                let br_pos = dom.parent(br).ok().flatten().zip(dom.index_in_parent(br).ok());
                if let Some((parent, idx)) = br_pos {
                    let at_tail = ws_tail == Some(from.0)
                        || crate::range::compare_boundary_points_dom(dom, from, (parent, idx)) >= 0
                        || (is_text(dom, from.0)
                            && from.1 == len(dom, from.0)
                            && next_in_block(dom, host, from.0) == Some(br));
                    if at_tail {
                        if let Some(ws) = ws_tail {
                            let _ = dom.remove_node(ws);
                        }
                        let _ = dom.remove_node(br);
                        from = deep_backward(dom, (parent, idx));
                    }
                }
            }
        }
        whitespace::after_join(page, dom, host, from);
        return Some(from);
    }
    let last = dom
        .descendants(first)
        .ok()?
        .filter(|&n| {
            n != first
                && target_range::rendered(page, dom, n)
                && (is_text(dom, n) && len(dom, n) > 0
                    || dom.node_type(n).ok() == Some(NodeType::Element) && !is_container(dom, n))
        })
        .last();
    let trailing = last.filter(|&n| {
        local(dom, n) == "br"
            && editing_host(dom, n) == Some(host)
            && (placeholder_block_in(page, dom, first)
                || dom
                    .parent(n)
                    .ok()
                    .flatten()
                    .zip(dom.index_in_parent(n).ok())
                    .is_some_and(|(parent, idx)| {
                        crate::range::compare_boundary_points_dom(dom, from, (parent, idx)) <= 0
                            || ((local(dom, first) != "li" || local(dom, second) != "li")
                                && crate::range::compare_boundary_points_dom(dom, from, (parent, idx + 1)) == 0)
                    }))
    });
    if let Some(br) = trailing {
        if let (Ok(Some(parent)), Ok(idx)) = (dom.parent(br), dom.index_in_parent(br)) {
            if from == (parent, idx) || from == (parent, idx + 1) {
                from = deep_backward(dom, (parent, idx));
            }
        }
    }
    let has_later_line = block_has_later_line(page, dom, second);
    // Joining sibling items of the same list retains their contents and
    // internal line breaks under one item (and one list marker).
    let same_list = dom.parent_element(first).ok()?.is_some_and(|parent| {
        dom.parent_element(second).ok().flatten() == Some(parent)
            && [first, second, parent].iter().all(|&n| dom.element(n).is_ok_and(|el| el.is_html()))
            && match local(dom, parent).as_str() {
                "ol" | "ul" | "menu" => [first, second].iter().all(|&n| local(dom, n) == "li"),
                "dl" => [first, second].iter().all(|&n| matches!(local(dom, n).as_str(), "dt" | "dd")),
                _ => false,
            }
    });
    if has_later_line && !same_list {
        let _ = paragraph_join::push_down_merged_block_styles(page, dom, host, first, second, to);
        paragraph_join::join_first_line(page, dom, host, second, first, None, from)?;
    } else {
        let _ = paragraph_join::push_down_merged_block_styles(page, dom, host, first, second, to);
        // A single complete paragraph can move its existing nodes, keeping
        // their identities, attributes and formatting elements. Stop before any
        // unrendered element (e.g. `visibility: hidden` form control) so it
        // remains in `second` (Chromium).
        let mut stopped_hidden = false;
        let mut to_move = Vec::new();
        let mut child = dom.first_child(second).ok()?;
        while let Some(c) = child {
            if dom.node_type(c).ok() == Some(NodeType::Element) && !target_range::rendered(page, dom, c) {
                stopped_hidden = true;
                break;
            }
            to_move.push(c);
            child = dom.next_sibling(c).ok()?;
        }
        let preserve_styles = !to_move.is_empty()
            && !matches!(local(dom, first).as_str(), "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
            && !matches!(local(dom, second).as_str(), "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        let saved = if preserve_styles {
            paragraph_join::snapshot_styles(page, dom, &to_move)
        } else {
            Vec::new()
        };
        for c in to_move {
            dom.append_child(first, c).ok()?;
        }
        paragraph_join::apply_preserved_styles(page, dom, saved);
        if dom.child_count(second).ok() == Some(0) {
            if let Ok(Some(ws)) = dom.next_sibling(first) {
                if is_text(dom, ws)
                    && dom.next_sibling(ws).ok().flatten() == Some(second)
                    && dom.char_data(ws).ok().is_some_and(|s| s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')))
                {
                    let _ = dom.remove_node(ws);
                }
            }
            let second_parent = dom.parent(second).ok()?;
            dom.remove_node(second).ok()?;
            if let Some(p) = second_parent {
                prune_empty_ancestors(dom, host, first, p);
            }
        } else if stopped_hidden {
            if let Ok(Some(ws)) = dom.next_sibling(first) {
                if is_text(dom, ws)
                    && dom.next_sibling(ws).ok().flatten() == Some(second)
                    && dom.char_data(ws).ok().is_some_and(|s| s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')))
                {
                    let _ = dom.remove_node(ws);
                }
            }
        }
    }
    if let Some(br) = trailing {
        dom.remove_node(br).ok()?;
    }
    let seam =
        if dom.contains(first, from.0).ok()? && from.1 <= len(dom, from.0) { from } else { (first, len(dom, first)) };
    whitespace::after_join(page, dom, host, seam);
    Some(placeholder_if_empty_in(Some(page), dom, first).unwrap_or(seam))
}

/// Plaintext-only editability is inherited from the node's editing host:
/// nested `contenteditable` values without an intervening `contenteditable="false"`
/// keep the outer host's mode.
pub(crate) fn plaintext_root(dom: &Dom, node: NodeId) -> Option<NodeId> {
    let host = editing_host(dom, node)?;
    dom.get_attribute(host, "contenteditable")
        .ok()
        .flatten()
        .is_some_and(|v| v.eq_ignore_ascii_case("plaintext-only"))
        .then_some(host)
}

pub(crate) fn plaintext_at(dom: &Dom, node: NodeId) -> bool {
    plaintext_root(dom, node).is_some()
}

/// The unmodified Enter key inserts a line break in a plaintext editor.
pub(crate) fn enter(page: &Rc<PageDom>, host: NodeId) {
    let (start, _) = host_range(page, host);
    let plain = {
        let dom = page.dom.borrow();
        dom.get_attribute(host, "contenteditable").ok().flatten().is_some_and(|v| v.eq_ignore_ascii_case("plaintext-only"))
            && plaintext_at(&dom, start.0)
    };
    if plain {
        insert_line_break(page, host);
    } else {
        insert_paragraph(page, host);
    }
}

/// A range ending inside a formatting wrapper can include all its text,
/// even when neither DOM boundary is outside the wrapper.
fn selected_inline_wrapper(dom: &Dom, block: NodeId, leaf: NodeId, start: Point, end: Point) -> Option<NodeId> {
    if !is_text(dom, leaf) { return None; }
    let mut node = leaf;
    let mut wrapper = None;
    while let Some(el) = dom.parent_element(node).ok()? {
        if el == block || !dom.element(el).ok()?.is_html()
            || !(matches!(
                local(dom, el).as_str(),
                "span" | "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "sub" | "sup" | "font"
            ) || (local(dom, el) == "a" && dom.has_attribute(el, "href").unwrap_or(false)))
        { break; }
        let first = deep_forward(dom, (el, 0));
        let last = deep_backward(dom, (el, len(dom, el)));
        if crate::range::compare_boundary_points_dom(dom, start, first) > 0
            || crate::range::compare_boundary_points_dom(dom, last, end) > 0 { break; }
        wrapper = Some(el);
        node = el;
    }
    wrapper
}

fn delete_for_paragraph(page: &PageDom, dom: &mut Dom, host: NodeId, start: Point, end: Point) -> Point {
    let first = deep_forward(dom, start);
    let last = deep_backward(dom, end);
    let block = layout_block_of(page, dom, first.0, host);
    let mut wrappers = Vec::new();
    if let Some((leaf, wrapper)) = selected_style_target(page, dom, host, start, end) {
        crate::edit_commands::inline_value::retain_replacement_style(page, dom, (start, end), leaf, wrapper);
        wrappers.push(wrapper);
    }
    if layout_block_of(page, dom, last.0, host) == block {
        if let Some(right) = selected_inline_wrapper(dom, block, last.0, first, last) {
            wrappers.push(right);
        }
    }
    if start.0 == end.0 && !is_text(dom, start.0) && end.1 == start.1 + 1 {
        if let Ok(Some(table)) = dom.child_at(start.0, start.1) {
            if local(dom, table) == "table" && dom.element(table).is_ok_and(|e| e.is_html()) && is_editable(dom, table) {
                let _ = dom.remove_child(start.0, table);
                return placeholder_if_empty_in(Some(page), dom, start.0).unwrap_or(start);
            }
        }
    }
    let mut caret = delete_range_in(page, dom, host, start, end, true);
    if !plaintext_at(dom, host) {
        for wrapper in wrappers {
            if !dom.is_connected(wrapper).unwrap_or(false) { continue; }
            // Preserve any surviving child, including an atomic or locked node.
            let empty = dom.descendants(wrapper).is_ok_and(|mut nodes| nodes.all(|n| {
                if is_text(dom, n) { len(dom, n) == 0 }
                else { matches!(local(dom, n).as_str(), "span" | "b" | "strong" | "i" | "em") && editing_host(dom, n) == Some(host) }
            }));
            if !empty { continue; }
            if dom.contains(wrapper, caret.0).unwrap_or(false) {
                let Ok(Some(parent)) = dom.parent(wrapper) else { continue };
                caret = (parent, dom.index_in_parent(wrapper).unwrap_or(0));
            }
            let _ = dom.remove_node(wrapper);
        }
    }
    caret
}

fn insert_empty_paragraph(dom: &mut Dom, host: NodeId, caret: Point) -> Option<Point> {
    let doc = dom.node_document(host).ok()?;
    let sep = dom.document_data(doc).ok()?.default_paragraph_separator;
    let p = dom.create_element(doc, sep).ok()?;
    let br = dom.create_element(doc, "br").ok()?;
    dom.append_child(p, br).ok()?;
    let before = dom.child_at(caret.0, caret.1).ok().flatten();
    dom.insert_before(caret.0, p, before).ok()?;
    Some((p, 0))
}

fn is_displayed_in_block(page: &PageDom, dom: &Dom, block: NodeId, node: NodeId) -> bool {
    let layout = page.layout();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if dom.node_type(n).ok() == Some(NodeType::Element)
            && layout.computed_style_value(dom, n, "display") == "none"
        {
            return false;
        }
        if n == block {
            break;
        }
        cur = dom.parent(n).ok().flatten();
    }
    true
}

fn ensure_invisible_block_break(page: &PageDom, dom: &mut Dom, block: NodeId) {
    if !is_block(dom, block) {
        return;
    }
    let has_visible = dom.descendants(block).ok().is_some_and(|mut nodes| {
        nodes.any(|d| {
            d != block
                && is_displayed_in_block(page, dom, block, d)
                && ((is_text(dom, d) && len(dom, d) > 0)
                    || (dom.node_type(d).ok() == Some(NodeType::Element)
                        && (!is_container(dom, d) || html_select(dom, d) || editable_attr(dom, d) == Some(false))))
        })
    });
    if has_visible || dom.last_child(block).ok().flatten().is_some_and(|c| local(dom, c) == "br") {
        return;
    }
    if let Ok(doc) = dom.node_document(block) {
        if let Ok(br) = dom.create_element(doc, "br") {
            let _ = dom.append_child(block, br);
        }
    }
}

/// Enter: splits the caret's block (insertParagraph).
pub fn insert_paragraph(page: &Rc<PageDom>, host: NodeId) {
    let (start, end) = host_range(page, host);
    edit(page, host, "insertParagraph", None, |page| {
        let caret = {
            let mut dom = page.dom.borrow_mut();
            let caret = if start != end { delete_for_paragraph(page, &mut dom, host, start, end) } else { start };
            if start != end
                && start.0 == end.0
                && matches!(local(&dom, start.0).as_str(), "tbody" | "thead" | "tfoot" | "table")
            {
                start
            } else if start != end && caret.0 == host && !cannot_contain_paragraph(&dom, host) && {
                let boundary = |n: Option<NodeId>| n.is_none_or(|c| is_block(&dom, c) || matches!(local(&dom, c).as_str(), "table" | "xmp"));
                let prev = caret.1.checked_sub(1).and_then(|i| dom.child_at(host, i).ok().flatten());
                let next = dom.child_at(host, caret.1).ok().flatten();
                boundary(prev) && boundary(next)
            } {
                if let Some(p) = insert_empty_paragraph(&mut dom, host, caret) { p } else { split_block(page, &mut dom, host, caret) }
            } else {
                split_block(page, &mut dom, host, caret)
            }
        };
        crate::edit_commands::inline_value::set_break_caret(page, (start, end), caret);
    });
}

/// Whether `node` is in (or is) an HTML element whose content is text only (raw text and
/// escapable raw text elements, `<textarea>`): a line break there is a linefeed, not a `<br>`.
fn in_text_only_element(dom: &Dom, node: NodeId) -> bool {
    let el = match dom.node_type(node).ok() {
        Some(NodeType::Element) => Some(node),
        _ => dom.parent_element(node).ok().flatten(),
    };
    el.and_then(|el| dom.element(el).ok().filter(|e| e.is_html()).map(|e| e.local_name().clone())).is_some_and(|name| {
        matches!(&*name, "script" | "style" | "title" | "textarea" | "xmp" | "iframe" | "noembed" | "noframes")
    })
}

fn html_select(dom: &Dom, node: NodeId) -> bool {
    dom.element(node).is_ok_and(|el| el.is_html() && el.local_name() == &markup5ever::local_name!("select"))
}

/// A select is an atomic box in its containing editor. Option contents
/// have no editable paragraph position. A point directly on the select
/// maps to its outside edge; an internal option point falls back to the
/// start of its enclosing paragraph.
fn paragraph_point(dom: &Dom, host: NodeId, caret: Point) -> Option<Point> {
    let select_ancestor = |mut node| loop {
        if html_select(dom, node) { return Some(node); }
        if node == host { return None; }
        node = dom.parent(node).ok()??;
    };
    if let Some(select) = select_ancestor(caret.0) {
        if select == host { return None; }
        if caret.0 == select {
            return Some((dom.parent(select).ok()??, dom.index_in_parent(select).ok()? + u32::from(caret.1 != 0)));
        }
        return Some((block_of(dom, select, host), 0));
    }
    if !is_text(dom, caret.0)
        && dom.child_at(caret.0, caret.1).ok().flatten().is_some_and(|c| local(dom, c) == "br")
    {
        return Some(caret);
    }
    let point = insertion_point(dom, caret);
    if point != caret && select_ancestor(point.0).is_some() { Some(caret) } else { Some(point) }
}

/// These hosts must keep the edit inside themselves without creating a
/// child paragraph. Existing block descendants can still split normally.
fn cannot_contain_paragraph(dom: &Dom, host: NodeId) -> bool {
    let tag = local(dom, host);
    (!is_block(dom, host) && tag != "body")
        || matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "dt")
}

/// Split any block-display container inside an editing host (including a
/// block-styled `<span>` inside a phrasing host).
fn paragraph_for_split(page: &PageDom, dom: &Dom, host: NodeId, node: NodeId, constrained: bool) -> NodeId {
    let layout = page.layout();
    let mut el = if is_text(dom, node) { dom.parent_element(node).ok().flatten() } else { Some(node) };
    while let Some(n) = el {
        if n == host { break; }
        let semantic_block = is_block(dom, n);
        if !constrained && semantic_block {
            return n;
        }
        if is_container(dom, n)
            && !matches!(local(dom, n).as_str(), "button" | "select" | "textarea" | "object")
        {
            let display = layout.computed_style_value(dom, n, "display");
            if display == "block" || (semantic_block && display != "contents" && display != "inline" && !display.starts_with("inline-")) {
                return n;
            }
        }
        el = dom.parent_element(n).ok().flatten();
    }
    host
}

/// At a paragraph edge, a BR inside the inline formatting
/// keeps the empty line's typing style even after the selection moves away.
fn formatted_split_edge(dom: &Dom, block: NodeId, point: Point) -> Option<bool> {
    formatted_split_edge_before(dom, block, point, None)
}

fn formatted_split_edge_before(dom: &Dom, block: NodeId, point: Point, padding_break: Option<NodeId>) -> Option<bool> {
    let (mut node, offset) = point;
    if !is_text(dom, node) || len(dom, node) == 0 { return None; }
    let trailing = offset == len(dom, node);
    if (!trailing && offset != 0) || dom.parent(node).ok()? == Some(block) { return None; }
    let text_node = node;
    let mut seen_non_anchor = false;
    let mut seen_anchor = false;
    loop {
        let neighbor = if trailing { dom.next_sibling(node) } else { dom.prev_sibling(node) };
        if neighbor.ok()?.is_some_and(|sibling| !trailing || Some(sibling) != padding_break) { return None; }
        node = dom.parent_element(node).ok()??;
        if node == block {
            if seen_anchor {
                if !seen_non_anchor {
                    return None;
                }
                if trailing && dom.char_data(text_node).ok().is_some_and(|s| s.ends_with('\u{00a0}')) {
                    return None;
                }
            }
            return Some(trailing);
        }
        if !dom.element(node).ok()?.is_html() {
            return None;
        }
        let name = local(dom, node);
        if name == "a" {
            // An outer `<a>` around formatting (e.g. `<a href=foo><b>foo[]</b></a>`)
            // does not carry formatting into the new empty paragraph.
            if seen_non_anchor {
                return None;
            }
            seen_anchor = true;
        } else if matches!(name.as_str(),
            "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "sub" | "sup" | "font")
            || (name == "span" && !dom.attributes(node).is_ok_and(|a| a.is_empty()))
        {
            seen_non_anchor = true;
        } else {
            return None;
        }
    }
}

/// Enter on the placeholder of an empty list item exits one list level.
fn exit_empty_list_item(page: &PageDom, dom: &mut Dom, host: NodeId, item: NodeId) -> Option<Point> {
    let item_tag = local(dom, item);
    if !dom.element(item).is_ok_and(|el| el.is_html())
        || !matches!(item_tag.as_str(), "li" | "dt" | "dd")
        || item == host
        || editing_host(dom, item) != Some(host)
    {
        return None;
    }
    match dom.child_count(item).ok()? {
        0 => {}
        1 if dom.first_child(item).ok()?.is_some_and(|child| local(dom, child) == "br" && editing_host(dom, child) == Some(host)) => {}
        _ => return None,
    }
    let list = dom.parent_element(item).ok()??;
    let list_element = |dom: &Dom, n| dom.element(n).is_ok_and(|el| el.is_html() && matches!(&**el.local_name(), "ol" | "ul"));
    let is_dl = item_tag != "li" && dom.element(list).is_ok_and(|el| el.is_html() && &**el.local_name() == "dl");
    if list == host || editable_attr(dom, list) == Some(true) || (!is_dl && (item_tag != "li" || !list_element(dom, list))) { return None; }
    let parent = dom.parent_element(list).ok()??;
    let nested_item = !is_dl && local(dom, parent) == "li";
    let nested_dl = is_dl && matches!(local(dom, parent).as_str(), "dt" | "dd");
    let destination = if nested_item || nested_dl {
        let outer = dom.parent_element(parent).ok()??;
        let outer_ok = if nested_dl {
            dom.element(outer).is_ok_and(|el| el.is_html() && &**el.local_name() == "dl")
        } else {
            list_element(dom, outer)
        };
        if parent == host || !outer_ok || dom.next_sibling(list).ok()?.is_some() { return None; }
        outer
    } else {
        parent
    };
    if editing_host(dom, destination) != Some(host) { return None; }
    let doc = dom.node_document(item).ok()?;
    let tag = if nested_dl {
        item_tag.as_str()
    } else if !is_dl && list_element(dom, destination) {
        "li"
    } else {
        dom.document_data(doc).ok()?.default_paragraph_separator
    };
    let paragraph = dom.create_element(doc, tag).ok()?;
    let br = dom.create_element(doc, "br").ok()?;
    dom.append_child(paragraph, br).ok()?;

    // Preserve both runs of neighboring items. split_edge keeps the
    // original list and its ID on the left and moves the existing children.
    if nested_item {
        let next = dom.next_sibling(parent).ok()?;
        dom.insert_before(destination, list, next).ok()?;
    }
    // Source indentation between list items is not a separate list run.
    // Keep that text in the original list when a run survives.
    let has_content = |forward| -> Option<bool> {
        let mut node = item;
        loop {
            let sibling = if forward { dom.next_sibling(node) } else { dom.prev_sibling(node) }.ok()?;
            let Some(next) = sibling else { return Some(false) };
            if !dom.char_data(next).is_ok_and(|s| is_text(dom, next)
                && s.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c'))) {
                return Some(true);
            }
            if !matches!(page.layout().computed_style_value(dom, list, "white-space-collapse").as_str(), "collapse") {
                return Some(true);
            }
            node = next;
        }
    };
    let preceding = has_content(false)?;
    let following = has_content(true)?;
    if nested_dl {
        if preceding && following {
            crate::edit_commands::alignment::split_edge(dom, parent, item, true, &mut [])?;
        }
        let after_parent = dom.next_sibling(parent).ok()?;
        if !preceding && following {
            let right_parent = clone_split_shell(dom, parent)?;
            dom.append_child(right_parent, list).ok()?;
            dom.insert_before(destination, paragraph, after_parent).ok()?;
            dom.insert_before(destination, right_parent, after_parent).ok()?;
        } else if preceding && following {
            let right_list = dom.next_sibling(list).ok()??;
            let right_parent = clone_split_shell(dom, parent)?;
            dom.append_child(right_parent, right_list).ok()?;
            dom.insert_before(destination, paragraph, after_parent).ok()?;
            dom.insert_before(destination, right_parent, after_parent).ok()?;
        } else {
            dom.insert_before(destination, paragraph, after_parent).ok()?;
        }
        dom.remove_node(item).ok()?;
        if !preceding && !following { dom.remove_node(list).ok()?; }
        return Some((paragraph, 0));
    }
    if preceding && following {
        crate::edit_commands::alignment::split_edge(dom, destination, item, true, &mut [])?;
    }
    let before = if preceding { dom.next_sibling(list).ok()? } else { Some(list) };
    dom.insert_before(destination, paragraph, before).ok()?;
    dom.remove_node(item).ok()?;
    if !preceding && !following { dom.remove_node(list).ok()?; }
    Some((paragraph, 0))
}

/// At the end of a heading, keep a terminal padding break with the heading
/// and start the next line in the editor's default paragraph separator.
fn heading_end(dom: &Dom, block: NodeId, caret: Point) -> Option<Point> {
    let (node, offset) = caret;
    let next = if is_text(dom, node) {
        if offset != len(dom, node) { return None; }
        None
    } else {
        dom.child_at(node, offset).ok()?
    };
    let mut current = node;
    let mut following = next;
    while following.is_none() && current != block {
        following = dom.next_sibling(current).ok()?;
        current = dom.parent_element(current).ok()??;
    }
    match following {
        None => Some(caret),
        Some(br) if local(dom, br) == "br" && next_in_block(dom, block, br).is_none() => {
            Some((dom.parent_element(br).ok()??, dom.index_in_parent(br).ok()? + 1))
        }
        _ => None,
    }
}

/// Split the containing list item when its direct paragraph is edited.
fn list_item_for_paragraph(dom: &Dom, host: NodeId, block: NodeId) -> Option<(NodeId, NodeId)> {
    let item = dom.parent_element(block).ok()??;
    if item == host { return None; }
    let list = dom.parent_element(item).ok()??;
    let item_element = dom.element(item).ok()?;
    let list_element = dom.element(list).ok()?;
    let valid_pair = matches!((&**item_element.local_name(), &**list_element.local_name()),
        ("li", "ol" | "ul") | ("dt" | "dd", "dl"));
    (item_element.is_html() && list_element.is_html() && valid_pair && editing_host(dom, list) == Some(host))
        .then_some((item, list))
}

fn clone_split_shell(dom: &mut Dom, source: NodeId) -> Option<NodeId> {
    let clone = dom.clone_node(source, false, None).ok()?;
    dom.remove_attribute(clone, "id").ok()?;
    Some(clone)
}

/// Keep earlier BR-delimited lines directly in the editing host. Only the
/// suffix starting at the caret belongs to the new paragraph.
fn split_after_host_break(page: &PageDom, dom: &mut Dom, host: NodeId, caret: Point) -> Option<Point> {
    let (text, offset) = caret;
    if !is_text(dom, text) || dom.parent_element(text).ok()? != Some(host) { return None; }
    let previous = dom.prev_sibling(text).ok()??;
    if local(dom, previous) != "br" || editing_host(dom, previous) != Some(host)
        || !target_range::rendered(page, dom, previous) { return None; }

    let doc = dom.node_document(host).ok()?;
    let tag = dom.document_data(doc).ok()?.default_paragraph_separator;
    let paragraph = dom.create_element(doc, tag).ok()?;
    let following = dom.next_sibling(text).ok()?;
    let first = if offset == 0 {
        Some(text)
    } else if offset < len(dom, text) {
        // The original text moves to the new line with the caret.
        let prefix = dom.substring_data(text, 0, offset).ok()?;
        let left = dom.create_text(doc, &prefix).ok()?;
        dom.insert_before(host, left, Some(text)).ok()?;
        dom.replace_data(text, 0, offset, "").ok()?;
        Some(text)
    } else if following.is_some_and(|n| local(dom, n) == "br" && dom.next_sibling(n).ok() == Some(None)) {
        None
    } else {
        following
    };
    dom.insert_before(host, paragraph, first).ok()?;
    if offset == 0 {
        let br = dom.create_element(doc, "br").ok()?;
        dom.insert_before(host, br, Some(paragraph)).ok()?;
    }
    let mut next = first;
    while let Some(child) = next {
        if is_block(dom, child) { break; }
        next = dom.next_sibling(child).ok()?;
        dom.append_child(paragraph, child).ok()?;
    }
    let child = dom.first_child(paragraph).ok()?;
    if child.is_none_or(|n| editing_host(dom, n) != Some(host)) {
        let br = dom.create_element(doc, "br").ok()?;
        dom.insert_before(paragraph, br, child).ok()?;
        return Some((paragraph, 0));
    }
    Some(initial_caret(page, dom, paragraph).unwrap_or((paragraph, 0)))
}

fn is_empty_item_in_editable_list(dom: &Dom, host: NodeId, item: NodeId) -> bool {
    let item_tag = local(dom, item);
    if !dom.element(item).is_ok_and(|el| el.is_html())
        || !matches!(item_tag.as_str(), "li" | "dt" | "dd")
        || item == host
        || editing_host(dom, item) != Some(host)
    {
        return false;
    }
    let empty = match dom.child_count(item).ok() {
        Some(0) => true,
        Some(1) => dom.first_child(item).ok().flatten().is_some_and(|child| local(dom, child) == "br" && editing_host(dom, child) == Some(host)),
        _ => false,
    };
    if !empty {
        return false;
    }
    let Some(list) = dom.parent_element(item).ok().flatten() else { return false };
    let is_list = if item_tag == "li" {
        dom.element(list).is_ok_and(|el| el.is_html() && matches!(&**el.local_name(), "ol" | "ul"))
    } else {
        dom.element(list).is_ok_and(|el| el.is_html() && &**el.local_name() == "dl")
    };
    is_list && (list == host || editable_attr(dom, list) == Some(true))
}

fn split_block(page: &PageDom, dom: &mut Dom, host: NodeId, caret: Point) -> Point {
    // A DOM caret inside an inline void has no child insertion position.
    // Split at the rendered object's edge so it travels with the right line.
    if let Some(point) = exit_empty_list_item(page, dom, host, caret.0) { return point; }
    if is_empty_item_in_editable_list(dom, host, caret.0) {
        return placeholder_if_empty_in(Some(page), dom, caret.0).unwrap_or(caret);
    }
    let void = caret.0;
    let kind = dom.element(void).ok().filter(|el| el.is_html() && pyro_dom::serialize::is_void(el.local_name()))
        .map(|el| el.local_name().to_string());
    let mut terminal_break = false;
    let mut following_text = None;
    let point = kind.as_deref().and_then(|kind| {
        if void == host || !target_range::rendered(page, dom, void) { return None; }
        let parent = dom.parent_element(void).ok()??;
        let index = dom.index_in_parent(void).ok()?;
        match kind {
            "hr" | "img" | "input" => Some((parent, index)),
            "wbr" | "embed" => {
                let next = dom.next_sibling(void).ok()?;
                if let Some(text) = next.filter(|&n| is_text(dom, n) && len(dom, n) != 0) {
                    following_text = Some(text);
                } else if next.is_none() {
                    terminal_break = true;
                }
                Some((parent, index))
            }
            "br" => {
                let next = dom.next_sibling(void).ok()?;
                if next.is_some_and(|n| is_text(dom, n) && len(dom, n) != 0) {
                    Some((parent, index))
                } else if next.is_none() {
                    terminal_break = true;
                    Some((parent, index + 1))
                } else { None }
            }
            _ => None,
        }
    });
    let point = point.or_else(|| {
        let name = local(dom, void);
        if name == "iframe" && void != host && target_range::rendered(page, dom, void) {
            let parent = dom.parent_element(void).ok()??;
            let index = dom.index_in_parent(void).ok()?;
            return Some((parent, index));
        }
        if matches!(name.as_str(), "table" | "thead" | "tbody" | "tfoot" | "tr" | "colgroup" | "col") {
            let mut cur = void;
            while cur != host {
                if local(dom, cur) == "table" && dom.element(cur).is_ok_and(|e| e.is_html()) {
                    let parent = dom.parent_element(cur).ok()??;
                    let index = dom.index_in_parent(cur).ok()?;
                    return Some((parent, index));
                }
                cur = dom.parent_element(cur).ok()??;
            }
        }
        None
    });
    let Some(caret) = point.or_else(|| paragraph_point(dom, host, caret)) else { return caret };

    // Content that is text only (a `<title>`, `<script>`, or `<style>` in a
    // designMode/html-editable document) gets a linefeed (two at the end of a
    // preformatted text-only element so the final empty line is visible).
    if in_text_only_element(dom, caret.0)
        && local(dom, caret.0) != "xmp"
        && !dom.parent_element(caret.0).ok().flatten().is_some_and(|p| local(dom, p) == "xmp")
        && (local(dom, host) == "html" || in_text_only_element(dom, host))
    {
        let at_end = if !is_text(dom, caret.0) {
            caret.1 == len(dom, caret.0)
        } else {
            caret.1 == len(dom, caret.0) && dom.next_sibling(caret.0).ok().flatten().is_none()
        };
        if at_end && crate::edit_commands::newlines_significant_in(page, dom, caret.0) {
            let after = insert_at(dom, caret, "\n\n");
            return (after.0, after.1.saturating_sub(1));
        }
        return insert_at(dom, caret, "\n");
    }
    let Ok(doc) = dom.node_document(host) else {
        return caret;
    };
    // Address, preformatted, and non-splittable elements continue with a line break.
    let mut ancestor = Some(caret.0);
    while let Some(node) = ancestor {
        if matches!(local(dom, node).as_str(), "address" | "listing" | "pre" | "button" | "caption" | "legend") {
            return line_break_at(dom, host, caret, true);
        }
        if node == host || is_block(dom, node) { break; }
        ancestor = dom.parent(node).ok().flatten();
    }
    let constrained = cannot_contain_paragraph(dom, host);
    let mut block = paragraph_for_split(page, dom, host, caret.0, constrained);
    let mut caret = caret;
    let display = page.layout().computed_style_value(dom, block, "display");
    let inline_box = display == "inline" || display.starts_with("inline-");
    let anonymous = block == host;
    let wrap_container = anonymous
        || (!inline_box
            && matches!(local(dom, block).as_str(), "td" | "th" | "blockquote" | "caption")
            && dom.element(block).is_ok_and(|el| el.is_html()));
    if wrap_container {
        if anonymous && (inline_box || constrained) {
            return if crate::edit_commands::newlines_significant_in(page, dom, caret.0) {
                preserved_break_at(page, dom, host, caret)
            } else {
                line_break_at(dom, host, caret, true)
            };
        }
        if anonymous {
            if let Some(point) = split_after_host_break(page, dom, host, caret) { return point; }
        }
        // Make the anonymous paragraph containing the caret explicit before
        // splitting it. Neighbouring block elements remain outside it.
        let container = block;
        let separator = dom.document_data(doc).map(|d| d.default_paragraph_separator).unwrap_or("div");
        let Ok(wrapper) = dom.create_element(doc, separator) else {
            return caret;
        };
        let mut child = caret.0;
        while child != container && dom.parent(child).ok().flatten() != Some(container) {
            let Ok(Some(parent)) = dom.parent(child) else {
                return caret;
            };
            child = parent;
        }
        let children = dom.children(container).map(|c| c.collect::<Vec<_>>()).unwrap_or_default();
        let at = if child == container {
            caret.1 as usize
        } else {
            let Ok(idx) = dom.index_in_parent(child) else {
                return caret;
            };
            idx as usize
        };
        let is_container_boundary = |c: NodeId| is_layout_block(page, dom, c) || matches!(local(dom, c).as_str(), "table" | "xmp");
        let mut begin = at.min(children.len());
        while begin > 0 && !is_container_boundary(children[begin - 1]) {
            begin -= 1;
        }
        let mut end = at.min(children.len());
        while end < children.len() && !is_container_boundary(children[end]) {
            end += 1;
        }
        let is_collapsible_ws = |n: NodeId| {
            is_text(dom, n)
                && whitespace::collapses(page, dom, n)
                && dom.char_data(n).is_ok_and(|s| s.bytes().all(|b| b.is_ascii_whitespace()))
        };
        if container == host {
            while begin < at && end > begin + 1 && is_collapsible_ws(children[begin]) {
                begin += 1;
            }
            while end > at && end > begin + 1 && is_collapsible_ws(children[end - 1]) {
                end -= 1;
            }
        }
        if dom.insert_before(container, wrapper, children.get(begin).copied()).is_err() {
            return caret;
        }
        for &node in &children[begin..end] {
            let _ = dom.append_child(wrapper, node);
        }
        if child == container {
            caret = (wrapper, (at - begin) as u32);
        }
        block = wrapper;
    }
    let tag = local(dom, block);
    let list_item = if matches!(tag.as_str(), "p" | "div") && display == "block"
        && is_text(dom, caret.0) && len(dom, caret.0) > 0
    {
        list_item_for_paragraph(dom, host, block)
    } else { None };
    if let Some((item, list)) = list_item {
        if caret == deep_forward(dom, (block, 0)) {
            // At the beginning, insert the empty item before the original.
            // The original paragraph, caret and surrounding siblings stay put.
            let Some(left_item) = clone_split_shell(dom, item) else { return caret };
            if let Ok(Some(id)) = dom.get_attribute(item, "id").map(|v| v.map(|s| s.to_owned())) {
                let _ = dom.set_attribute(left_item, "id", &id);
                let _ = dom.remove_attribute(item, "id");
            }
            let Some(left_block) = clone_split_shell(dom, block) else { return caret };
            if let Ok(Some(id)) = dom.get_attribute(block, "id").map(|v| v.map(|s| s.to_owned())) {
                let _ = dom.set_attribute(left_block, "id", &id);
                let _ = dom.remove_attribute(block, "id");
            }
            let Ok(br) = dom.create_element(doc, "br") else { return caret };
            let mut content = br;
            if formatted_split_edge(dom, block, caret) == Some(false) {
                let mut ancestor = dom.parent_element(caret.0).ok().flatten();
                while let Some(el) = ancestor.filter(|&el| el != block) {
                    let Some(shell) = clone_split_shell(dom, el) else { return caret };
                    if dom.append_child(shell, content).is_err() { return caret; }
                    content = shell;
                    ancestor = dom.parent_element(el).ok().flatten();
                }
            }
            let _ = dom.append_child(left_block, content);
            let _ = dom.append_child(left_item, left_block);
            let _ = dom.insert_before(list, left_item, Some(item));
            return caret;
        }
    }
    let mut leading_space_caret = None;
    if !inline_box && matches!(tag.as_str(), "p" | "div") {
        if let Some((point, after_split)) = whitespace::prepare_paragraph_split(page, dom, block, caret) {
            caret = point;
            leading_space_caret = after_split;
        }
    }
    let mut at_heading_end = false;
    if matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        if terminal_break && dom.parent(void).ok().flatten() == Some(block) {
            at_heading_end = true;
        } else if kind.is_none() && dom.contains(block, void).unwrap_or(false) {
            if let Some(edge) = heading_end(dom, block, caret) {
                caret = edge;
                at_heading_end = true;
            }
        }
    }
    // Chromium continues an h6 for ordinary heading-end carets. Keep the
    // established separator handling for a DOM caret inside a terminal void.
    // Splitting at the end of a `<dt>`/`<dd>` (or its trailing `<p>`/`<div>`
    // child) inside a `<dl>` switches to the complementary term/description element.
    if matches!(tag.as_str(), "p" | "div") && heading_end(dom, block, caret).is_some() {
        if let Some(dl_item) = dom.parent_element(block).ok().flatten().filter(|&p| {
            p != host
                && matches!(local(dom, p).as_str(), "dt" | "dd")
                && dom.next_sibling(block).ok().flatten().is_none()
        }) {
            if let Some(dl) = dom.parent_element(dl_item).ok().flatten().filter(|&d| local(dom, d) == "dl") {
                if let (Ok(new_item), Ok(new_inner), Ok(br)) = (
                    dom.create_element(doc, if local(dom, dl_item) == "dt" { "dd" } else { "dt" }),
                    dom.clone_node(block, false, None),
                    dom.create_element(doc, "br"),
                ) {
                    let _ = dom.remove_attribute(new_inner, "id");
                    if dom.append_child(new_inner, br).is_ok()
                        && dom.append_child(new_item, new_inner).is_ok()
                        && dom.insert_before(dl, new_item, dom.next_sibling(dl_item).ok().flatten()).is_ok()
                    {
                        return (new_inner, 0);
                    }
                }
            }
        }
    }
    let at_dl_item_end = matches!(tag.as_str(), "dt" | "dd")
        && dom.parent_element(block).ok().flatten().is_some_and(|p| local(dom, p) == "dl")
        && heading_end(dom, block, caret).is_some();
    let new_block = if at_heading_end && (tag != "h6" || terminal_break) {
        let separator = dom.document_data(doc).map(|d| d.default_paragraph_separator).unwrap_or("div").to_owned();
        dom.create_element(doc, &separator)
    } else if at_dl_item_end {
        dom.create_element(doc, if tag == "dt" { "dd" } else { "dt" })
    } else {
        dom.clone_node(block, false, None)
    };
    let Ok(new_block) = new_block else {
        return caret;
    };
    let _ = dom.remove_attribute(new_block, "id");
    // Move everything after the caret (within the block) into the new block.
    let (n, off) = caret;
    let mut split_from = if is_text(dom, n) {
        let n_len = len(dom, n);
        if off >= n_len {
            dom.next_sibling(n).ok().flatten()
        } else if off == 0 {
            Some(n)
        } else {
            dom.split_text(n, off).ok()
        }
    } else {
        dom.child_at(n, off).ok().flatten()
    };
    // Reconstruct the inline ancestor chain on the right side of the split.
    // The original nodes and their IDs stay in the first paragraph.
    let mut container = if is_text(dom, n) { dom.parent(n).ok().flatten() } else { Some(n) };
    let rich_paragraph = !inline_box && matches!(tag.as_str(), "p" | "div" | "li");
    let padding_break = if rich_paragraph && is_text(dom, n) && off == len(dom, n) {
        next_in_block(dom, block, n).filter(|&br| local(dom, br) == "br"
            && next_in_block(dom, block, br).is_none() && editing_host(dom, br) == Some(host))
    } else { None };
    let formatted_edge = if rich_paragraph || list_item.is_some() || at_heading_end || plaintext_at(dom, host) {
        formatted_split_edge_before(dom, block, caret, padding_break)
    } else { None };
    let text_parent = container;
    let mut empty_caret = None;
    let mut right_child = None;
    while let Some(parent) = container {
        let dest = if parent == block {
            new_block
        } else {
            let Ok(clone) = dom.clone_node(parent, false, None) else {
                return caret;
            };
            let _ = dom.remove_attribute(clone, "id");
            clone
        };
        if let Some(child) = right_child {
            let _ = dom.append_child(dest, child);
        }
        // Keep the old padding break on its original line. The empty
        // formatting chain on the new line receives its own placeholder.
        let mut next = split_from.filter(|&child| formatted_edge != Some(true) || Some(child) != padding_break);
        while let Some(child) = next {
            next = dom.next_sibling(child).ok().flatten();
            let _ = dom.append_child(dest, child);
        }
        if Some(parent) == text_parent {
            if let Some(trailing) = formatted_edge {
                let empty = if trailing { dest } else { parent };
                if dom.child_count(empty).ok() == Some(0) {
                    if let Ok(br) = dom.create_element(doc, "br") {
                        let _ = dom.append_child(empty, br);
                        if trailing { empty_caret = Some((empty, 0)); }
                    }
                }
            } else if plaintext_at(dom, host) && parent != block && empty_caret.is_none() && dom.child_count(dest).ok() == Some(1) {
                if dom.first_child(dest).ok().flatten().is_some_and(|c| local(dom, c) == "br") {
                    empty_caret = Some((dest, 0));
                }
            }
        }
        if parent == block {
            break;
        }
        right_child = (dom.child_count(dest).unwrap_or(0) > 0).then_some(dest);
        split_from = dom.next_sibling(parent).ok().flatten();
        container = dom.parent(parent).ok().flatten();
    }
    if formatted_edge.is_none() {
        let mut prune = text_parent;
        while let Some(el) = prune.filter(|&n| n != block && dom.child_count(n).ok() == Some(0)) {
            let parent_el = dom.parent(el).ok().flatten();
            let should_prune = local(dom, el) == "a"
                || (!plaintext_at(dom, host)
                    && dom.child_count(block).ok().is_some_and(|c| c > 1)
                    && matches!(
                        local(dom, el).as_str(),
                        "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "sub" | "sup" | "font" | "span"
                    ));
            if should_prune {
                if let Some(p) = parent_el {
                    let _ = dom.remove_child(p, el);
                }
                prune = parent_el;
            } else {
                break;
            }
        }
    }
    let parent = dom.parent(block).ok().flatten().unwrap_or(host);
    let next = dom.next_sibling(block).ok().flatten();
    if let Some((item, list)) = list_item {
        let Some(right_item) = clone_split_shell(dom, item) else { return caret };
        let after_item = dom.next_sibling(item).ok().flatten();
        let _ = dom.append_child(right_item, new_block);
        let _ = dom.insert_before(list, right_item, after_item);
    } else {
        let _ = dom.insert_before(parent, new_block, next);
    }
    // Duplicating an inline-styled p or div alone does not start a new
    // visual paragraph. Keep its styles and put each half in a block.
    if inline_box && matches!(tag.as_str(), "p" | "div") {
        for child in [block, new_block] {
            let Ok(wrapper) = dom.create_element(doc, "div") else {
                break;
            };
            if dom.insert_before(parent, wrapper, Some(child)).is_ok() {
                let _ = dom.append_child(wrapper, child);
            }
        }
    }
    // A break at the end of a link is the new paragraph's placeholder.
    // Starting the next line inside that link would continue its href.
    let unwrap_single_child_anchors = |dom: &mut Dom, root: NodeId, keep_formatting: bool| {
        let mut only_child = root;
        let mut anchors = Vec::new();
        while dom.child_count(only_child).ok() == Some(1) {
            let Ok(Some(child)) = dom.first_child(only_child) else { break };
            if local(dom, only_child) == "a" {
                anchors.push(only_child);
            }
            only_child = child;
        }
        if !anchors.is_empty() && local(dom, only_child) == "br" {
            if !keep_formatting {
                let _ = dom.replace_all(root, Some(only_child));
            } else {
                for a in anchors.into_iter().rev() {
                    if let (Ok(Some(parent)), Ok(Some(child))) = (dom.parent(a), dom.first_child(a)) {
                        let _ = dom.replace_child(parent, child, a);
                    }
                }
            }
        }
    };
    let keep_formatting = formatted_edge.is_some();
    unwrap_single_child_anchors(dom, new_block, keep_formatting);
    unwrap_single_child_anchors(dom, block, keep_formatting);
    if leading_space_caret.is_none() && matches!(tag.as_str(), "p" | "div") {
        if let Ok(Some(first)) = dom.first_child(new_block) {
            if is_text(dom, first)
                && whitespace::collapses(page, dom, first)
                && dom.char_data(first).is_ok_and(|s| s.starts_with(' ') && s.as_bytes().get(1).is_some_and(|&b| !b.is_ascii_whitespace()))
            {
                let _ = dom.replace_data(first, 0, 1, "\u{a0}");
            }
        }
    }
    placeholder_if_empty_in(Some(page), dom, block);
    ensure_invisible_block_break(page, dom, block);
    if let Some(point) = leading_space_caret.or(empty_caret) { return point; }
    if let Some(text) = following_text { return (text, 0); }
    let new_caret = placeholder_if_empty_in(Some(page), dom, new_block).unwrap_or_else(|| {
        if dom.first_child(new_block).ok().flatten().is_some_and(|c| in_text_only_element(dom, c) && !target_range::rendered(page, dom, c)) {
            (new_block, 0)
        } else {
            paragraph_point(dom, new_block, (new_block, 0)).unwrap_or((new_block, 0))
        }
    });
    ensure_invisible_block_break(page, dom, new_block);
    new_caret
}

/// Caret keys inside a host: ArrowLeft/Right by one character, Home/End to
/// the block edges; Shift extends.
pub fn move_caret(page: &Rc<PageDom>, host: NodeId, key: &str, extend: bool) {
    let Some((anchor, focus)) = selection(page) else {
        let p = initial_caret(page, &page.dom.borrow(), host).unwrap_or((host, 0));
        set_selection(page, p, p);
        return;
    };
    let (start, end) = selection_range(page).unwrap_or((anchor, focus));
    let target = {
        let dom = page.dom.borrow();
        match key {
            "ArrowLeft" if !extend && start != end => start,
            "ArrowRight" if !extend && start != end => end,
            "ArrowLeft" | "ArrowRight" => step(&dom, host, focus, key == "ArrowRight"),
            "Home" => {
                let b = block_of(&dom, focus.0, host);
                deep_forward(&dom, (b, 0))
            }
            _ => {
                let b = block_of(&dom, focus.0, host);
                deep_backward(&dom, (b, len(&dom, b)))
            }
        }
    };
    if extend {
        set_selection(page, anchor, target);
    } else {
        set_selection(page, target, target);
    }
}

fn step_in_text(dom: &Dom, node: NodeId, offset: u32, forward: bool) -> Option<Point> {
    let data: Vec<u16> = dom.char_data(node).unwrap_or("").encode_utf16().collect();
    let n = data.len() as u32;
    if forward && offset < n {
        let mut o = offset + 1;
        if o < n && (0xDC00..0xE000).contains(&data[o as usize]) {
            o += 1;
        }
        return Some((node, o));
    }
    if !forward && offset > 0 {
        let mut o = offset - 1;
        if o > 0 && (0xDC00..0xE000).contains(&data[o as usize]) {
            o -= 1;
        }
        return Some((node, o));
    }
    None
}

fn step_editable(dom: &Dom, host: NodeId, orig: Point, forward: bool) -> Point {
    let mut p = orig;
    if !is_text(dom, p.0) && !is_container(dom, p.0) && p.0 != host {
        if let Some(parent) = dom.parent(p.0).ok().flatten() {
            if let Ok(idx) = dom.index_in_parent(p.0) {
                p = (parent, idx);
            }
        }
    }
    p = editable_edge(dom, p, forward);
    if is_text(dom, p.0) && editing_host(dom, p.0) == Some(host) {
        if let Some(next) = step_in_text(dom, p.0, p.1, forward) {
            return next;
        }
    }
    // Convert start/end of a text node into a boundary in its parent.
    let (mut parent, mut off) = if is_text(dom, p.0) {
        let Some(par) = dom.parent(p.0).ok().flatten() else { return orig };
        let Ok(idx) = dom.index_in_parent(p.0) else { return orig };
        (par, if forward { idx + 1 } else { idx })
    } else {
        p
    };

    let mut crossed_block = false;
    loop {
        while if forward { off >= dom.child_count(parent).unwrap_or(0) } else { off == 0 } {
            if parent == host {
                return orig;
            }
            if is_block(dom, parent) {
                crossed_block = true;
            }
            let Some(gp) = dom.parent(parent).ok().flatten() else { return orig };
            let Ok(idx) = dom.index_in_parent(parent) else { return orig };
            parent = gp;
            off = if forward { idx + 1 } else { idx };
        }
        let child_idx = if forward { off } else { off - 1 };
        let Some(child) = dom.child_at(parent, child_idx).ok().flatten() else { return orig };
        match dom.node_type(child) {
            Ok(NodeType::Text | NodeType::CDataSection) => {
                let data = dom.char_data(child).unwrap_or("");
                if data.is_empty() || (crossed_block && data.chars().all(char::is_whitespace)) {
                    off = if forward { off + 1 } else { off - 1 };
                    continue;
                }
                if crossed_block {
                    return (child, if forward { 0 } else { len(dom, child) });
                }
                let start_off = if forward { 0 } else { len(dom, child) };
                return step_in_text(dom, child, start_off, forward).unwrap_or((child, start_off));
            }
            Ok(NodeType::Element) => {
                if editing_host(dom, child) != Some(host) {
                    if crossed_block {
                        return (parent, off);
                    }
                    let after_off = if forward { off + 1 } else { off - 1 };
                    let adj = if forward {
                        dom.child_at(parent, after_off).ok().flatten()
                    } else if after_off > 0 {
                        dom.child_at(parent, after_off - 1).ok().flatten()
                    } else {
                        None
                    };
                    if let Some(t) = adj.filter(|&n| is_text(dom, n) && editing_host(dom, n) == Some(host)) {
                        return (t, if forward { 0 } else { len(dom, t) });
                    }
                    return (parent, after_off);
                }
                if matches!(local(dom, child).as_str(), "br" | "wbr") {
                    if crossed_block {
                        return (parent, child_idx);
                    }
                    crossed_block = true;
                    off = if forward { off + 1 } else { off - 1 };
                    continue;
                }
                if !is_container(dom, child) {
                    if crossed_block {
                        return (parent, off);
                    }
                    return (parent, if forward { off + 1 } else { off - 1 });
                }
                if is_block(dom, child) {
                    crossed_block = true;
                }
                parent = child;
                off = if forward { 0 } else { dom.child_count(child).unwrap_or(0) };
            }
            _ => {
                off = if forward { off + 1 } else { off - 1 };
            }
        }
    }
}

pub(crate) fn step(dom: &Dom, host: NodeId, p: Point, forward: bool) -> Point {
    if editing_host(dom, host) == Some(host) {
        return step_editable(dom, host, p, forward);
    }
    let p = insertion_point(dom, if forward { deep_forward(dom, p) } else { deep_backward(dom, p) });
    if !is_text(dom, p.0) {
        return p;
    }
    if let Some(next) = step_in_text(dom, p.0, p.1, forward) {
        return next;
    }
    // Into the adjacent text node (crossing a block edge or a <br> counts as
    // a step).
    match adjacent_text(dom, p.0, host, forward) {
        Some(t) if block_of(dom, t, host) == block_of(dom, p.0, host) && !br_between(dom, host, p.0, t) => {
            step(dom, host, if forward { (t, 0) } else { (t, len(dom, t)) }, forward)
        }
        Some(t) => {
            if forward {
                (t, 0)
            } else {
                (t, len(dom, t))
            }
        }
        None => p,
    }
}

fn prev_char_in_inline(page: &PageDom, dom: &Dom, host: NodeId, (mut node, mut off): Point) -> Option<(Point, bool)> {
    let is_cws = |c: u16| matches!(c, 0x20 | 0x09 | 0x0A | 0x0D);
    let node_host = editing_host(dom, node);
    loop {
        if is_text(dom, node) && off > 0 {
            let units: Vec<u16> = dom.char_data(node).ok()?.encode_utf16().collect();
            let idx = (off as usize).min(units.len());
            if idx > 0 {
                let cws = is_cws(units[idx - 1]) && whitespace::collapses(page, dom, node);
                return Some(((node, (idx - 1) as u32), cws));
            }
        }
        let t = adjacent_text(dom, node, host, false)?;
        if editing_host(dom, t) != node_host || block_of(dom, t, host) != block_of(dom, node, host) || br_between(dom, host, t, node) {
            return None;
        }
        node = t;
        off = len(dom, t);
    }
}

fn next_char_in_inline(page: &PageDom, dom: &Dom, host: NodeId, (mut node, mut off): Point) -> Option<(Point, bool)> {
    let is_cws = |c: u16| matches!(c, 0x20 | 0x09 | 0x0A | 0x0D);
    let node_host = editing_host(dom, node);
    loop {
        if is_text(dom, node) {
            let units: Vec<u16> = dom.char_data(node).ok()?.encode_utf16().collect();
            let idx = off as usize;
            if idx < units.len() {
                let cws = is_cws(units[idx]) && whitespace::collapses(page, dom, node);
                return Some(((node, (idx + 1) as u32), cws));
            }
        }
        let t = adjacent_text(dom, node, host, true)?;
        if editing_host(dom, t) != node_host || block_of(dom, t, host) != block_of(dom, node, host) || br_between(dom, host, node, t) {
            return None;
        }
        node = t;
        off = 0;
    }
}

/// Step one rendered character, skipping zero-width collapsed whitespace across inline boundaries.
pub(crate) fn step_rendered(page: &PageDom, dom: &Dom, host: NodeId, orig: Point, forward: bool) -> Point {
    if !is_text(dom, orig.0) {
        return step(dom, host, orig, forward);
    }
    let mut p = orig;
    if forward {
        while let Some((after, true)) = next_char_in_inline(page, dom, host, p) {
            let at_line_start_or_after_ws = match prev_char_in_inline(page, dom, host, p) {
                None => true,
                Some((_, prev_cws)) => prev_cws,
            };
            if !at_line_start_or_after_ws {
                break;
            }
            p = after;
        }
    } else {
        while let Some((before, true)) = prev_char_in_inline(page, dom, host, p) {
            let at_line_start_or_after_ws = match prev_char_in_inline(page, dom, host, before) {
                None => true,
                Some((_, prev_cws)) => prev_cws,
            };
            if !at_line_start_or_after_ws {
                break;
            }
            p = before;
        }
    }
    step(dom, host, p, forward)
}

/// Deletes [start, end) in `host` as one edit of `input_type` (word and
/// line deletion, cut).
pub(crate) fn delete_span(page: &Rc<PageDom>, host: NodeId, input_type: &str, start: Point, end: Point) {
    if start == end {
        return;
    }
    struct SpanGuard(Option<(NodeId, Point, Point)>);
    impl Drop for SpanGuard {
        fn drop(&mut self) {
            SPAN_TARGET_RANGE.with(|r| r.set(self.0));
        }
    }
    let prev = SPAN_TARGET_RANGE.with(|r| r.replace(Some((host, start, end))));
    let _guard = SpanGuard(prev);
    edit(page, host, input_type, None, |page| {
        let mut dom = page.dom.borrow_mut();
        let caret = whitespace::delete_after_spaces(page, &mut dom, host, start, end)
            .unwrap_or_else(|| delete_range(&mut dom, host, start, end, true));
        drop(dom);
        set_selection(page, caret, caret);
    });
}

/// Elements pasted or inserted markup never brings along.
const DROPPED_ON_INSERT: &[&str] = &["script", "style", "meta", "link", "title", "head", "base", "template"];

fn html_fragment_boundary(
    page: &PageDom, dom: &mut Dom, host: NodeId, parent: NodeId, before: Option<NodeId>,
) -> Option<(NodeId, Option<NodeId>)> {
    let mut outer = parent;
    while outer != host && dom.element(outer).ok()?.is_html()
        && page.layout().computed_style_value(dom, outer, "display") == "inline"
    {
        let formatting = match local(dom, outer).as_str() {
            "b" | "strong" | "i" | "em" | "s" | "strike" | "sub" | "sup" | "u" | "font" => true,
            "span" => dom.get_attribute(outer, "style").ok()?.is_some(),
            _ => false,
        };
        if !formatting { break; }
        outer = dom.parent_element(outer).ok()??;
    }
    let mut reference = before;
    if outer != parent {
        let edge = before.or_else(|| dom.last_child(parent).ok().flatten())?;
        let sibling = crate::edit_commands::alignment::split_edge(dom, outer, edge, before.is_none(), &mut [])?;
        reference = if before.is_some() { Some(sibling) } else { dom.next_sibling(sibling).ok()? };
    }
    // At either end of a link the inserted fragment belongs outside it.
    if outer != host && local(dom, outer) == "a" {
        let start = reference.is_some() && reference == dom.first_child(outer).ok()?;
        if start || reference.is_none() {
            reference = if start { Some(outer) } else { dom.next_sibling(outer).ok()? };
            outer = dom.parent_element(outer).ok()??;
        }
    }
    Some((outer, reference))
}

/// Moves `frag`'s children to the caret, splitting the text there; returns
/// the caret after them.
/// With `sanitize` (paste), event handler attributes and `javascript:` URLs
/// are dropped too, as Chromium sanitizes pasted markup: the clipboard may
/// hold markup another page wrote.
fn insert_fragment(page: &PageDom, dom: &mut Dom, host: NodeId, caret: Point, frag: NodeId, sanitize: bool) -> Point {
    let drop: Vec<NodeId> = dom
        .descendants(frag)
        .map(|d| d.filter(|&n| DROPPED_ON_INSERT.contains(&local(dom, n).as_str())).collect())
        .unwrap_or_default();
    for n in drop {
        if let Ok(Some(p)) = dom.parent(n) {
            let _ = dom.remove_child(p, n);
        }
    }
    if sanitize {
        let elements: Vec<NodeId> = dom
            .descendants(frag)
            .map(|d| d.filter(|&n| dom.node_type(n).ok() == Some(NodeType::Element)).collect())
            .unwrap_or_default();
        for el in elements {
            let unsafe_attrs: Vec<String> = dom
                .attributes(el)
                .map(|attrs| {
                    attrs
                        .iter()
                        .filter(|a| {
                            let name = &*a.name.local;
                            name.len() > 2 && name.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on"))
                                || matches!(name, "href" | "src" | "action" | "formaction" | "xlink:href")
                                    && a.value
                                        .trim_start_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control())
                                        .get(..11)
                                        .is_some_and(|p| p.eq_ignore_ascii_case("javascript:"))
                        })
                        .map(|a| a.qualified_name())
                        .collect()
                })
                .unwrap_or_default();
            for name in unsafe_attrs {
                let _ = dom.remove_attribute(el, &name);
            }
        }
    }
    let mut kids: Vec<NodeId> = dom.children(frag).map(|c| c.collect()).unwrap_or_default();
    let Some(&last) = kids.last() else { return caret };
    let mut caret = caret;
    let visible_insert = kids.iter().any(|&k| dom.node_type(k).ok() != Some(NodeType::Comment));
    if !sanitize && visible_insert {
        whitespace::consume_padding_lf(page, dom, host, caret, true);
        let first_space = kids
            .first()
            .is_some_and(|&k| is_text(dom, k) && dom.char_data(k).is_ok_and(|s| s.starts_with(' ')));
        if !first_space {
            caret = whitespace::trim_space_before_lf(page, dom, caret);
        }
    }
    let unstyled_br_span = |dom: &Dom, n: NodeId| -> Option<NodeId> {
        if !dom.element(n).is_ok_and(|el| el.is_html())
            || local(dom, n) != "span"
            || !dom.attributes(n).ok()?.is_empty()
        {
            return None;
        }
        let mut br = None;
        for c in dom.children(n).ok()? {
            if local(dom, c) == "br" && br.is_none() {
                br = Some(c);
            } else if dom.node_type(c).ok() != Some(NodeType::Comment) {
                return None;
            }
        }
        br
    };
    let only_comments_and = |dom: &Dom, parent: NodeId, target: NodeId| -> bool {
        dom.children(parent)
            .ok()
            .is_some_and(|mut cs| cs.all(|c| c == target || dom.node_type(c).ok() == Some(NodeType::Comment)))
    };
    if !sanitize && !is_text(dom, caret.0) && caret.0 != host {
        if let Some((span, br)) = dom
            .child_at(caret.0, caret.1)
            .ok()
            .flatten()
            .and_then(|span| unstyled_br_span(dom, span).map(|br| (span, br)))
            .filter(|&(span, _)| only_comments_and(dom, caret.0, span))
        {
            let _ = dom.insert_before(caret.0, br, Some(span));
            let _ = dom.remove_child(caret.0, span);
            if let Ok(idx) = dom.index_in_parent(br) {
                caret = (caret.0, idx);
            }
        } else if caret.1 > 0 {
            if let Some((span, br)) = dom
                .child_at(caret.0, caret.1 - 1)
                .ok()
                .flatten()
                .and_then(|span| unstyled_br_span(dom, span).map(|br| (span, br)))
                .filter(|&(span, _)| only_comments_and(dom, caret.0, span))
            {
                if let Ok(idx) = dom.index_in_parent(br) {
                    caret = (span, idx);
                }
            }
        }
    }
    let frag_has_li = kids.iter().any(|&n| local(dom, n) == "li");
    let frag_has_dt_dd = kids.iter().any(|&n| matches!(local(dom, n).as_str(), "dt" | "dd"));
    let frag_has_block = kids.iter().any(|&n| is_block(dom, n) || matches!(local(dom, n).as_str(), "hr" | "li" | "dt" | "dd"));
    let caret = if !sanitize && frag_has_block && matches!(local(dom, caret.0).as_str(), "ol" | "ul" | "dir") {
        caret
    } else {
        insertion_point(dom, caret)
    };
    let single_image = kids.len() == 1 && dom.element(last).is_ok_and(|el| el.is_html() && el.local_name() == &markup5ever::local_name!("img"));
    let split_text = is_text(dom, caret.0) && caret.1 > 0 && caret.1 < len(dom, caret.0);
    let (parent, before) = if is_text(dom, caret.0) {
        let n = caret.0;
        let parent = dom.parent(n).ok().flatten().unwrap_or(host);
        let before = if caret.1 == 0 {
            Some(n)
        } else if caret.1 >= len(dom, n) {
            dom.next_sibling(n).ok().flatten()
        } else {
            dom.split_text(n, caret.1).ok()
        };
        (parent, before)
    } else {
        (caret.0, dom.child_at(caret.0, caret.1).ok().flatten())
    };
    let frag_has_anchor = dom.descendants(frag).is_ok_and(|mut d| d.any(|n| local(dom, n) == "a"));
    let (parent, before) = if !sanitize && kids.iter().all(|&n| is_text(dom, n) || !is_block(dom, n)) {
        if let Some((outer, reference)) = html_fragment_boundary(page, dom, host, parent, before) {
            if frag_has_anchor && outer != host && local(dom, outer) == "a" {
                if let Some(edge) = reference {
                    if let Some(outer_parent) = dom.parent_element(outer).ok().flatten() {
                        if let Some(sibling) = crate::edit_commands::alignment::split_edge(dom, outer_parent, edge, false, &mut []) {
                            (outer_parent, Some(sibling))
                        } else { (outer, reference) }
                    } else { (outer, reference) }
                } else { (outer, reference) }
            } else { (outer, reference) }
        } else { (parent, before) }
    } else { (parent, before) };
    let inside_list = enclosing_html(dom, parent, &["ol", "ul", "dir"]).is_some_and(|l| editing_host(dom, l) == Some(host));
    let inside_dl = enclosing_html(dom, parent, &["dl"]).is_some_and(|d| editing_host(dom, d) == Some(host));
    if !sanitize && kids.len() == 1 && matches!(local(dom, kids[0]).as_str(), "ol" | "ul")
        && parent != host && local(dom, parent) == "li" && placeholder_block(dom, parent)
    {
        if let Some(outer_list) = dom.parent_element(parent).ok().flatten()
            .filter(|&l| matches!(local(dom, l).as_str(), "ol" | "ul") && editing_host(dom, l) == Some(host))
        {
            let nested = kids[0];
            let li_children: Vec<NodeId> = dom.children(nested).map(|c| c.collect()).unwrap_or_default();
            if !li_children.is_empty() && li_children.iter().all(|&c| local(dom, c) == "li") {
                let last_li = *li_children.last().unwrap();
                for li in li_children {
                    let _ = dom.insert_before(outer_list, li, Some(parent));
                }
                let _ = dom.remove_child(outer_list, parent);
                return deep_backward(dom, (outer_list, dom.index_in_parent(last_li).unwrap_or(0) + 1));
            }
        }
    }
    if !sanitize && enclosing_html(dom, parent, &["pre"]).is_some() {
        let mut next_kids = Vec::with_capacity(kids.len());
        for k in kids {
            if local(dom, k) == "pre" {
                while let Ok(Some(c)) = dom.first_child(k) {
                    let _ = dom.insert_before(frag, c, Some(k));
                    next_kids.push(c);
                }
                let _ = dom.remove_child(frag, k);
            } else {
                next_kids.push(k);
            }
        }
        kids = next_kids;
    }
    if !sanitize && !inside_list {
        if let Ok(doc) = dom.node_document(host) {
            let sep = dom.document_data(doc).map(|d| d.default_paragraph_separator).unwrap_or("div");
            for k in &mut kids {
                if local(dom, *k) == "li" {
                    if let Ok(rep) = dom.create_element(doc, sep) {
                        while let Ok(Some(c)) = dom.first_child(*k) {
                            let _ = dom.append_child(rep, c);
                        }
                        let _ = dom.insert_before(frag, rep, Some(*k));
                        let _ = dom.remove_child(frag, *k);
                        *k = rep;
                    }
                }
            }
        }
    }
    let wrapped_dl = if !sanitize && frag_has_dt_dd && !inside_dl {
        if let Ok(doc) = dom.node_document(host) {
            let mut next_kids = Vec::with_capacity(kids.len());
            let mut cur_dl: Option<NodeId> = None;
            for k in kids {
                if matches!(local(dom, k).as_str(), "dt" | "dd") {
                    let dl = match cur_dl {
                        Some(d) => d,
                        None => {
                            let Ok(d) = dom.create_element(doc, "dl") else {
                                next_kids.push(k);
                                continue;
                            };
                            let _ = dom.insert_before(frag, d, Some(k));
                            next_kids.push(d);
                            cur_dl = Some(d);
                            d
                        }
                    };
                    let _ = dom.append_child(dl, k);
                } else {
                    cur_dl = None;
                    next_kids.push(k);
                }
            }
            kids = next_kids;
            true
        } else {
            false
        }
    } else {
        false
    };
    let last = *kids.last().unwrap_or(&last);
    let split_enclosing = |dom: &mut Dom, parent: NodeId, before: Option<NodeId>, tags: &[&str]| -> (NodeId, Option<NodeId>) {
        if let Some(el) = enclosing_html(dom, parent, tags).filter(|&e| e != host && editing_host(dom, e) == Some(host)) {
            if let Ok(Some(el_parent)) = dom.parent(el) {
                let result = if let Some(b) = before {
                    let right = crate::edit_commands::alignment::split_edge(dom, el_parent, b, false, &mut []);
                    (el_parent, right.or_else(|| dom.next_sibling(el).ok().flatten()))
                } else {
                    (el_parent, dom.next_sibling(el).ok().flatten())
                };
                if dom.child_count(el).ok() == Some(0) {
                    let _ = dom.remove_child(el_parent, el);
                }
                return result;
            }
        }
        (parent, before)
    };
    let mut inline_style_before_split = None;
    let (parent, before) = if !sanitize && frag_has_li && inside_list {
        split_enclosing(dom, parent, before, &["li"])
    } else if !sanitize && frag_has_dt_dd && inside_dl {
        split_enclosing(dom, parent, before, &["dt", "dd"])
    } else if !sanitize && kids.iter().any(|&n| local(dom, n) == "nobr") {
        split_enclosing(dom, parent, before, &["nobr"])
    } else if !sanitize && frag_has_block && !wrapped_dl {
        let (p, b) = if parent != host && !is_block(dom, parent) && editing_host(dom, parent) == Some(host) {
            inline_style_before_split = paragraph_join::text_style(page, dom, parent);
            let mut top = parent;
            while let Ok(Some(up)) = dom.parent(top) {
                if up == host || is_block(dom, up) || editing_host(dom, up) != Some(host) {
                    break;
                }
                top = up;
            }
            if let Ok(Some(block_parent)) = dom.parent(top) {
                let result = if let Some(b) = before {
                    let right = crate::edit_commands::alignment::split_edge(dom, block_parent, b, false, &mut []);
                    (block_parent, right.or_else(|| dom.next_sibling(top).ok().flatten()))
                } else {
                    (block_parent, dom.next_sibling(top).ok().flatten())
                };
                if dom.child_count(top).ok() == Some(0) {
                    let _ = dom.remove_child(block_parent, top);
                }
                result
            } else {
                (parent, before)
            }
        } else {
            (parent, before)
        };
        let (p, b) = split_enclosing(dom, p, b, &["p", "h1", "h2", "h3", "h4", "h5", "h6"]);
        if matches!(local(dom, p).as_str(), "ol" | "ul" | "dir") {
            split_enclosing(dom, p, b, &["ol", "ul", "dir"])
        } else {
            (p, b)
        }
    } else {
        (parent, before)
    };
    // Content replaces an empty block's placeholder <br>.
    let placeholder = if parent != host {
        let mut br = None;
        let mut sole = true;
        if let Ok(cs) = dom.children(parent) {
            for c in cs {
                if local(dom, c) == "br" && br.is_none() {
                    br = Some(c);
                } else if dom.node_type(c).ok() != Some(NodeType::Comment) {
                    sole = false;
                    break;
                }
            }
        } else {
            sole = false;
        }
        if sole && br.is_some_and(|b| before.is_none() || before == Some(b)) {
            br
        } else {
            None
        }
    } else {
        None
    };
    let inserted_kids = kids.clone();
    for k in kids {
        let _ = dom.insert_before(parent, k, before);
    }
    if let Some(ref source_style) = inline_style_before_split {
        for k in inserted_kids {
            let text_nodes: Vec<NodeId> = dom
                .descendants(k)
                .map(|d| d.filter(|&n| is_text(dom, n)).collect())
                .unwrap_or_default();
            for n in text_nodes {
                let _ = paragraph_join::preserve_style(page, dom, n, source_style);
            }
        }
    }
    if single_image {
        whitespace::after_image_insertion(page, dom, host, last, split_text);
    }
    if let Some(br) = placeholder {
        let keep_br = dom.children(parent).ok().is_some_and(|mut cs| {
            cs.all(|n| {
                n == br
                    || if is_text(dom, n) {
                        whitespace::collapses(page, dom, n)
                            && dom.char_data(n).is_ok_and(|s| s.bytes().all(|b| b.is_ascii_whitespace()))
                    } else {
                        dom.node_type(n).ok() != Some(NodeType::Element)
                    }
            })
        });
        if !keep_br {
            let _ = dom.remove_child(parent, br);
        } else if is_block(dom, parent) {
            let _ = dom.append_child(parent, br);
        }
    }
    if is_text(dom, last) {
        (last, len(dom, last))
    } else {
        deep_backward(dom, (parent, dom.index_in_parent(last).unwrap_or(0) + 1))
    }
}

/// Split containers which cannot contain an hr, keeping both sides and their
/// attributes. An id stays with the original element when it splits in two.
fn lift_horizontal_rule(dom: &mut Dom, host: NodeId, rule: NodeId) {
    let mut highest = None;
    let mut cur = dom.parent_element(rule).ok().flatten();
    while let Some(el) = cur {
        if el == host || matches!(local(dom, el).as_str(), "li" | "td" | "th" | "ul" | "ol") {
            break;
        }
        if matches!(
            local(dom, el).as_str(),
            "a" | "abbr"
                | "acronym"
                | "b"
                | "bdi"
                | "bdo"
                | "big"
                | "blink"
                | "cite"
                | "code"
                | "dfn"
                | "dir"
                | "em"
                | "font"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "hgroup"
                | "i"
                | "kbd"
                | "listing"
                | "mark"
                | "marquee"
                | "nobr"
                | "p"
                | "pre"
                | "q"
                | "rp"
                | "rt"
                | "ruby"
                | "s"
                | "samp"
                | "small"
                | "span"
                | "strike"
                | "strong"
                | "sub"
                | "sup"
                | "tt"
                | "u"
                | "var"
                | "xmp"
        ) {
            highest = Some(el);
        }
        cur = dom.parent_element(el).ok().flatten();
    }
    let Some(last) = highest else { return };
    while let Ok(Some(parent)) = dom.parent(rule) {
        let Ok(Some(grandparent)) = dom.parent(parent) else { return };
        let next = dom.next_sibling(parent).ok().flatten();
        if dom.prev_sibling(rule).ok().flatten().is_none() {
            if dom.insert_before(grandparent, rule, Some(parent)).is_err() {
                return;
            }
            if dom.child_count(parent).ok() == Some(0) {
                let _ = dom.remove_child(grandparent, parent);
            }
        } else {
            if dom.next_sibling(rule).ok().flatten().is_some() {
                let Ok(right) = dom.clone_node(parent, false, None) else { return };
                let _ = dom.remove_attribute(right, "id");
                while let Ok(Some(child)) = dom.next_sibling(rule) {
                    if dom.append_child(right, child).is_err() {
                        return;
                    }
                }
                let _ = dom.insert_before(grandparent, right, next);
            }
            let before = dom.next_sibling(parent).ok().flatten();
            if dom.insert_before(grandparent, rule, before).is_err() {
                return;
            }
        }
        if parent == last {
            break;
        }
    }
}

/// Insert an image or horizontal rule directly into the selected range
/// without reparsing the supplied URL as markup.
pub(crate) fn insert_replaced_element(page: &Rc<PageDom>, host: NodeId, image_src: Option<&str>) -> bool {
    let (start, end) = host_range(page, host);
    let mut dom = page.dom.borrow_mut();
    let (node, offset) = if start == end {
        start
    } else {
        let caret = delete_range_with_merging_in(Some(page), &mut dom, host, start, end, false, image_src.is_some());
        let block = block_of(&dom, caret.0, host);
        let in_href_link = image_src.is_none()
            && ancestor_named(&dom, host, caret.0, &["a"])
                .is_some_and(|a| dom.has_attribute(a, "href").unwrap_or(false));
        if in_href_link {
            caret
        } else if let Some(fb) = prune_empty_inline(&mut dom, host, block, caret.0) {
            fb
        } else if image_src.is_none() && is_text(&dom, caret.0) && len(&dom, caret.0) == 0 {
            if let Ok(Some(p)) = dom.parent(caret.0) {
                if p != host {
                    let idx = dom.index_in_parent(caret.0).unwrap_or(0);
                    let _ = dom.remove_child(p, caret.0);
                    (p, idx)
                } else {
                    caret
                }
            } else {
                caret
            }
        } else {
            caret
        }
    };
    let split_text = is_text(&dom, node) && offset > 0 && offset < len(&dom, node);
    let (mut parent, mut before) = if is_text(&dom, node) {
        let Ok(Some(p)) = dom.parent(node) else { return false };
        let before = if offset == 0 {
            Some(node)
        } else if offset == len(&dom, node) {
            dom.next_sibling(node).ok().flatten()
        } else {
            let Ok(right) = dom.split_text(node, offset) else { return false };
            Some(right)
        };
        (p, before)
    } else if matches!(dom.node_type(node), Ok(NodeType::Comment | NodeType::ProcessingInstruction)) {
        // These boundaries have no visible caret positions. Editing resolves
        // them to the next position in their parent.
        let Ok(Some(parent)) = dom.parent(node) else { return false };
        (parent, dom.next_sibling(node).ok().flatten())
    } else {
        (node, dom.child_at(node, offset).ok().flatten())
    };
    if image_src.is_some() {
        while parent != host
            && dom.element(parent).is_ok_and(|el| el.is_html())
            && page.layout().computed_style_value(&dom, parent, "display") == "inline"
            && matches!(
                local(&dom, parent).as_str(),
                "a" | "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "sub" | "sup" | "font" | "span"
            )
        {
            let at_start = before.is_some() && before == dom.first_child(parent).ok().flatten();
            let Ok(Some(gp)) = dom.parent(parent) else { break };
            if let Some(mid) = before.filter(|_| !at_start) {
                let Ok(right) = dom.clone_node(parent, false, None) else { break };
                let _ = dom.remove_attribute(right, "id");
                let after = dom.next_sibling(parent).ok().flatten();
                if dom.insert_before(gp, right, after).is_err() { break; }
                let mut cur = Some(mid);
                while let Some(child) = cur {
                    cur = dom.next_sibling(child).ok().flatten();
                    let _ = dom.append_child(right, child);
                }
                before = Some(right);
                parent = gp;
                continue;
            }
            before = if at_start { Some(parent) } else { dom.next_sibling(parent).ok().flatten() };
            parent = gp;
        }
    }
    let Ok(doc) = dom.node_document(host) else { return false };
    let tag = if image_src.is_some() { "img" } else { "hr" };
    let Ok(el) = dom.create_element(doc, tag) else { return false };
    if let Some(src) = image_src {
        let _ = dom.set_attribute(el, "src", src);
    }
    if dom.insert_before(parent, el, before).is_err() {
        return false;
    }
    if let Some(br) = before {
        if dom.child_count(parent).ok() == Some(2) && is_block(&dom, parent) && local(&dom, br) == "br" {
            let _ = dom.remove_child(parent, br);
        }
    }
    if image_src.is_some() {
        whitespace::after_image_insertion(page, &mut dom, host, el, split_text);
    } else {
        lift_horizontal_rule(&mut dom, host, el);
    }
    let Ok(Some(p)) = dom.parent(el) else { return false };
    let caret = (p, 1 + dom.index_in_parent(el).unwrap_or(0));
    drop(dom);
    set_selection(page, caret, caret);
    true
}

/// `insertHTML` (and rich paste): `html` parsed in the host's context
/// replaces the selection; the caret goes after it.
pub(crate) fn insert_html(page: &Rc<PageDom>, host: NodeId, html: &str, input_type: &str) {
    let (start, end) = host_range(page, host);
    // HTML conversion follows the receiving editor. In designMode the
    // body can own a selection inside an explicitly plaintext descendant.
    if plaintext_at(&page.dom.borrow(), host) {
        let Ok(text) = Dom::plaintext_from_html(html) else { return };
        let newline = crate::edit_commands::newlines_significant(page, start.0);
        edit(page, host, input_type, None, |page| {
            let mut dom = page.dom.borrow_mut();
            let mut caret = if start != end { delete_range(&mut dom, host, start, end, false) } else { start };
            for (index, line) in text.split('\n').enumerate() {
                if index != 0 {
                    caret = if newline { insert_at(&mut dom, caret, "\n") } else { line_break_at(&mut dom, host, caret, false) };
                }
                if !line.is_empty() {
                    caret = insert_at(&mut dom, caret, line);
                    whitespace::inserted(page, &mut dom, host, caret, line);
                }
            }
            drop(dom);
            set_selection(page, caret, caret);
        });
        return;
    }
    let transfer = crate::data_transfer::NativeTransfer::new(
        page,
        &[("text/html".to_owned(), html.to_owned())],
        "uninitialized",
        crate::data_transfer::Mode::ReadOnly,
    );
    edit_with(page, host, input_type, None, transfer.as_ref(), |page| {
        let caret = {
            let mut dom = page.dom.borrow_mut();
            let caret = if start != end {
                let direct_list_slice = (start.0 == end.0
                    && !is_text(&dom, start.0)
                    && end.1 > start.1
                    && matches!(local(&dom, start.0).as_str(), "ul" | "ol")
                    && end.1 < len(&dom, start.0))
                .then(|| {
                    (start.1..end.1)
                        .map(|i| {
                            dom.child_at(start.0, i).ok().flatten().filter(|&n| {
                                local(&dom, n) == "li" && is_editable(&dom, n) && editing_host(&dom, n) == Some(host)
                            })
                        })
                        .collect::<Option<Vec<NodeId>>>()
                })
                .flatten();
                if let Some(items) = direct_list_slice {
                    for item in items.into_iter().rev() {
                        let _ = dom.remove_child(start.0, item);
                    }
                    start
                } else {
                    let caret = delete_range(&mut dom, host, start, end, true);
                    let block = block_of(&dom, caret.0, host);
                    prune_empty_inline(&mut dom, host, block, caret.0).unwrap_or(caret)
                }
            } else { start };
            let context = if is_text(&dom, caret.0) { dom.parent(caret.0).ok().flatten() } else { Some(caret.0) };
            let context = context.filter(|&c| dom.node_type(c).ok() == Some(NodeType::Element)).unwrap_or(host);
            match pyro_dom::parse::parse_fragment(&mut dom, context, html) {
                Ok(frag) => insert_fragment(page, &mut dom, host, caret, frag, false),
                Err(_) => caret,
            }
        };
        set_selection(page, caret, caret);
    });
    if let Some(t) = transfer {
        t.set_mode(crate::data_transfer::Mode::Disabled);
    }
}

/// Paste into a host (`insertFromPaste`): markup when the clipboard has it
/// (`html`), else the text with its linefeeds as line breaks.
pub(crate) fn insert_pasted(
    page: &Rc<PageDom>,
    host: NodeId,
    text: &str,
    html: Option<&str>,
    transfer: Option<&crate::data_transfer::NativeTransfer>,
    clipboard_seq: u64,
) {
    let (start, end) = host_range(page, host);
    let newline = crate::edit_commands::newlines_significant(page, start.0);
    edit_with(page, host, "insertFromPaste", None, transfer, |page| {
        if crate::clipboard::clipboard_seq() != clipboard_seq {
            return;
        }
        let caret = {
            let mut dom = page.dom.borrow_mut();
            let has_content = !text.is_empty() || html.is_some_and(|h| !h.is_empty());
            let caret = if start != end { delete_range(&mut dom, host, start, end, !has_content) } else { start };
            match html {
                Some(html) => {
                    let context =
                        if is_text(&dom, caret.0) { dom.parent(caret.0).ok().flatten() } else { Some(caret.0) };
                    let context = context.filter(|&c| dom.node_type(c).ok() == Some(NodeType::Element)).unwrap_or(host);
                    match pyro_dom::parse::parse_fragment(&mut dom, context, html) {
                        Ok(frag) => {
                            let single_text = (dom.child_count(frag).ok() == Some(1))
                                .then(|| dom.first_child(frag).ok().flatten())
                                .flatten()
                                .filter(|&c| is_text(&dom, c))
                                .and_then(|c| dom.char_data(c).ok().map(str::to_owned));
                            if let Some(t) = single_text {
                                insert_at(&mut dom, caret, &t)
                            } else {
                                insert_fragment(page, &mut dom, host, caret, frag, true)
                            }
                        }
                        Err(_) => caret,
                    }
                }
                None if newline || !text.contains('\n') => insert_at(&mut dom, caret, &text.replace("\r\n", "\n")),
                None => {
                    let mut caret = caret;
                    for (i, line) in text.replace("\r\n", "\n").split('\n').enumerate() {
                        if i > 0 {
                            caret = line_break_at(&mut dom, host, caret, false);
                        }
                        if !line.is_empty() {
                            caret = insert_at(&mut dom, caret, line);
                        }
                    }
                    caret
                }
            }
        };
        set_selection(page, caret, caret);
    });
}

/// Whether a `<br>` lies between text nodes `a` and `b` (either order)
/// inside `within`.
fn br_between(dom: &Dom, within: NodeId, a: NodeId, b: NodeId) -> bool {
    let (first, last) =
        if crate::range::compare_boundary_points_dom(dom, (a, 0), (b, 0)) <= 0 { (a, b) } else { (b, a) };
    let Ok(all) = dom.descendants(within) else { return false };
    let mut inside = false;
    for n in all {
        if n == first {
            inside = true;
        } else if n == last {
            return false;
        } else if inside && local(dom, n) == "br" {
            return true;
        }
    }
    false
}

/// Shift+Enter / `insertLineBreak`: a `<br>` at the caret (a linefeed where
/// white space preserves newlines), with a second one when the break ends
/// its line so the new line shows, as Chromium does.
pub fn insert_line_break(page: &Rc<PageDom>, host: NodeId) {
    let (start, end) = host_range(page, host);
    {
        let dom = page.dom.borrow();
        if in_text_only_element(&dom, start.0) && host != start.0 && local(&dom, host) != "html" {
            return;
        }
    }
    let newline = {
        let dom = page.dom.borrow();
        let pre_or_listing = !plaintext_at(&dom, start.0) && {
            let mut cur = Some(start.0);
            let mut found = false;
            while let Some(n) = cur {
                if matches!(local(&dom, n).as_str(), "pre" | "listing") {
                    found = true;
                    break;
                }
                if n == host {
                    break;
                }
                cur = dom.parent(n).ok().flatten();
            }
            found
        };
        (!pre_or_listing && crate::edit_commands::newlines_significant(page, start.0))
            || in_text_only_element(&dom, start.0)
    };
    edit(page, host, "insertLineBreak", None, |page| {
        let caret = {
            let mut dom = page.dom.borrow_mut();
            let whole_styled_span = if start != end {
                let is_styled_span = |dom: &Dom, sp: NodeId| {
                    local(dom, sp) == "span"
                        && dom.has_attribute(sp, "style").unwrap_or(false)
                        && is_editable(dom, sp)
                        && editing_host(dom, sp) == Some(host)
                };
                if start.0 == end.0
                    && !is_text(&dom, start.0)
                    && end.1 == start.1 + 1
                    && dom.child_at(start.0, start.1).ok().flatten().is_some_and(|c| is_styled_span(&dom, c))
                {
                    dom.child_at(start.0, start.1).ok().flatten()
                } else if start.0 == end.0
                    && !is_text(&dom, start.0)
                    && start.1 == 0
                    && end.1 == len(&dom, start.0)
                    && is_styled_span(&dom, start.0)
                {
                    Some(start.0)
                } else if start.0 == end.0
                    && is_text(&dom, start.0)
                    && start.1 == 0
                    && end.1 == len(&dom, start.0)
                {
                    dom.parent_element(start.0)
                        .ok()
                        .flatten()
                        .filter(|&p| dom.child_count(p).ok() == Some(1) && is_styled_span(&dom, p))
                } else {
                    None
                }
            } else {
                None
            };
            let whole_table = start != end
                && start.0 == end.0
                && !is_text(&dom, start.0)
                && end.1 == start.1 + 1
                && dom.child_at(start.0, start.1).ok().flatten().is_some_and(|t| {
                    local(&dom, t) == "table" && dom.element(t).is_ok_and(|e| e.is_html()) && is_editable(&dom, t)
                });
            let table_structure_range = start != end
                && !is_text(&dom, start.0)
                && matches!(local(&dom, start.0).as_str(), "tbody" | "thead" | "tfoot" | "tr");
            let caret = if let Some(sp) = whole_styled_span {
                let kids: Vec<NodeId> = dom.children(sp).map(|c| c.collect()).unwrap_or_default();
                for k in kids {
                    let _ = dom.remove_child(sp, k);
                }
                (sp, 0)
            } else if whole_table {
                if let Ok(Some(t)) = dom.child_at(start.0, start.1) {
                    let _ = dom.remove_child(start.0, t);
                }
                start
            } else if start != end {
                let c = delete_range(&mut dom, host, start, end, true);
                if table_structure_range { start } else { c }
            } else {
                start
            };
            let split_text = is_text(&dom, caret.0) && caret.1 > 0 && caret.1 < len(&dom, caret.0);
            let after = if newline {
                preserved_break_at(page, &mut dom, host, caret)
            } else if table_structure_range
                || (!is_text(&dom, caret.0)
                    && matches!(local(&dom, caret.0).as_str(), "table" | "tbody" | "thead" | "tfoot" | "tr"))
            {
                caret
            } else {
                let caret = whitespace::prepare_line_break(page, &mut dom, host, caret);
                let keep_point = whole_styled_span.is_some()
                    || (!is_text(&dom, caret.0)
                        && ((start != end && caret.0 == host)
                            || (caret.1 > 0
                                && dom.child_at(caret.0, caret.1 - 1).ok().flatten().is_some_and(|c| !is_block(&dom, c))
                                && dom.child_at(caret.0, caret.1).ok().flatten().is_some_and(|c| !is_block(&dom, c)))));
                if keep_point {
                    line_break_at_exact(&mut dom, host, caret, false)
                } else {
                    line_break_at(&mut dom, host, caret, false)
                }
            };
            whitespace::after_line_break(page, &mut dom, host, after, split_text);
            after
        };
        crate::edit_commands::inline_value::set_break_caret(page, (start, end), caret);
    });
}

fn preserved_break_at(page: &PageDom, dom: &mut Dom, host: NodeId, caret: Point) -> Point {
    let Some(point) = paragraph_point(dom, host, caret) else { return caret };
    let at_end = whitespace::at_line_end(page, dom, host, point);
    let display = page.layout().computed_style_value(dom, host, "display");
    let block_parent_display = {
        let blk = layout_block_of(page, dom, point.0, host);
        if blk != host {
            dom.parent_element(blk)
                .ok()
                .flatten()
                .map(|p| page.layout().computed_style_value(dom, p, "display"))
                .unwrap_or_default()
        } else {
            display.clone()
        }
    };
    if !in_text_only_element(dom, point.0)
        && (cannot_contain_paragraph(dom, host)
            || display == "inline"
            || (display.starts_with("inline-") && !matches!(display.as_str(), "inline-flex" | "inline-grid")))
    {
        // A preserved separator is a separate text node. Keep the caret at
        // the start of the following text or before the existing padding BR.
        let Ok(doc) = dom.node_document(host) else { return caret };
        let Ok(lf) = dom.create_text(doc, "\n") else { return caret };
        let Some(parent) = insert_break_node(dom, host, point, lf) else { return caret };
        if at_end {
            if let Ok(padding) = dom.create_text(doc, "\n") {
                let before = dom.next_sibling(lf).ok().flatten();
                let _ = dom.insert_before(parent, padding, before);
            }
        }
        return caret_after_break(dom, parent, lf);
    }
    // A padding BR in these editors already supplies the final empty line.
    let keep_padding = !is_text(dom, point.0) && plaintext_at(dom, point.0);
    if !in_text_only_element(dom, point.0)
        && (plaintext_at(dom, point.0)
            || matches!(
                block_parent_display.as_str(),
                "flex" | "inline-flex" | "grid" | "inline-grid"
            ))
    {
        let after = insert_at_point(dom, point, "\n", !keep_padding);
        if at_end {
            let has_br = next_in_block(dom, host, after.0)
                .is_some_and(|n| local(dom, n) == "br" && next_in_block(dom, host, n).is_none_or(|b| is_block(dom, b)));
            if !has_br {
                if let Ok(doc) = dom.node_document(host) {
                    if let Ok(br) = dom.create_element(doc, "br") {
                        let _ = insert_break_node(dom, host, after, br);
                    }
                }
            }
        }
        return after;
    }
    let after = insert_at_point(dom, point, if at_end { "\n\n" } else { "\n" }, !keep_padding);
    if at_end {
        (after.0, after.1.saturating_sub(1))
    } else {
        after
    }
}

/// In a plaintext editor with preserved newlines, typing text at the end of a
/// trailing newline removes the now-redundant padding `<br>` after the text.
fn consume_trailing_padding_br(page: &PageDom, dom: &mut Dom, host: NodeId, end: Point, part: &str, collapsed: bool) {
    if part.is_empty() || !is_text(dom, end.0) || end.1 != len(dom, end.0) {
        return;
    }
    let plaintext_lf = plaintext_at(dom, host)
        && crate::edit_commands::newlines_significant_in(page, dom, end.0)
        && dom.char_data(end.0).ok().is_some_and(|s| {
            s.strip_suffix(part).is_some_and(|head| {
                head.ends_with('\n')
                    || (head.is_empty()
                        && dom.prev_sibling(end.0).ok().flatten().is_some_and(|p| {
                            is_text(dom, p) && dom.char_data(p).ok().is_some_and(|t| t.ends_with('\n'))
                        }))
            })
        });
    let empty_line_br = collapsed
        && dom.char_data(end.0).ok() == Some(part)
        && dom.prev_sibling(end.0).ok().flatten().is_none_or(|p| {
            local(dom, p) == "br"
                || (is_text(dom, p) && dom.char_data(p).ok().is_some_and(|t| t.ends_with('\n')))
        });
    if !plaintext_lf && !empty_line_br {
        return;
    }
    if let Some(br) = next_in_block(dom, host, end.0) {
        if local(dom, br) == "br"
            && editing_host(dom, br) == Some(host)
            && next_in_block(dom, host, br).is_none_or(|n| is_block(dom, n))
        {
            let _ = dom.remove_node(br);
        }
    }
}

fn next_in_block(dom: &Dom, host: NodeId, node: NodeId) -> Option<NodeId> {
    let block = block_of(dom, node, host);
    let mut current = node;
    loop {
        if let Some(next) = dom.next_sibling(current).ok()? {
            if is_text(dom, next) && len(dom, next) == 0 {
                current = next;
                continue;
            }
            return Some(next);
        }
        current = dom.parent(current).ok()??;
        if current == host || current == block { return None; }
    }
}

fn line_break_at(dom: &mut Dom, host: NodeId, caret: Point, for_paragraph: bool) -> Point {
    let Some(caret) = paragraph_point(dom, host, caret) else { return caret };
    line_break_at_exact(dom, host, caret, for_paragraph)
}

fn line_break_at_exact(dom: &mut Dom, host: NodeId, caret: Point, for_paragraph: bool) -> Point {
    let Ok(doc) = dom.node_document(host) else { return caret };
    let Ok(br) = dom.create_element(doc, "br") else { return caret };
    let Some(parent) = insert_break_node(dom, host, caret, br) else { return caret };
    // Nothing follows on the line inside its block: a placeholder <br> keeps
    // the new line visible.
    let mut next = next_in_block(dom, host, br);
    while let Some(n) = next {
        if dom.node_type(n).ok() == Some(NodeType::Comment) {
            next = next_in_block(dom, host, n);
        } else {
            break;
        }
    }
    let pre_trailing_lf = for_paragraph
        && local(dom, parent) == "pre"
        && is_text(dom, caret.0)
        && caret.1 == len(dom, caret.0)
        && dom.char_data(caret.0).is_ok_and(|s| s.ends_with('\n'));
    if next.is_none_or(|n| is_block(dom, n) || local(dom, n) == "table") && !pre_trailing_lf {
        if let Ok(extra) = dom.create_element(doc, "br") {
            let after = dom.next_sibling(br).ok().flatten();
            let _ = dom.insert_before(parent, extra, after);
        }
    }
    caret_after_break(dom, parent, br)
}

fn insert_break_node(dom: &mut Dom, host: NodeId, caret: Point, node: NodeId) -> Option<NodeId> {
    let (parent, before) = if is_text(dom, caret.0) {
        let n = caret.0;
        let parent = dom.parent(n).ok().flatten().unwrap_or(host);
        let before = if caret.1 == 0 {
            Some(n)
        } else if caret.1 >= len(dom, n) {
            dom.next_sibling(n).ok().flatten()
        } else {
            dom.split_text(n, caret.1).ok()
        };
        (parent, before)
    } else {
        (caret.0, dom.child_at(caret.0, caret.1).ok().flatten())
    };
    dom.insert_before(parent, node, before).ok()?;
    Some(parent)
}

fn caret_after_break(dom: &Dom, parent: NodeId, node: NodeId) -> Point {
    match dom.next_sibling(node).ok().flatten() {
        Some(t) if is_text(dom, t) => (t, 0),
        _ => (parent, dom.index_in_parent(node).unwrap_or(0) + 1),
    }
}

/// Select all inside the host (Ctrl/Cmd+A).
pub fn select_all(page: &Rc<PageDom>, host: NodeId) {
    let (s, e) = {
        let dom = page.dom.borrow();
        let target = if dom.element(host).is_ok_and(|e| e.is_html() && &*e.name.local == "html") {
            dom.body(page.document()).ok().flatten().unwrap_or(host)
        } else {
            host
        };
        (host_start(&dom, target), host_end(&dom, target))
    };
    set_selection(page, s, e);
}

/// Find the first visible caret position without descending into atomic or
/// non-editable content. Empty wrappers do not supply a text position.
fn initial_caret(page: &PageDom, dom: &Dom, host: NodeId) -> Option<Point> {
    let layout = page.layout();
    let mut stack = vec![(host, dom.children(host).ok()?.enumerate())];
    while let Some((parent, children)) = stack.last_mut() {
        let Some((index, child)) = children.next() else {
            stack.pop();
            continue;
        };
        if is_text(dom, child) {
            let text = dom.char_data(child).ok()?;
            if text.is_empty() || layout.computed_style_value(dom, *parent, "visibility") == "hidden" {
                continue;
            }
            let mode = layout.computed_style_value(dom, *parent, "white-space-collapse");
            let skip = text.chars().take_while(|c| match mode.as_str() {
                "preserve" | "break-spaces" => false,
                "preserve-breaks" => matches!(c, ' ' | '\t'),
                _ => matches!(c, ' ' | '\t' | '\n' | '\r'),
            }).count();
            // All skipped characters occupy one byte and one UTF-16 unit.
            if skip < text.len() {
                return Some((child, skip as u32));
            }
        } else if dom.node_type(child).ok() == Some(NodeType::Element) {
            if layout.computed_style_value(dom, child, "display") == "none" {
                continue;
            }
            let noneditable = editable_attr(dom, child) == Some(false);
            if noneditable
                || !is_container(dom, child)
                || matches!(local(dom, child).as_str(), "button" | "select" | "textarea")
            {
                if layout.computed_style_value(dom, child, "visibility") != "hidden" {
                    // At a non-editable island, preceding empty wrappers
                    // share the caret position at the start of this container.
                    return Some((*parent, if noneditable { 0 } else { index as u32 }));
                }
            } else {
                stack.push((child, dom.children(child).ok()?.enumerate()));
            }
        }
    }
    None
}

/// Focusing a host without the selection inside puts the caret at its start.
pub fn caret_on_focus(page: &Rc<PageDom>, el: NodeId) {
    // As Chromium: focusing a text field (a textarea, or an input that takes typed text)
    // collapses the document's selection just before it, in its parent.
    let before_field = {
        let dom = page.dom.borrow();
        let field = dom.element(el).is_ok_and(|e| {
            e.is_html()
                && match &*e.name.local {
                    "textarea" => true,
                    "input" => matches!(
                        dom.input_type(el),
                        Ok(pyro_dom::forms::InputType::Text
                            | pyro_dom::forms::InputType::Search
                            | pyro_dom::forms::InputType::Url
                            | pyro_dom::forms::InputType::Tel
                            | pyro_dom::forms::InputType::Email
                            | pyro_dom::forms::InputType::Password
                            | pyro_dom::forms::InputType::Number)
                    ),
                    _ => false,
                }
        });
        let parent = dom.parent(el).ok().flatten().filter(|_| field);
        parent.and_then(|p| {
            let index = dom.children(p).ok()?.position(|c| c == el)?;
            Some((p, index as u32))
        })
    };
    if let Some(point) = before_field {
        set_selection(page, point, point);
        return;
    }
    let host = {
        let dom = page.dom.borrow();
        match editing_host(&dom, el) {
            Some(h) if h == el => h,
            _ => return,
        }
    };
    let inside = selection(page).is_some_and(|(a, _)| {
        let dom = page.dom.borrow();
        editing_host(&dom, a.0) == Some(host) || dom.contains(host, a.0).unwrap_or(false)
    });
    if !inside {
        let p = initial_caret(page, &page.dom.borrow(), host).unwrap_or((host, 0));
        set_selection(page, p, p);
    }
}

/// A primary press on editable content puts the caret at the end of the
/// pressed element's content (the click point within text is not modelled).
pub fn caret_on_press(page: &Rc<PageDom>, target: NodeId) {
    let p = {
        let dom = page.dom.borrow();
        if editing_host(&dom, target).is_none() {
            return;
        }
        deep_backward(&dom, (target, len(&dom, target)))
    };
    set_selection(page, p, p);
}

/// Shift + press in editable content extends the selection from its anchor to where a plain press would put the caret
/// (the end of the pressed element's content); false (nothing done) when the selection is not in the pressed
/// element's editing host, so the press places a caret instead.
pub fn extend_on_press(page: &Rc<PageDom>, target: NodeId) -> bool {
    let Some((anchor, _)) = selection(page) else { return false };
    let focus = {
        let dom = page.dom.borrow();
        let Some(host) = editing_host(&dom, target) else { return false };
        if editing_host(&dom, anchor.0) != Some(host) {
            return false;
        }
        deep_backward(&dom, (target, len(&dom, target)))
    };
    set_selection(page, anchor, focus);
    true
}

/// The caret a press at viewport (x, y) puts in editable content: the
/// character boundary nearest to the point in the pressed element's laid-out
/// text, else the end of its content.
pub(crate) fn caret_at_point(page: &Rc<PageDom>, target: NodeId, x: f64, y: f64) -> Option<Point> {
    let dom = page.dom.borrow();
    editing_host(&dom, target)?;
    let layout = page.layout();
    let hit = layout.caret_from_point(&dom, target, x, y, &|_| true);
    Some(match hit {
        Some((node, offset, _)) if editing_host(&dom, node).is_some() => (node, offset),
        _ => deep_backward(&dom, (target, len(&dom, target))),
    })
}
