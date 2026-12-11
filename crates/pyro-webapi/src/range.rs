//! Range, StaticRange, OpaqueRange and Selection. Range boundary points are live:
//! `pyro_dom::live_range` adjusts them as the tree changes. A node from another
//! page's `Dom` can't be a boundary point here: comparison methods treat it as
//! a different root, the setters report NotSupportedError.

use std::rc::Rc;

use pyro_dom::live_range::{LiveRange, Point};
use pyro_dom::{position, Dom, NodeId, NodeType};
use pyro_js::{Args, ClassDef, JsClass, JsError, JsResult, NoParent, Object, Scope, Value};

use crate::collections::NodeHold;
use crate::editing;
use crate::node::{node_arg, wrap_node, Node};
use crate::page::PageDom;
use crate::util::*;

/// A live range and the node references its boundary points hold. Shared by
/// the Range wrappers over it and, while it is the selection's range, by the
/// document selection (`crate::editing`).
pub(crate) struct RangeOwner {
    pub(crate) page: Rc<PageDom>,
    pub(crate) live: Rc<LiveRange>,
}

impl RangeOwner {
    /// A range from `start` to `end` (in tree order).
    pub(crate) fn new(page: &Rc<PageDom>, start: Point, end: Point) -> JsResult<Rc<RangeOwner>> {
        let mut dom = page.dom.borrow_mut();
        let live = dom.new_live_range(start.0).js()?;
        let owner = Rc::new(RangeOwner { page: page.clone(), live });
        let set = dom.set_live_range(&owner.live, start, end).js();
        // Dropping the owner releases nodes: not while the DOM is borrowed.
        drop(dom);
        set.map(|()| owner)
    }

    /// Converts a `StaticRange` to a live `RangeOwner`, throwing `IndexSizeError` /
    /// `InvalidNodeTypeError` when its boundary points are not valid for a live `Range`
    /// (matching Blink's `InputEvent` constructor validation for `targetRanges`).
    pub(crate) fn from_static(data: &StaticRangeData) -> JsResult<Rc<RangeOwner>> {
        let (start, end) = data.points();
        let end = {
            let dom = data.start.page.dom.borrow();
            check_point(&dom, start.0, start.1)?;
            check_point(&dom, end.0, end.1)?;
            let same_root = dom.root_node(start.0, false).js()? == dom.root_node(end.0, false).js()?;
            if !same_root || compare_points_in(&dom, start, end)? > 0 { start } else { end }
        };
        Self::new(&data.start.page, start, end)
    }
}

impl Drop for RangeOwner {
    fn drop(&mut self) {
        self.page.release_node(self.live.start().0);
        self.page.release_node(self.live.end().0);
    }
}

pub struct RangeData {
    page: Rc<PageDom>,
    live: Rc<LiveRange>,
    owner: Rc<RangeOwner>,
}

impl RangeData {
    fn page(&self) -> Rc<PageDom> {
        self.page.clone()
    }
    pub fn new(page: &Rc<PageDom>, node: NodeId) -> JsResult<RangeData> {
        Ok(RangeData::from_owner(RangeOwner::new(page, (node, 0), (node, 0))?))
    }
    pub(crate) fn from_owner(owner: Rc<RangeOwner>) -> RangeData {
        RangeData { page: owner.page.clone(), live: owner.live.clone(), owner }
    }
    /// The live range, as a custom highlight keeps it (`crate::highlights`).
    pub(crate) fn owner(&self) -> Rc<RangeOwner> {
        self.owner.clone()
    }
}

fn node_length_in(dom: &Dom, n: NodeId) -> JsResult<u32> {
    Ok(match dom.node_type(n).js()? {
        NodeType::DocumentType => 0,
        NodeType::Text | NodeType::Comment | NodeType::CDataSection | NodeType::ProcessingInstruction => {
            dom.char_length(n).js()?
        }
        _ => dom.child_count(n).js()?,
    })
}

fn node_length(page: &PageDom, n: NodeId) -> JsResult<u32> {
    node_length_in(&page.dom.borrow(), n)
}

fn is_char_data(dom: &Dom, n: NodeId) -> JsResult<bool> {
    Ok(matches!(
        dom.node_type(n).js()?,
        NodeType::Text | NodeType::Comment | NodeType::CDataSection | NodeType::ProcessingInstruction
    ))
}

/// Compares boundary points (DOM "position of a boundary point"): -1, 0, 1.
fn compare_points(page: &PageDom, a: Point, b: Point) -> JsResult<i8> {
    let dom = page.dom.borrow();
    compare_points_in(&dom, a, b)
}

pub(crate) fn compare_points_in(dom: &Dom, a: Point, b: Point) -> JsResult<i8> {
    if a.0 == b.0 {
        return Ok(a.1.cmp(&b.1) as i8);
    }
    let pos = dom.compare_document_position(a.0, b.0).js()?;
    if pos & position::CONTAINED_BY != 0 {
        // b inside a: find child of a containing b.
        let mut child = b.0;
        while dom.parent(child).js()? != Some(a.0) {
            child = dom.parent(child).js()?.ok_or_else(|| JsError::Type("broken tree".into()))?;
        }
        let idx = dom.index_in_parent(child).js()?;
        return Ok(if idx < a.1 { 1 } else { -1 });
    }
    if pos & position::CONTAINS != 0 {
        return Ok(-compare_points_in(dom, b, a)?);
    }
    // b follows a (without containment) => a before b.
    Ok(if pos & position::PRECEDING != 0 { 1 } else { -1 })
}

/// Boundary point comparison for the document selection (`crate::editing`).
pub(crate) fn compare_boundary_points(page: &PageDom, a: Point, b: Point) -> JsResult<i8> {
    compare_points(page, a, b)
}

pub(crate) fn compare_boundary_points_dom(dom: &Dom, a: Point, b: Point) -> i8 {
    compare_points_in(dom, a, b).unwrap_or(0)
}

/// A Node argument: `None` when it lives in another page's `Dom`.
fn local_node(s: &Scope<'_>, page: &PageDom, v: Value<'_>, what: &str) -> JsResult<Option<NodeId>> {
    let n = s
        .unwrap::<Node>(v)
        .ok_or_else(|| JsError::Type(format!("Failed to execute '{what}': parameter is not of type 'Node'.").into()))?;
    Ok(Rc::ptr_eq(&n.page().dom, &page.dom).then_some(n.id))
}

fn boundary_node(s: &Scope<'_>, page: &PageDom, v: Value<'_>, what: &str) -> JsResult<NodeId> {
    local_node(s, page, v, what)?
        .ok_or_else(|| JsError::dom("NotSupportedError", "The node provided belongs to another page."))
}

/// Doctype and offset checks every method taking a boundary point shares.
fn check_point(dom: &Dom, node: NodeId, offset: u32) -> JsResult<()> {
    if dom.node_type(node).js()? == NodeType::DocumentType {
        return Err(JsError::dom("InvalidNodeTypeError", "The node provided is a doctype."));
    }
    if offset > node_length_in(dom, node)? {
        return Err(JsError::dom("IndexSizeError", format!("There is no child at offset {offset}.")));
    }
    Ok(())
}

fn set_boundary(r: &RangeData, s: &Scope<'_>, a: &Args<'_>, start: bool) -> JsResult<()> {
    a.require(2, if start { "Range.setStart" } else { "Range.setEnd" })?;
    let node = boundary_node(s, &r.page, a.get(0), "Range")?;
    let offset = to_u32(a.get(1))?;
    set_point(r, node, offset, start)
}

fn set_point(r: &RangeData, node: NodeId, offset: u32, start: bool) -> JsResult<()> {
    let p = (node, offset);
    let (s, e, same_root, is_selected, in_doc) = {
        let dom = r.page.dom.borrow();
        check_point(&dom, node, offset)?;
        let (s, e) = (r.live.start(), r.live.end());
        let other = if start { e } else { s };
        let same_root = dom.root_node(node, false).js()? == dom.root_node(other.0, false).js()?;
        let is_selected = r.page.selection.borrow().as_ref().is_some_and(|sel| Rc::ptr_eq(&sel.range, &r.owner));
        let in_doc = dom.is_connected(node).unwrap_or(false) && dom.node_document(node).ok() == Some(r.page.document());
        (s, e, same_root, is_selected, in_doc)
    };
    if !same_root && is_selected && in_doc {
        let mut slot = r.page.selection.borrow_mut();
        if let Some(sel) = slot.as_mut() {
            let (cs, ce) = sel.composed.as_ref().map_or((s, e), |c| (c.live.start(), c.live.end()));
            let (new_s, new_e) = {
                let dom = r.page.dom.borrow();
                if start {
                    let end = if composed_order(&dom, p, ce)? > 0 { p } else { ce };
                    (p, end)
                } else {
                    let begin = if composed_order(&dom, p, cs)? < 0 { p } else { cs };
                    (begin, p)
                }
            };
            if let Some(composed) = sel.composed.as_ref() {
                r.page.dom.borrow_mut().set_live_range(&composed.live, new_s, new_e).js()?;
            } else if let Ok(composed) = RangeOwner::new(&r.page, new_s, new_e) {
                composed.live.track_shadow_host_removal();
                sel.composed = Some(composed);
            }
            sel.cross_tree = true;
        }
    }
    let mut dom = r.page.dom.borrow_mut();
    // Moving one end past the other, or to another tree, collapses onto it.
    if start {
        let end = if !same_root || compare_points_in(&dom, p, e)? > 0 { p } else { e };
        dom.set_live_range(&r.live, p, end).js()
    } else {
        let begin = if !same_root || compare_points_in(&dom, p, s)? < 0 { p } else { s };
        dom.set_live_range(&r.live, begin, p).js()
    }
}

fn points(r: &RangeData) -> (NodeId, u32, NodeId, u32) {
    let (s, e) = (r.live.start(), r.live.end());
    (s.0, s.1, e.0, e.1)
}

/// Sets both endpoints of a range atomically; when it backs the active selection,
/// clears cross-tree state and syncs the composed selection range within its single tree.
fn set_range_endpoints(r: &RangeData, start: Point, end: Point) -> JsResult<()> {
    let (is_selected, in_shadow, in_doc) = {
        let dom = r.page.dom.borrow();
        let is_selected = r.page.selection.borrow().as_ref().is_some_and(|sel| Rc::ptr_eq(&sel.range, &r.owner));
        let in_shadow = dom.root_node(start.0, false).js()? != r.page.document();
        let in_doc = dom.is_connected(start.0).unwrap_or(false) && dom.node_document(start.0).ok() == Some(r.page.document());
        (is_selected, in_shadow, in_doc)
    };
    if is_selected && in_doc {
        let mut slot = r.page.selection.borrow_mut();
        if let Some(sel) = slot.as_mut() {
            sel.cross_tree = false;
            if in_shadow {
                if let Some(composed) = sel.composed.as_ref() {
                    r.page.dom.borrow_mut().set_live_range(&composed.live, start, end).js()?;
                } else if let Ok(composed) = RangeOwner::new(&r.page, start, end) {
                    composed.live.track_shadow_host_removal();
                    sel.composed = Some(composed);
                }
            } else {
                sel.composed = None;
            }
        }
    }
    r.page.dom.borrow_mut().set_live_range(&r.live, start, end).js()
}

fn before_after(r: &RangeData, s: &Scope<'_>, a: &Args<'_>, start: bool, after: bool) -> JsResult<()> {
    a.require(1, "Range")?;
    let node = boundary_node(s, &r.page, a.get(0), "Range")?;
    let (parent, idx) = {
        let dom = r.page.dom.borrow();
        let p =
            dom.parent(node).js()?.ok_or_else(|| JsError::dom("InvalidNodeTypeError", "The node has no parent."))?;
        (p, dom.index_in_parent(node).js()?)
    };
    set_point(r, parent, if after { idx + 1 } else { idx }, start)
}

/// Render just the selected cells, retaining empty column positions. Lists
/// and other block content provide line breaks in place of a cell separator.
fn selected_table_text(page: &PageDom, dom: &Dom, start: Point, end: Point) -> Option<String> {
    use crate::editing;
    let whole = (start.0 == end.0 && end.1.checked_sub(start.1) == Some(1))
        .then(|| dom.child_at(start.0, start.1).ok().flatten()).flatten()
        .filter(|&n| dom.element(n).is_ok_and(|el| el.is_html() && &**el.local_name() == "table"));
    let table = if let Some(table) = whole { table } else {
        let first = editing::enclosing_html(dom, start.0, &["table"])?;
        if editing::enclosing_html(dom, end.0, &["table"]) != Some(first)
            || editing::enclosing_html(dom, start.0, &["td", "th"]) == editing::enclosing_html(dom, end.0, &["td", "th"]) {
            return None;
        }
        first
    };
    let layout = page.layout();
    if !matches!(layout.computed_style_value(dom, table, "display").as_str(), "table" | "inline-table") { return None; }
    let mut out = String::new();
    if whole.is_some() && dom.prev_sibling(table).ok()?.is_some() { out.push('\n'); }
    let mut previous = None;
    for cell in dom.descendants(table).ok()? {
        if !dom.element(cell).is_ok_and(|el| el.is_html() && matches!(&**el.local_name(), "td" | "th")) { continue; }
        if editing::enclosing_html(dom, cell, &["table"]) != Some(table) { continue; }
        if compare_boundary_points_dom(dom, (cell, editing::len(dom, cell)), start) < 0
            || compare_boundary_points_dom(dom, (cell, 0), end) > 0 { continue; }
        let row = dom.parent_element(cell).ok()??;
        if layout.computed_style_value(dom, cell, "display") != "table-cell"
            || !editing::rendered(page, dom, row) { continue; }
        let visible = editing::rendered(page, dom, cell);
        let first = dom.first_child(cell).ok()?;
        let last = dom.last_child(cell).ok()?;
        let block_child = |n| dom.element(n).is_ok() &&
            matches!(layout.computed_style_value(dom, n, "display").as_str(), "block" | "table" | "list-item");
        if let Some((prior_row, breaks)) = previous {
            if prior_row != row || breaks > 0 {
                if !out.ends_with('\n') { out.push('\n'); }
                if breaks == 2 { out.push('\n'); }
            } else {
                out.push('\t');
                if visible && first.is_some_and(block_child) { out.push('\n'); }
            }
        }
        if visible {
            // Interior cells use the same rendered contents as innerText.
            if !dom.contains(cell, start.0).ok()? && !dom.contains(cell, end.0).ok()? {
                out.push_str(&dom.inner_text(layout.style(), cell).ok()?);
            } else {
                for node in dom.descendants(cell).ok()? {
                    if !editing::is_text(dom, node) || !editing::rendered(page, dom, node) { continue; }
                    let len = editing::len(dom, node);
                    if compare_boundary_points_dom(dom, (node, len), start) <= 0
                        || compare_boundary_points_dom(dom, (node, 0), end) >= 0 { continue; }
                    let from = if node == start.0 { start.1 } else { 0 };
                    let to = if node == end.0 { end.1 } else { len };
                    out.push_str(&dom.substring_data(node, from, to.saturating_sub(from)).ok()?);
                }
            }
        }
        let breaks = if visible && last.is_some_and(block_child) {
            if last.is_some_and(|n| editing::local(dom, n) == "p") { 2 } else { 1 }
        } else if visible && last.is_some_and(|n| editing::local(dom, n) == "br") { 1 } else { 0 };
        previous = Some((row, breaks));
    }
    if whole.is_some() { out.push('\n'); }
    Some(out)
}

/// Text content of the range (Range.toString()).
fn rendered_pieces(dom: &Dom, root: NodeId, (sn, so): Point, (en, eo): Point) -> JsResult<rustc_hash::FxHashMap<NodeId, String>> {
    let mut pieces = rustc_hash::FxHashMap::default();
    for n in std::iter::once(root).chain(dom.descendants(root).js()?) {
        match dom.node_type(n) {
            Ok(NodeType::Text | NodeType::CDataSection) => {
                let len = dom.char_length(n).js()?;
                if compare_points_in(dom, (n, len), (sn, so))? <= 0 || compare_points_in(dom, (n, 0), (en, eo))? >= 0 {
                    continue;
                }
                let start = if n == sn { so } else { 0 };
                let end = if n == en { eo } else { len };
                pieces.insert(n, dom.substring_data(n, start, end.saturating_sub(start)).js()?);
            }
            // A `<br>` the range contains is a line break of the selected text.
            Ok(NodeType::Element) if dom.element(n).is_ok_and(|e| &*e.name.local == "br") => {
                if compare_points_in(dom, (n, 0), (sn, so))? > 0 && compare_points_in(dom, (n, 0), (en, eo))? < 0 {
                    pieces.insert(n, String::new());
                }
            }
            _ => {}
        }
    }
    Ok(pieces)
}

pub(crate) fn clipboard_text(page: &PageDom, start: Point, end: Point) -> String {
    let rendered = {
        let dom = page.dom.borrow();
        let Ok(root) = dom.root_node(start.0, false) else { return String::new() };
        if dom.root_node(end.0, false).ok() != Some(root) {
            return String::new();
        }
        if matches!(dom.node_type(root), Ok(NodeType::Document)) {
            if let Some(text) = selected_table_text(page, &dom, start, end) {
                Some(text)
            } else if let Ok(pieces) = rendered_pieces(&dom, root, start, end) {
                dom.rendered_clipboard_text(page.layout().style(), root, &pieces).ok()
            } else {
                None
            }
        } else {
            None
        }
    };
    rendered.unwrap_or_else(|| crate::edit_commands::selection_text(page, start, end))
}

fn range_text(r: &RangeData, rendered: bool) -> JsResult<String> {
    let page = r.page();
    let (sn, so, en, eo) = points(r);
    let dom = page.dom.borrow();
    let root = dom.root_node(sn, false).js()?;
    if root != dom.root_node(en, false).js()? {
        return Ok(String::new());
    }
    if rendered {
        if let Some(text) = selected_table_text(&page, &dom, (sn, so), (en, eo)) { return Ok(text); }
    }
    // Selection.toString of a document (outside shadow trees, which the rendered text walk does not
    // enter): the text as rendered, as Chrome's text iterator gives it (collapsed white space, line
    // breaks between blocks, no script/style/hidden/`content-visibility`-skipped/inert/
    // `user-select: none` text). The range only says which part of which Text node is selected.
    if rendered && matches!(dom.node_type(root), Ok(NodeType::Document)) {
        if (sn, so) == (en, eo) {
            return Ok(String::new());
        }
        let pieces = rendered_pieces(&dom, root, (sn, so), (en, eo))?;
        return dom.rendered_range_text(page.layout().style(), root, &pieces).js();
    }
    let mut out = String::new();
    for n in std::iter::once(root).chain(dom.descendants(root).js()?) {
        if !matches!(dom.node_type(n), Ok(NodeType::Text | NodeType::CDataSection)) {
            continue;
        }
        // Rendered text (Selection.toString) leaves out what is inert: it cannot be selected.
        if rendered && dom.parent_element(n).ok().flatten().is_some_and(|p| page.layout().style().is_inert(&dom, p)) {
            continue;
        }
        let len = dom.char_length(n).js()?;
        // A text node contributes only where its interval intersects the range;
        // compare_points handles offsets into ancestor containers at any depth.
        if compare_points(&page, (n, len), (sn, so))? <= 0 || compare_points(&page, (n, 0), (en, eo))? >= 0 {
            continue;
        }
        let start = if n == sn { so } else { 0 };
        let end = if n == en { eo } else { len };
        if rendered && start == 0 && end == len {
            if let Some(character) = dom.math_auto_text(page.layout().style(), n) {
                out.push(character);
                continue;
            }
        }
        out.push_str(&dom.substring_data(n, start, end.saturating_sub(start)).js()?);
    }
    Ok(out)
}

// ----- content methods (DOM "clone the contents", "extract", "delete") -----

pub(crate) fn common_ancestor(dom: &Dom, a: NodeId, b: NodeId) -> JsResult<NodeId> {
    let mut cur = Some(a);
    while let Some(c) = cur {
        if dom.contains(c, b).js()? {
            return Ok(c);
        }
        cur = dom.parent(c).js()?;
    }
    Err(JsError::dom("InvalidStateError", "The range's boundary points are in different trees."))
}

/// How a range's common ancestor's children relate to it.
struct Parts {
    first_partial: Option<NodeId>,
    contained: Vec<NodeId>,
    last_partial: Option<NodeId>,
}

fn partition(dom: &Dom, s: Point, e: Point) -> JsResult<Parts> {
    let common = common_ancestor(dom, s.0, e.0)?;
    let child_of_common = |mut n: NodeId| -> JsResult<NodeId> {
        while let Some(p) = dom.parent(n).js()? {
            if p == common {
                break;
            }
            n = p;
        }
        Ok(n)
    };
    let first_partial = if dom.contains(s.0, e.0).js()? { None } else { Some(child_of_common(s.0)?) };
    let last_partial = if dom.contains(e.0, s.0).js()? { None } else { Some(child_of_common(e.0)?) };
    // Contained children are exactly those strictly between the partially
    // contained ones or, without one, from or up to the boundary offset.
    let mut cur = match first_partial {
        Some(f) => dom.next_sibling(f).js()?,
        None => dom.child_at(common, s.1).js()?,
    };
    let stop = match last_partial {
        Some(l) => Some(l),
        None => dom.child_at(common, e.1).js()?,
    };
    let mut contained = Vec::new();
    while let Some(c) = cur {
        if Some(c) == stop {
            break;
        }
        contained.push(c);
        cur = dom.next_sibling(c).js()?;
    }
    Ok(Parts { first_partial, contained, last_partial })
}

/// A copy of `node` holding only `from..to` of its character data.
fn clone_substring(dom: &mut Dom, node: NodeId, from: u32, to: u32) -> JsResult<NodeId> {
    let data = dom.substring_data(node, from, to - from).js()?;
    let clone = dom.clone_node(node, false, None).js()?;
    dom.set_char_data(clone, &data).js()?;
    Ok(clone)
}

/// "Clone the contents" or, with `extract`, "extract" of `s..e`, leaving
/// the boundary points to the caller.
pub(crate) fn contents(dom: &mut Dom, s: Point, e: Point, extract: bool) -> JsResult<NodeId> {
    let doc = dom.node_document(s.0).js()?;
    let frag = dom.create_fragment(doc).js()?;
    if s == e {
        return Ok(frag);
    }
    if s.0 == e.0 && is_char_data(dom, s.0)? {
        let clone = clone_substring(dom, s.0, s.1, e.1)?;
        dom.append_child(frag, clone).js()?;
        if extract {
            dom.replace_data(s.0, s.1, e.1 - s.1, "").js()?;
        }
        return Ok(frag);
    }
    let parts = partition(dom, s, e)?;
    for &c in &parts.contained {
        if dom.node_type(c).js()? == NodeType::DocumentType {
            return Err(JsError::dom("HierarchyRequestError", "The range contains a doctype."));
        }
    }
    if let Some(f) = parts.first_partial {
        let len = node_length_in(dom, f)?;
        if is_char_data(dom, f)? {
            let clone = clone_substring(dom, f, s.1, len)?;
            dom.append_child(frag, clone).js()?;
            if extract {
                dom.replace_data(f, s.1, len - s.1, "").js()?;
            }
        } else {
            let clone = dom.clone_node(f, false, None).js()?;
            dom.append_child(frag, clone).js()?;
            let sub = contents(dom, s, (f, len), extract)?;
            dom.append_child(clone, sub).js()?;
        }
    }
    for c in parts.contained {
        let moved = if extract { c } else { dom.clone_node(c, true, None).js()? };
        dom.append_child(frag, moved).js()?;
    }
    if let Some(l) = parts.last_partial {
        if is_char_data(dom, l)? {
            let clone = clone_substring(dom, l, 0, e.1)?;
            dom.append_child(frag, clone).js()?;
            if extract {
                dom.replace_data(l, 0, e.1, "").js()?;
            }
        } else {
            let clone = dom.clone_node(l, false, None).js()?;
            dom.append_child(frag, clone).js()?;
            let sub = contents(dom, (l, 0), e, extract)?;
            dom.append_child(clone, sub).js()?;
        }
    }
    Ok(frag)
}

/// Where extract and delete collapse the range to, computed up front.
fn collapse_point(dom: &Dom, s: Point, e: Point) -> JsResult<Point> {
    if dom.contains(s.0, e.0).js()? {
        return Ok(s);
    }
    let mut reference = s.0;
    while let Some(p) = dom.parent(reference).js()? {
        if dom.contains(p, e.0).js()? {
            return Ok((p, dom.index_in_parent(reference).js()? + 1));
        }
        reference = p;
    }
    Err(JsError::dom("InvalidStateError", "The range's boundary points are in different trees."))
}

/// Nodes contained in `s..e` whose parent is not, in tree order.
fn contained_roots(dom: &Dom, s: Point, e: Point, out: &mut Vec<NodeId>) -> JsResult<()> {
    let parts = partition(dom, s, e)?;
    if let Some(f) = parts.first_partial.filter(|&f| !is_char_data(dom, f).unwrap_or(true)) {
        contained_roots(dom, s, (f, node_length_in(dom, f)?), out)?;
    }
    out.extend(parts.contained);
    if let Some(l) = parts.last_partial.filter(|&l| !is_char_data(dom, l).unwrap_or(true)) {
        contained_roots(dom, (l, 0), e, out)?;
    }
    Ok(())
}

/// "Delete the contents" of `s..e`; returns the point to collapse to.
pub(crate) fn delete_contents(dom: &mut Dom, s: Point, e: Point) -> JsResult<Point> {
    if s == e {
        return Ok(s);
    }
    if s.0 == e.0 && is_char_data(dom, s.0)? {
        dom.replace_data(s.0, s.1, e.1 - s.1, "").js()?;
        return Ok(s);
    }
    let to = collapse_point(dom, s, e)?;
    let mut nodes = Vec::new();
    contained_roots(dom, s, e, &mut nodes)?;
    if is_char_data(dom, s.0)? {
        dom.replace_data(s.0, s.1, u32::MAX, "").js()?;
    }
    for n in nodes {
        dom.remove_node(n).js()?;
    }
    if is_char_data(dom, e.0)? {
        dom.replace_data(e.0, 0, e.1, "").js()?;
    }
    Ok(to)
}

fn extract(r: &RangeData, dom: &mut Dom) -> JsResult<NodeId> {
    let (s, e) = (r.live.start(), r.live.end());
    let to = collapse_point(dom, s, e)?;
    let frag = contents(dom, s, e, true)?;
    dom.set_live_range(&r.live, to, to).js()?;
    Ok(frag)
}

fn insert_node(r: &RangeData, dom: &mut Dom, node: NodeId) -> JsResult<()> {
    let start = r.live.start();
    let ty = dom.node_type(start.0).js()?;
    let is_text = matches!(ty, NodeType::Text | NodeType::CDataSection);
    if matches!(ty, NodeType::ProcessingInstruction | NodeType::Comment)
        || (is_text && dom.parent(start.0).js()?.is_none())
        || start.0 == node
    {
        return Err(JsError::dom("HierarchyRequestError", "The range's start can't take this node."));
    }
    let mut reference = if is_text { Some(start.0) } else { dom.child_at(start.0, start.1).js()? };
    let parent = match reference {
        Some(c) => dom.parent(c).js()?.ok_or_else(|| JsError::Type("broken tree".into()))?,
        None => start.0,
    };
    dom.check_pre_insert(parent, node, reference).js()?;
    if is_text {
        reference = Some(dom.split_text(start.0, start.1).js()?);
    }
    if reference == Some(node) {
        reference = dom.next_sibling(node).js()?;
    }
    dom.remove_node(node).js()?;
    let at = match reference {
        Some(c) => dom.index_in_parent(c).js()?,
        None => node_length_in(dom, parent)?,
    };
    let count = if dom.node_type(node).js()? == NodeType::DocumentFragment { dom.child_count(node).js()? } else { 1 };
    dom.insert_before(parent, node, reference).js()?;
    let (s, e) = (r.live.start(), r.live.end());
    if s == e {
        dom.set_live_range(&r.live, s, (parent, at + count)).js()?;
    }
    Ok(())
}

fn surround_contents(r: &RangeData, dom: &mut Dom, new_parent: NodeId) -> JsResult<()> {
    let (s, e) = (r.live.start(), r.live.end());
    for (from, other) in [(s.0, e.0), (e.0, s.0)] {
        let mut cur = Some(from);
        while let Some(c) = cur {
            if dom.contains(c, other).js()? {
                break;
            }
            if dom.node_type(c).js()? != NodeType::Text && dom.node_type(c).js()? != NodeType::CDataSection {
                return Err(JsError::dom("InvalidStateError", "The range partially contains a non-Text node."));
            }
            cur = dom.parent(c).js()?;
        }
    }
    if matches!(
        dom.node_type(new_parent).js()?,
        NodeType::Document | NodeType::DocumentType | NodeType::DocumentFragment
    ) {
        return Err(JsError::dom("InvalidNodeTypeError", "The node provided can't surround a range."));
    }
    let frag = extract(r, dom)?;
    if dom.child_count(new_parent).js()? > 0 {
        dom.replace_all(new_parent, None).js()?;
    }
    insert_node(r, dom, new_parent)?;
    dom.append_child(new_parent, frag).js()?;
    let parent =
        dom.parent(new_parent).js()?.ok_or_else(|| JsError::dom("InvalidNodeTypeError", "The node has no parent."))?;
    let i = dom.index_in_parent(new_parent).js()?;
    dom.set_live_range(&r.live, (parent, i), (parent, i + 1)).js()
}

fn wrong_document() -> JsError {
    JsError::dom("WrongDocumentError", "The node provided and this range have different roots.")
}

pub struct Range;
impl JsClass for Range {
    const NAME: &'static str = "Range";
    type Data = RangeData;
    type Parent = AbstractRange;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|_d: &RangeData| &());
        def.constructor(0, |s, nt, _a| {
            let page = crate::target::page_of(s)?;
            let doc = page.document();
            s.wrap_new::<Range>(RangeData::new(&page, doc)?, nt, None)
        });
        for (n, v) in [("START_TO_START", 0.0), ("START_TO_END", 1.0), ("END_TO_END", 2.0), ("END_TO_START", 3.0)] {
            def.constant(n, v);
        }
        def.getter("commonAncestorContainer", |s, r| {
            let page = r.page();
            let (sn, _, en, _) = points(r);
            let c = common_ancestor(&page.dom.borrow(), sn, en)?;
            Ok(wrap_node(s, &page, c)?.value())
        });
        def.method("setStart", 2, |s, r, a| set_boundary(r, s, &a, true).map(|_| s.undefined()));
        def.method("setEnd", 2, |s, r, a| set_boundary(r, s, &a, false).map(|_| s.undefined()));
        def.method("setStartBefore", 1, |s, r, a| before_after(r, s, &a, true, false).map(|_| s.undefined()));
        def.method("setStartAfter", 1, |s, r, a| before_after(r, s, &a, true, true).map(|_| s.undefined()));
        def.method("setEndBefore", 1, |s, r, a| before_after(r, s, &a, false, false).map(|_| s.undefined()));
        def.method("setEndAfter", 1, |s, r, a| before_after(r, s, &a, false, true).map(|_| s.undefined()));
        def.method("selectNode", 1, |s, r, a| {
            a.require(1, "Range.selectNode")?;
            let node = boundary_node(s, &r.page, a.get(0), "Range.selectNode")?;
            let (parent, idx) = {
                let dom = r.page.dom.borrow();
                let p =
                    dom.parent(node).js()?.ok_or_else(|| JsError::dom("InvalidNodeTypeError", "The node has no parent."))?;
                (p, dom.index_in_parent(node).js()?)
            };
            set_range_endpoints(r, (parent, idx), (parent, idx + 1))?;
            Ok(s.undefined())
        });
        def.method("selectNodeContents", 1, |s, r, a| {
            a.require(1, "Range.selectNodeContents")?;
            let node = boundary_node(s, &r.page, a.get(0), "Range.selectNodeContents")?;
            if r.page.dom.borrow().node_type(node).js()? == NodeType::DocumentType {
                return Err(JsError::dom("InvalidNodeTypeError", "The node provided is a doctype."));
            }
            let len = node_length(&r.page, node)?;
            set_range_endpoints(r, (node, 0), (node, len))?;
            Ok(s.undefined())
        });
        def.method("collapse", 0, |s, r, a| {
            let (start, end) = (r.live.start(), r.live.end());
            let p = if a.get(0).to_bool() { start } else { end };
            set_range_endpoints(r, p, p)?;
            Ok(s.undefined())
        });
        def.method("cloneRange", 0, |s, r, _a| {
            let d = RangeData::new(&r.page, r.live.start().0)?;
            r.page.dom.borrow_mut().set_live_range(&d.live, r.live.start(), r.live.end()).js()?;
            Ok(s.wrap::<Range>(d, None)?.value())
        });
        def.pure_method("toString", 0, |s, r, _a| Ok(s.string(&range_text(r, false)?)));
        def.method("detach", 0, |s, _r, _a| Ok(s.undefined()));
        def.pure_method("compareBoundaryPoints", 2, |s, r, a| {
            a.require(2, "Range.compareBoundaryPoints")?;
            // WebIDL `unsigned short`.
            let how = to_u32(a.get(0))? & 0xffff;
            let other = s
                .unwrap::<Range>(a.get(1))
                .ok_or_else(|| JsError::Type("parameter 2 is not of type 'Range'.".into()))?;
            if how > 3 {
                return Err(JsError::dom("NotSupportedError", "The comparison method provided is invalid."));
            }
            let dom = r.page.dom.borrow();
            if other.page.id() != r.page.id()
                || dom.root_node(r.live.start().0, false).js()? != dom.root_node(other.live.start().0, false).js()?
            {
                return Err(JsError::dom("WrongDocumentError", "The two ranges have different roots."));
            }
            let (x, y) = match how {
                0 => (r.live.start(), other.live.start()),
                1 => (r.live.end(), other.live.start()),
                2 => (r.live.end(), other.live.end()),
                _ => (r.live.start(), other.live.end()),
            };
            Ok(s.number(compare_points_in(&dom, x, y)? as f64))
        });
        def.pure_method("comparePoint", 2, |s, r, a| {
            a.require(2, "Range.comparePoint")?;
            let node = local_node(s, &r.page, a.get(0), "Range.comparePoint")?;
            let off = to_u32(a.get(1))?;
            let node = node.ok_or_else(wrong_document)?;
            let dom = r.page.dom.borrow();
            if dom.root_node(node, false).js()? != dom.root_node(r.live.start().0, false).js()? {
                return Err(wrong_document());
            }
            check_point(&dom, node, off)?;
            Ok(s.number(if compare_points_in(&dom, (node, off), r.live.start())? < 0 {
                -1.0
            } else if compare_points_in(&dom, (node, off), r.live.end())? > 0 {
                1.0
            } else {
                0.0
            }))
        });
        def.pure_method("isPointInRange", 2, |s, r, a| {
            a.require(2, "Range.isPointInRange")?;
            let node = local_node(s, &r.page, a.get(0), "Range.isPointInRange")?;
            let off = to_u32(a.get(1))?;
            let Some(node) = node else { return Ok(s.boolean(false)) };
            let dom = r.page.dom.borrow();
            if dom.root_node(node, false).js()? != dom.root_node(r.live.start().0, false).js()? {
                return Ok(s.boolean(false));
            }
            check_point(&dom, node, off)?;
            Ok(s.boolean(
                compare_points_in(&dom, (node, off), r.live.start())? >= 0
                    && compare_points_in(&dom, (node, off), r.live.end())? <= 0,
            ))
        });
        def.pure_method("intersectsNode", 1, |s, r, a| {
            a.require(1, "Range.intersectsNode")?;
            let Some(node) = local_node(s, &r.page, a.get(0), "Range.intersectsNode")? else {
                return Ok(s.boolean(false));
            };
            let dom = r.page.dom.borrow();
            if dom.root_node(node, false).js()? != dom.root_node(r.live.start().0, false).js()? {
                return Ok(s.boolean(false));
            }
            let Some(p) = dom.parent(node).js()? else { return Ok(s.boolean(true)) };
            let i = dom.index_in_parent(node).js()?;
            Ok(s.boolean(
                compare_points_in(&dom, (p, i), r.live.end())? < 0
                    && compare_points_in(&dom, (p, i + 1), r.live.start())? > 0,
            ))
        });
        def.method("createContextualFragment", 1, |s, r, a| {
            a.require(1, "Range.createContextualFragment")?;
            let page = r.page();
            let is_xml = {
                let dom = page.dom.borrow();
                dom.node_document(points(r).0).is_ok_and(|d| dom.is_xml_document(d))
            };
            // Trusted Types: the markup is a TrustedHTML sink ("Range createContextualFragment").
            let (html, options) = crate::trusted_types::legacy_html(s, &page, a.get(0), "Range createContextualFragment", false, true, is_xml)?;
            let ctx = {
                let dom = page.dom.borrow();
                let sn = points(r).0;
                match dom.node_type(sn).js()? {
                    NodeType::Text | NodeType::CDataSection | NodeType::Comment => {
                        dom.parent_element(sn).js()?.unwrap_or(sn)
                    }
                    _ => sn,
                }
            };
            let frag = pyro_dom::parse::parse_contextual_fragment_with(&mut page.dom.borrow_mut(), ctx, &html, options.run_scripts, options.filter).js()?;
            Ok(wrap_node(s, &page, frag)?.value())
        });
        def.method("getBoundingClientRect", 0, |s, r, _a| crate::layout_api::range_rect(s, &r.page(), points(r)));
        def.method("getClientRects", 0, |s, r, _a| {
            let page = r.page();
            let rects = crate::layout_api::range_client_rects(&page, points(r))?;
            let mut values = Vec::with_capacity(rects.len());
            for rect in rects {
                values.push(crate::canvas::rect_value(s, &page, false, rect.layout_units())?);
            }
            crate::canvas::rect_list(s, &page, &values)
        });
        def.method("deleteContents", 0, |s, r, _a| {
            let mut dom = r.page.dom.borrow_mut();
            let to = delete_contents(&mut dom, r.live.start(), r.live.end())?;
            dom.set_live_range(&r.live, to, to).js()?;
            Ok(s.undefined())
        });
        def.method("extractContents", 0, |s, r, _a| {
            let frag = extract(r, &mut r.page.dom.borrow_mut())?;
            crate::custom::upgrade_clone(s, &r.page, frag);
            Ok(wrap_node(s, &r.page, frag)?.value())
        });
        def.method("cloneContents", 0, |s, r, _a| {
            let frag = contents(&mut r.page.dom.borrow_mut(), r.live.start(), r.live.end(), false)?;
            // The cloned custom elements are created and upgraded (DOM "clone a node": create an element).
            crate::custom::upgrade_clone(s, &r.page, frag);
            Ok(wrap_node(s, &r.page, frag)?.value())
        });
        def.method("insertNode", 1, |s, r, a| {
            a.require(1, "Range.insertNode")?;
            let node = boundary_node(s, &r.page, a.get(0), "Range.insertNode")?;
            insert_node(r, &mut r.page.dom.borrow_mut(), node)?;
            Ok(s.undefined())
        });
        def.method("surroundContents", 1, |s, r, a| {
            a.require(1, "Range.surroundContents")?;
            let node = boundary_node(s, &r.page, a.get(0), "Range.surroundContents")?;
            surround_contents(r, &mut r.page.dom.borrow_mut(), node)?;
            Ok(s.undefined())
        });
        def.method("expand", 0, |s, r, a| {
            let unit = if a.get(0).is_undefined() { String::new() } else { dom_string(a.get(0))? };
            if let Some((start, end)) = crate::edit_commands::expand_range(&r.page, r.live.start(), r.live.end(), &unit) {
                r.page.dom.borrow_mut().set_live_range(&r.live, start, end).js()?;
            }
            Ok(s.undefined())
        });
    }
}

// ----- StaticRange ----------------------------------------------------------------

pub struct StaticRangeData {
    start: NodeHold,
    start_offset: u32,
    end: NodeHold,
    end_offset: u32,
}

/// One required `StaticRangeInit` boundary point.
fn static_point(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    init: &pyro_js::Object<'_>,
    node: &str,
    offset: &str,
) -> JsResult<(NodeHold, u32)> {
    let id = boundary_node(s, page, init.get(node)?, "StaticRange")?;
    let off = init.get(offset)?;
    if off.is_undefined() {
        return Err(JsError::Type(format!(
            "Failed to construct 'StaticRange': required member {offset} is undefined."
        ).into()));
    }
    if matches!(page.dom.borrow().node_type(id).js()?, NodeType::DocumentType | NodeType::Attribute) {
        return Err(JsError::dom("InvalidNodeTypeError", "The node provided is a doctype or an attribute."));
    }
    Ok((NodeHold::new(page, id)?, to_u32(off)?))
}

impl StaticRangeData {
    pub(crate) fn from_points(page: &Rc<PageDom>, start: Point, end: Point) -> JsResult<Self> {
        Ok(Self {
            start: NodeHold::new(page, start.0)?,
            start_offset: start.1,
            end: NodeHold::new(page, end.0)?,
            end_offset: end.1,
        })
    }

    /// Its boundary points.
    pub(crate) fn points(&self) -> ((NodeId, u32), (NodeId, u32)) {
        ((self.start.id, self.start_offset), (self.end.id, self.end_offset))
    }
}

/// DOM `AbstractRange`: the boundary points `Range` (live), `StaticRange` and `OpaqueRange` have.
/// The containers read a `Range` or `StaticRange` receiver (WPT dom.idl and dom/idlharness keep
/// them on AbstractRange); `OpaqueRange` hides them (below).
pub struct AbstractRange;
impl JsClass for AbstractRange {
    const NAME: &'static str = "AbstractRange";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter_this("startContainer", |s, _d, this| {
            let (page, (start, _), _) = node_range_points(s, this)?;
            Ok(wrap_node(s, &page, start)?.value())
        });
        def.getter_this("startOffset", |s, _d, this| Ok(s.number(abstract_offsets(s, this)?.0 as f64)));
        def.getter_this("endContainer", |s, _d, this| {
            let (page, _, (end, _)) = node_range_points(s, this)?;
            Ok(wrap_node(s, &page, end)?.value())
        });
        def.getter_this("endOffset", |s, _d, this| Ok(s.number(abstract_offsets(s, this)?.1 as f64)));
        def.getter_this("collapsed", |s, _d, this| Ok(s.boolean(abstract_offsets(s, this)?.2)));
    }
}

fn abstract_offsets(s: &Scope<'_>, this: Object<'_>) -> JsResult<(u32, u32, bool)> {
    if let Some(range) = s.unwrap::<OpaqueRange>(this.value()) {
        let (start, end) = range.offsets();
        return Ok((start, end, start == end));
    }
    let (_, start, end) = node_range_points(s, this)?;
    Ok((start.1, end.1, start == end))
}

pub(crate) struct OpaqueRange;
impl JsClass for OpaqueRange {
    const NAME: &'static str = "OpaqueRange";
    type Data = Rc<pyro_dom::forms::OpaqueRange>;
    type Parent = AbstractRange;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|_data| &());
        // An OpaqueRange exposes no nodes: its containers read undefined
        // (WPT dom/ranges/tentative/OpaqueRange-basic.html).
        def.getter("startContainer", |s, _range| Ok(s.undefined()));
        def.getter("endContainer", |s, _range| Ok(s.undefined()));
        // The control's value text is not a DOM tree: its geometry comes from the layout of the
        // value (a disconnected range, a removed or `display: none` control has none).
        def.method("getBoundingClientRect", 0, |s, range, _| {
            let page = crate::target::page_of(s)?;
            let rects = opaque_range_rects(&page, range);
            let bounds = rects.iter().copied().reduce(|a, b| {
                let (x, y) = (a.left().min(b.left()), a.top().min(b.top()));
                pyro_dom::layout::Rect { x, y, width: a.right().max(b.right()) - x, height: a.bottom().max(b.bottom()) - y }
            });
            crate::canvas::rect_value(s, &page, false, bounds.unwrap_or_default())
        });
        def.method("getClientRects", 0, |s, range, _| {
            let page = crate::target::page_of(s)?;
            let mut rects = opaque_range_rects(&page, range);
            // A collapsed range (a caret) has a bounding rect but no client rects.
            if range.offsets().0 == range.offsets().1 {
                rects.clear();
            }
            let values = rects.iter().map(|r| crate::canvas::rect_value(s, &page, false, *r)).collect::<JsResult<Vec<_>>>()?;
            crate::canvas::rect_list(s, &page, &values)
        });
        def.method("disconnect", 0, |s, range, _| {
            range.disconnect();
            Ok(s.undefined())
        });
    }
}

/// The rects of an `OpaqueRange` in `page`'s document: none once disconnected.
fn opaque_range_rects(page: &PageDom, range: &pyro_dom::forms::OpaqueRange) -> Vec<pyro_dom::layout::Rect> {
    let Some(el) = range.element() else { return Vec::new() };
    let (start, end) = range.offsets();
    let layout = page.layout();
    let rects = layout.value_range_rects(&page.dom.borrow(), el, start, end);
    rects
}

/// The page and boundary points of a `Range` or `StaticRange` receiver.
#[allow(clippy::type_complexity)]
fn node_range_points(s: &Scope<'_>, this: Object<'_>) -> JsResult<(Rc<PageDom>, (NodeId, u32), (NodeId, u32))> {
    if let Some(r) = s.unwrap::<Range>(this.value()) {
        let (a, b, c, d) = points(&r);
        return Ok((r.page(), (a, b), (c, d)));
    }
    if let Some(r) = s.unwrap::<StaticRange>(this.value()) {
        let (start, end) = r.points();
        return Ok((r.start.page.clone(), start, end));
    }
    Err(JsError::Type("Illegal invocation".into()))
}

pub struct StaticRange;
impl JsClass for StaticRange {
    const NAME: &'static str = "StaticRange";
    type Data = StaticRangeData;
    type Parent = AbstractRange;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|_d: &StaticRangeData| &());
        def.constructor(1, |s, nt, a| {
            a.require(1, "StaticRange")?;
            let page = crate::target::page_of(s)?;
            let init = a.get(0).as_object().ok_or_else(|| {
                JsError::Type("Failed to construct 'StaticRange': parameter 1 is not an object.".into())
            })?;
            let (start, start_offset) = static_point(s, &page, &init, "startContainer", "startOffset")?;
            let (end, end_offset) = static_point(s, &page, &init, "endContainer", "endOffset")?;
            s.wrap_new::<StaticRange>(StaticRangeData { start, start_offset, end, end_offset }, nt, None)
        });
    }
}

pub(crate) fn new_range<'s>(s: &Scope<'s>, page: &Rc<PageDom>, doc: NodeId) -> JsResult<Value<'s>> {
    Ok(s.wrap::<Range>(RangeData::new(page, doc)?, None)?.value())
}

/// A new Range from `start` to `end` (`caretRangeFromPoint`).
pub(crate) fn range_value<'s>(s: &Scope<'s>, page: &Rc<PageDom>, start: Point, end: Point) -> JsResult<Value<'s>> {
    Ok(s.wrap::<Range>(RangeData::from_owner(RangeOwner::new(page, start, end)?), None)?.value())
}

/// The markup of a copy of [start, end)'s contents (copying a selection). The copy leaves
/// `opacity` out of the inline styles, as Chrome's does (w3c/clipboard-apis#246; WPT clipboard-apis
/// clipboard-copy-selection-style-opacity): pasted elsewhere, content that faded in its source
/// would stay faded.
const COPY_VAR_PROPS: &[&str] = &[
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "text-decoration-line",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
];

fn collect_cloned_elements(dom: &Dom, s: Point, e: Point, out: &mut Vec<NodeId>) {
    if s == e || (s.0 == e.0 && is_char_data(dom, s.0).unwrap_or(false)) {
        return;
    }
    let Ok(parts) = partition(dom, s, e) else { return };
    if let Some(f) = parts.first_partial {
        if !is_char_data(dom, f).unwrap_or(true) {
            if dom.node_type(f).ok() == Some(NodeType::Element) {
                out.push(f);
            }
            if let Ok(len) = node_length_in(dom, f) {
                collect_cloned_elements(dom, s, (f, len), out);
            }
        }
    }
    for c in parts.contained {
        if let Ok(ds) = dom.descendants(c) {
            for d in ds {
                if dom.node_type(d).ok() == Some(NodeType::Element) {
                    out.push(d);
                }
            }
        }
    }
    if let Some(l) = parts.last_partial {
        if !is_char_data(dom, l).unwrap_or(true) {
            if dom.node_type(l).ok() == Some(NodeType::Element) {
                out.push(l);
            }
            collect_cloned_elements(dom, (l, 0), e, out);
        }
    }
}

fn collect_authored_var_decls(
    dom: &Dom,
    layout: Option<&pyro_dom::layout::Layout>,
    el: NodeId,
    seen: &mut rustc_hash::FxHashSet<String>,
    decls: &mut Vec<(String, String)>,
) {
    let Some(layout) = layout else { return };
    let Some(engine) = layout.synced_geometry_source(dom) else { return };
    let ws = layout.computed_style_value(dom, el, "white-space");
    let authored = engine.authored_editing_style(pyro_dom::snapshot::render_key(el), COPY_VAR_PROPS, &ws);
    for (name, specified) in authored {
        if (!specified.is_empty() && !specified.to_ascii_lowercase().contains("var(")) || !seen.insert(name.to_owned()) {
            continue;
        }
        let resolved = layout.computed_style_value(dom, el, name);
        if !resolved.is_empty() {
            decls.push((name.to_owned(), resolved));
        }
    }
}

fn format_copy_style(mut decls: Vec<(String, String)>) -> Option<String> {
    let sides = ["padding-top", "padding-right", "padding-bottom", "padding-left"];
    let pad_vals: Vec<Option<String>> = sides
        .iter()
        .map(|s| decls.iter().find(|(k, _)| k == s).map(|(_, v)| v.clone()))
        .collect();
    if let [Some(t), Some(r), Some(b), Some(l)] = pad_vals.as_slice() {
        if t == r && t == b && t == l {
            let pos = decls.iter().position(|(k, _)| sides.contains(&k.as_str())).unwrap_or(decls.len());
            decls.retain(|(k, _)| !sides.contains(&k.as_str()));
            decls.insert(pos.min(decls.len()), ("padding".to_owned(), t.clone()));
        }
    }
    if decls.is_empty() {
        None
    } else {
        let joined: Vec<String> = decls.into_iter().map(|(k, v)| format!("{k}: {v}")).collect();
        Some(format!("{};", joined.join("; ")))
    }
}

fn copied_element_style(dom: &Dom, layout: Option<&pyro_dom::layout::Layout>, el: NodeId) -> Option<String> {
    let raw = dom.get_attribute(el, "style").ok().flatten();
    let mut decls = Vec::new();
    let mut seen = rustc_hash::FxHashSet::default();
    let mut has_opacity = false;
    let mut resolved_inline_var = false;
    if let Some(ref style) = raw {
        for part in split_style_decls(style) {
            let Some((name, val)) = part.split_once(':') else { continue };
            let prop = name.trim().to_ascii_lowercase();
            if prop.is_empty() || prop == "opacity" {
                has_opacity |= prop == "opacity";
                continue;
            }
            if !seen.insert(prop.clone()) {
                continue;
            }
            let trimmed = val.trim();
            let resolved = if trimmed.to_ascii_lowercase().contains("var(") {
                resolved_inline_var = true;
                layout
                    .map(|l| l.computed_style_value(dom, el, &prop))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| trimmed.to_owned())
            } else {
                trimmed.to_owned()
            };
            decls.push((prop, resolved));
        }
    }
    let before_vars = decls.len();
    collect_authored_var_decls(dom, layout, el, &mut seen, &mut decls);
    let added_vars = decls.len() > before_vars;
    if !has_opacity && !resolved_inline_var && !added_vars {
        return None;
    }
    Some(format_copy_style(decls).unwrap_or_default())
}

pub(crate) fn html_between(page: &PageDom, start: Point, end: Point) -> Option<String> {
    // Preserve inline styles and inline formatting tags declared on enclosing inline ancestors
    // (e.g. selecting the text inside `<span style="font-weight: bold;">` or `<b>`) with their computed values.
    let (wrapper_style, wrapper_tags, mathml_tags, element_styles) = {
        let dom = page.dom.borrow();
        let layout = page.try_layout();
        let common = common_ancestor(&dom, start.0, end.0).ok();
        let host = common.and_then(|c| crate::editing::editing_host(&dom, c));
        let mut el = common.and_then(|c| {
            if dom.node_type(c).ok() == Some(NodeType::Element) { Some(c) } else { dom.parent_element(c).ok().flatten() }
        });
        let mut decls = Vec::new();
        let mut tags = Vec::new();
        let mut math_tags = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(cur) = el {
            if dom.element(cur).is_ok_and(|e| e.namespace() == &markup5ever::ns!(mathml)) {
                if Some(cur) != host {
                    math_tags.push(crate::editing::local(&dom, cur));
                }
                if crate::editing::local(&dom, cur) == "math" {
                    el = dom.parent_element(cur).ok().flatten();
                    continue;
                }
                el = dom.parent_element(cur).ok().flatten();
                continue;
            }
            if crate::editing::is_block(&dom, cur) || Some(cur) == host {
                break;
            }
            let tag = crate::editing::local(&dom, cur);
            if matches!(tag.as_str(), "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "code" | "mark" | "small" | "sub" | "sup") {
                tags.push(tag);
            }
            if let Ok(Some(raw)) = dom.get_attribute(cur, "style") {
                for part in split_style_decls(&raw) {
                    let Some((name, val)) = part.split_once(':') else { continue };
                    let prop = name.trim().to_ascii_lowercase();
                    if prop.is_empty() || prop == "opacity" || !seen.insert(prop.clone()) {
                        continue;
                    }
                    let resolved = layout
                        .as_ref()
                        .map(|l| l.computed_style_value(&dom, cur, &prop))
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| val.trim().to_owned());
                    decls.push((prop, resolved));
                }
            }
            collect_authored_var_decls(&dom, layout.as_deref(), cur, &mut seen, &mut decls);
            el = dom.parent_element(cur).ok().flatten();
        }
        let mut cloned_sources = Vec::new();
        collect_cloned_elements(&dom, start, end, &mut cloned_sources);
        let styles: Vec<Option<String>> = cloned_sources
            .into_iter()
            .map(|src| copied_element_style(&dom, layout.as_deref(), src))
            .collect();
        (format_copy_style(decls), tags, math_tags, styles)
    };
    let mut dom = page.dom.borrow_mut();
    let frag = contents(&mut dom, start, end, false).ok()?;
    let frag_els: Vec<NodeId> = dom
        .descendants(frag)
        .ok()?
        .filter(|&n| dom.node_type(n).ok() == Some(NodeType::Element))
        .collect();
    let frag_has_mathml = frag_els
        .iter()
        .any(|&n| dom.element(n).is_ok_and(|e| e.namespace() == &markup5ever::ns!(mathml)));
    if frag_els.len() == element_styles.len() {
        for (n, opt) in frag_els.into_iter().zip(element_styles) {
            if let Some(style) = opt {
                let _ = if style.is_empty() {
                    dom.remove_attribute(n, "style").map(|_| ())
                } else {
                    dom.set_attribute(n, "style", &style)
                };
            }
        }
    } else {
        let restyled: Vec<(NodeId, String)> = frag_els
            .into_iter()
            .filter_map(|n| Some((n, without_opacity(dom.get_attribute(n, "style").ok()??)?)))
            .collect();
        for (n, style) in restyled {
            let _ = if style.is_empty() { dom.remove_attribute(n, "style").map(|_| ()) } else { dom.set_attribute(n, "style", &style) };
        }
    }
    if !mathml_tags.is_empty() || frag_has_mathml {
        let ws_nodes: Vec<NodeId> = dom
            .descendants(frag)
            .ok()?
            .filter(|&n| {
                dom.node_type(n).ok() == Some(NodeType::Text)
                    && dom.char_data(n).is_ok_and(|s| s.chars().all(char::is_whitespace))
                    && dom.parent_element(n).ok().flatten().is_some_and(|p| {
                        dom.element(p).is_ok_and(|e| {
                            e.namespace() == &markup5ever::ns!(mathml)
                                && !matches!(&**e.local_name(), "mi" | "mn" | "mo" | "ms" | "mtext")
                        })
                    })
            })
            .collect();
        for n in ws_nodes {
            if let Ok(Some(p)) = dom.parent(n) {
                let _ = dom.remove_child(p, n);
            }
        }
    }
    let mut html = dom.inner_html(frag).ok()?;
    if !html.is_empty() {
        for tag in mathml_tags {
            html = format!("<{tag}>{html}</{tag}>");
        }
        if let Some(style) = wrapper_style {
            html = format!("<span style=\"{}\">{html}</span>", style.replace('&', "&amp;").replace('"', "&quot;"));
        }
        for tag in wrapper_tags {
            html = format!("<{tag}>{html}</{tag}>");
        }
    }
    Some(html)
}

/// Declarations split at the `;`s outside strings and parentheses.
fn split_style_decls(style: &str) -> Vec<&str> {
    let (mut parts, mut start, mut depth) = (Vec::new(), 0, 0usize);
    let (mut quote, mut escaped) = (None::<char>, false);
    for (i, c) in style.char_indices() {
        if let Some(q) = quote {
            quote = (escaped || c != q).then_some(q);
            escaped = c == '\\' && !escaped;
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                parts.push(&style[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&style[start..]);
    parts
}

/// The declarations of a `style` attribute without the `opacity` ones; `None` when it has none.
fn without_opacity(style: &str) -> Option<String> {
    let parts = split_style_decls(style);
    let is_opacity = |part: &str| part.split(':').next().is_some_and(|name| name.trim().eq_ignore_ascii_case("opacity"));
    if !parts.iter().any(|part| is_opacity(part)) {
        return None;
    }
    let kept: Vec<&str> =
        parts.iter().copied().filter(|part| !is_opacity(part)).map(str::trim).filter(|part| !part.is_empty()).collect();
    Some(if kept.is_empty() { String::new() } else { format!("{};", kept.join("; ")) })
}

// ----- Selection ------------------------------------------------------------------

/// A realm's view of the document selection (`crate::editing`): every
/// world's Selection object reads and writes the same per-document state.
pub struct SelectionData {
    page: Rc<PageDom>,
}

/// The Range object of the selection for this realm: the one script added,
/// or one made over the selection's range on first use.
fn selection_range_object<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let realm = s.realm_id();
    let owner = {
        let sel = page.selection.borrow();
        let Some(doc_sel) = sel.as_ref() else { return Ok(s.null()) };
        if let Some((_, wrapper)) = doc_sel.wrappers.iter().find(|(r, _)| *r == realm) {
            return Ok(wrapper.get(s));
        }
        doc_sel.range.clone()
    };
    let value = s.wrap::<Range>(RangeData::from_owner(owner.clone()), None)?.value();
    if let Some(doc_sel) = page.selection.borrow_mut().as_mut().filter(|d| Rc::ptr_eq(&d.range, &owner)) {
        doc_sel.wrappers.push((realm, pyro_js::Persistent::new(s, value)));
    }
    Ok(value)
}

/// Whether `node` is in the page's document (the selection ignores nodes
/// of other trees).
/// A script selection wholly inside an independent rich editing host moves
/// focus there from its containing editor. Install the range first so the
/// focusing steps observe it and do not initialize a new collapsed caret.
fn focus_nested_selection_host(page: &Rc<PageDom>, anchor: Point, focus: Point) {
    let dom = page.dom.borrow();
    let Some(inner) = editing::editing_host(&dom, anchor.0) else { return };
    if editing::editing_host(&dom, focus.0) != Some(inner) || editing::plaintext_at(&dom, inner) { return; }
    if dom.focused(page.document()).ok().flatten().is_some_and(|active| {
        active == inner
            || editing::editing_host(&dom, active) == Some(inner)
            || editing::is_text_entry_control(&dom, active)
    }) {
        return;
    }
    drop(dom);
    crate::input::focus_element(page, inner);
}

fn set_script_selection(page: &Rc<PageDom>, anchor: Point, focus: Point) {
    editing::set_selection(page, anchor, focus);
    focus_nested_selection_host(page, anchor, focus);
}

fn in_document(page: &PageDom, node: NodeId) -> bool {
    let dom = page.dom.borrow();
    dom.is_connected(node).unwrap_or(false) && dom.node_document(node).ok() == Some(page.document())
}

/// A boundary point argument: the node must be in this document and the
/// offset within its length.
fn point_arg(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    node: Value<'_>,
    offset: Value<'_>,
    what: &str,
) -> JsResult<(NodeId, u32)> {
    let node = node_arg(s, node, what)?;
    let off = if offset.is_undefined() { 0 } else { to_u32(offset)? };
    if page.dom.borrow().node_type(node).js()? == NodeType::DocumentType {
        return Err(JsError::dom("InvalidNodeTypeError", "The node provided is a DocumentType node."));
    }
    if off > node_length(page, node)? {
        return Err(JsError::dom("IndexSizeError", format!("There is no child at offset {off}.")));
    }
    Ok((node, off))
}

// Boundary points in a common tree can use the ordinary Range comparison.
// Across trees, each shadow subtree comes before the light children of its host.
pub(crate) fn composed_order(dom: &Dom, a: Point, b: Point) -> JsResult<i8> {
    let a_root = dom.root_node(a.0, false).js()?;
    let b_root = dom.root_node(b.0, false).js()?;
    if a_root == b_root {
        return compare_points_in(dom, a, b);
    }
    let path = |mut root, mut point| -> JsResult<Vec<(NodeId, Point)>> {
        let mut path = vec![(root, point)];
        while let Some(host) = dom.fragment_host(root).js()? {
            point = (host, 0);
            root = dom.root_node(host, false).js()?;
            path.push((root, point));
        }
        Ok(path)
    };
    let a_path = path(a_root, a)?;
    let b_path = path(b_root, b)?;
    let ((common_root, a_point), (_, b_point)) = a_path.iter().rev().zip(b_path.iter().rev())
        .take_while(|(left, right)| left.0 == right.0)
        .last().ok_or_else(wrong_document)?;
    let order = compare_points_in(dom, *a_point, *b_point)?;
    if order == 0 {
        return Ok(i8::from(b_root != *common_root) - i8::from(a_root != *common_root));
    }
    Ok(order)
}

fn rescope_point(dom: &Dom, mut point: Point, end: bool, allowed: &[NodeId]) -> JsResult<Point> {
    loop {
        let root = dom.root_node(point.0, false).js()?;
        let Some(host) = dom.fragment_host(root).js()? else { return Ok(point) };
        if allowed.contains(&root) {
            return Ok(point);
        }
        let parent = dom.parent(host).js()?.ok_or_else(wrong_document)?;
        point = (parent, dom.index_in_parent(host).js()? + u32::from(end));
    }
}

fn composed_ranges<'s>(s: &Scope<'s>, page: &Rc<PageDom>, options: Value<'s>) -> JsResult<Value<'s>> {
    let mut allowed = Vec::new();
    if !options.is_null() && !options.is_undefined() {
        let options = options.as_object().ok_or_else(|| JsError::Type("Expected GetComposedRangesOptions".into()))?;
        let roots = options.get_atom("shadowRoots")?;
        if !roots.is_undefined() {
            let local = page.clone();
            let roots = s.convert_sequence(roots, "Selection.getComposedRanges", move |s, value| {
                let root = s.unwrap::<crate::node::ShadowRoot>(value)
                    .ok_or_else(|| JsError::Type("shadowRoots must contain ShadowRoot objects".into()))?;
                if Rc::ptr_eq(&local.dom, &root.page().dom) {
                    Ok(Some(NodeHold::new(&local, root.id)?))
                } else {
                    Ok(None)
                }
            })?;
            let dom = page.dom.borrow();
            for root in roots.iter().flatten() {
                let mut root = root.id;
                while !allowed.contains(&root) {
                    allowed.push(root);
                    let Some(host) = dom.fragment_host(root).js()? else { break };
                    root = dom.root_node(host, false).js()?;
                }
            }
        }
    }
    let Some((a, b)) = crate::editing::composed_points(page) else { return Ok(s.array(&[])?.value()) };
    let (start, end) = {
        let dom = page.dom.borrow();
        let (start, end) = if composed_order(&dom, a, b)? > 0 { (b, a) } else { (a, b) };
        (rescope_point(&dom, start, false, &allowed)?, rescope_point(&dom, end, true, &allowed)?)
    };
    let data = StaticRangeData::from_points(page, start, end)?;
    Ok(s.array(&[s.wrap::<StaticRange>(data, None)?.value()])?.value())
}

fn node_or_null<'s>(s: &Scope<'s>, page: &Rc<PageDom>, n: Option<NodeId>) -> JsResult<Value<'s>> {
    match n {
        Some(n) => Ok(wrap_node(s, page, n)?.value()),
        None => Ok(s.null()),
    }
}

/// The legacy anchor/focus endpoints "shadow-adjusted" against the document tree (Chrome's
/// `DOMSelection`): a boundary inside a tree that script cannot reach (a closed shadow root, or a
/// shadow tree inside one) is reported as the position of the outermost such host in its parent,
/// so the API never leaks nodes of a closed shadow tree. A boundary in an open shadow tree is
/// reported as it is (`host.shadowRoot` reaches it anyway); a selection across trees is collapsed
/// by the selection itself (`editing::legacy_endpoints`).
fn adjusted_endpoints(page: &Rc<PageDom>) -> JsResult<Option<(Point, Point)>> {
    let Some((a, f)) = crate::editing::legacy_endpoints(page) else { return Ok(None) };
    let dom = page.dom.borrow();
    let backward = composed_order(&dom, a, f)? > 0;
    Ok(Some((hide_closed_shadow(&dom, a, backward)?, hide_closed_shadow(&dom, f, !backward)?)))
}

/// `point` moved out of every closed shadow tree it is in (outward to the host's position in the
/// host's parent; `end` puts it after the host), leaving open shadow trees alone.
fn hide_closed_shadow(dom: &Dom, mut point: Point, end: bool) -> JsResult<Point> {
    loop {
        // The host of the innermost closed shadow root enclosing the point, if any.
        let mut root = dom.root_node(point.0, false).js()?;
        let mut closed_host = None;
        while let Some(host) = dom.fragment_host(root).js()? {
            if dom.shadow_root_mode(root).js()? == Some(pyro_dom::ShadowRootMode::Closed) {
                closed_host = Some(host);
                break;
            }
            root = dom.root_node(host, false).js()?;
        }
        let Some(host) = closed_host else { return Ok(point) };
        let parent = dom.parent(host).js()?.ok_or_else(wrong_document)?;
        point = (parent, dom.index_in_parent(host).js()? + u32::from(end));
    }
}

pub struct Selection;
impl JsClass for Selection {
    const NAME: &'static str = "Selection";
    type Data = SelectionData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        use crate::editing;
        def.getter("rangeCount", |s, sel| {
            Ok(s.number(if editing::selection(&sel.page).is_some() { 1.0 } else { 0.0 }))
        });
        def.getter("type", |s, sel| {
            Ok(s.string(match editing::selection(&sel.page) {
                None => "None",
                Some((a, f)) if a == f => "Caret",
                Some(_) => "Range",
            }))
        });
        def.getter("isCollapsed", |s, sel| Ok(s.boolean(editing::legacy_endpoints(&sel.page).is_none_or(|(a, f)| a == f))));
        def.getter("anchorNode", |s, sel| node_or_null(s, &sel.page, adjusted_endpoints(&sel.page)?.map(|(a, _)| a.0)));
        def.getter("anchorOffset", |s, sel| Ok(s.number(adjusted_endpoints(&sel.page)?.map_or(0, |(a, _)| a.1) as f64)));
        def.getter("focusNode", |s, sel| node_or_null(s, &sel.page, adjusted_endpoints(&sel.page)?.map(|(_, f)| f.0)));
        def.getter("focusOffset", |s, sel| Ok(s.number(adjusted_endpoints(&sel.page)?.map_or(0, |(_, f)| f.1) as f64)));
        def.getter("direction", |s, sel| {
            Ok(s.string(match editing::selection(&sel.page) {
                None => "none",
                Some((a, f)) if a == f => match sel.page.selection.borrow().as_ref().and_then(|s| s.retained_backward) {
                    Some(true) => "backward",
                    Some(false) => "forward",
                    None => "none",
                },
                Some((a, f)) if {
                    let dom = sel.page.dom.borrow();
                    editing::inside_select(&dom, a.0) && editing::inside_select(&dom, f.0)
                } => "none",
                Some(_) if sel.page.selection.borrow().as_ref().is_some_and(|s| s.directionless) => "none",
                Some((a, f)) if composed_order(&sel.page.dom.borrow(), a, f)? <= 0 => "forward",
                Some(_) => "backward",
            }))
        });
        def.method("getComposedRanges", 0, |s, sel, args| composed_ranges(s, &sel.page, args.get(0)));
        def.method("getRangeAt", 1, |s, sel, a| {
            a.require(1, "Selection.getRangeAt")?;
            if editing::selection(&sel.page).is_none() || to_u32(a.get(0)).ok() != Some(0) {
                return Err(JsError::dom("IndexSizeError", "The index provided is not a valid range index."));
            }
            selection_range_object(s, &sel.page)
        });
        def.method("addRange", 1, |s, sel, a| {
            let Some(r) = s.unwrap::<Range>(a.get(0)) else {
                return Err(JsError::Type("parameter 1 is not of type 'Range'.".into()));
            };
            // A range of another tree is ignored, and so is a second range.
            let (start, end) = (r.live.start(), r.live.end());
            // A range created in another same-origin frame can have both
            // live endpoints moved into this document. Compare the arena
            // before looking up node IDs, then check the endpoints below.
            if !Rc::ptr_eq(&r.page.dom, &sel.page.dom)
                || !in_document(&sel.page, start.0)
                || !in_document(&sel.page, end.0)
                || editing::selection(&sel.page).is_some()
            {
                return Ok(s.undefined());
            }
            let owner = r.owner.clone();
            drop(r);
            editing::set_selection_range(&sel.page, owner, Some((s.realm_id(), pyro_js::Persistent::new(s, a.get(0)))));
            focus_nested_selection_host(&sel.page, start, end);
            Ok(s.undefined())
        });
        def.method("removeAllRanges", 0, |s, sel, _a| {
            editing::clear_selection(&sel.page);
            Ok(s.undefined())
        });
        def.method("empty", 0, |s, sel, _a| {
            editing::clear_selection(&sel.page);
            Ok(s.undefined())
        });
        def.method("removeRange", 1, |s, sel, a| {
            let Some(r) = s.unwrap::<Range>(a.get(0)) else {
                return Err(JsError::Type("parameter 1 is not of type 'Range'.".into()));
            };
            let is_selected = sel.page.selection.borrow().as_ref().is_some_and(|d| Rc::ptr_eq(&d.range, &r.owner));
            drop(r);
            if !is_selected {
                return Err(JsError::dom("NotFoundError", "The given range isn't in the selection."));
            }
            editing::clear_selection(&sel.page);
            Ok(s.undefined())
        });
        def.method("collapse", 1, |s, sel, a| {
            a.require(1, "Selection.collapse")?;
            if a.get(0).is_null() || a.get(0).is_undefined() {
                editing::clear_selection(&sel.page);
                return Ok(s.undefined());
            }
            let p = point_arg(s, &sel.page, a.get(0), a.get(1), "Selection.collapse")?;
            if in_document(&sel.page, p.0) {
                set_script_selection(&sel.page, p, p);
            }
            Ok(s.undefined())
        });
        def.method("setPosition", 1, |s, sel, a| {
            a.require(1, "Selection.setPosition")?;
            if a.get(0).is_null() || a.get(0).is_undefined() {
                editing::clear_selection(&sel.page);
                return Ok(s.undefined());
            }
            let p = point_arg(s, &sel.page, a.get(0), a.get(1), "Selection.setPosition")?;
            if in_document(&sel.page, p.0) {
                set_script_selection(&sel.page, p, p);
            }
            Ok(s.undefined())
        });
        def.method("collapseToStart", 0, |s, sel, _a| {
            let Some((start, _)) = editing::selection_range(&sel.page) else {
                return Err(JsError::dom("InvalidStateError", "There is no selection to collapse."));
            };
            set_script_selection(&sel.page, start, start);
            Ok(s.undefined())
        });
        def.method("collapseToEnd", 0, |s, sel, _a| {
            let Some((_, end)) = editing::selection_range(&sel.page) else {
                return Err(JsError::dom("InvalidStateError", "There is no selection to collapse."));
            };
            set_script_selection(&sel.page, end, end);
            Ok(s.undefined())
        });
        def.method("selectAllChildren", 1, |s, sel, a| {
            let node = node_arg(s, a.get(0), "Selection.selectAllChildren")?;
            let children = {
                let dom = sel.page.dom.borrow();
                if dom.node_type(node).js()? == NodeType::DocumentType {
                    return Err(JsError::dom("InvalidNodeTypeError", "The node provided is a DocumentType node."));
                }
                dom.child_count(node).js()? as u32
            };
            if in_document(&sel.page, node) {
                set_script_selection(&sel.page, (node, 0), (node, children));
            }
            Ok(s.undefined())
        });
        def.method("setBaseAndExtent", 4, |s, sel, a| {
            a.require(4, "Selection.setBaseAndExtent")?;
            let anchor = point_arg(s, &sel.page, a.get(0), a.get(1), "Selection.setBaseAndExtent")?;
            let focus = point_arg(s, &sel.page, a.get(2), a.get(3), "Selection.setBaseAndExtent")?;
            if in_document(&sel.page, anchor.0) && in_document(&sel.page, focus.0) {
                set_script_selection(&sel.page, anchor, focus);
            }
            Ok(s.undefined())
        });
        def.method("extend", 1, |s, sel, a| {
            let node = node_arg(s, a.get(0), "Selection.extend")?;
            if !in_document(&sel.page, node) {
                return Ok(s.undefined());
            }
            let Some((anchor, _)) = editing::selection(&sel.page) else {
                return Err(JsError::dom("InvalidStateError", "There is no selection to extend."));
            };
            let focus = point_arg(s, &sel.page, a.get(0), a.get(1), "Selection.extend")?;
            let same_root = {
                let dom = sel.page.dom.borrow();
                dom.root_node(anchor.0, false).js()? == dom.root_node(focus.0, false).js()?
            };
            set_script_selection(&sel.page, if same_root { anchor } else { focus }, focus);
            Ok(s.undefined())
        });
        def.pure_method("containsNode", 1, |s, sel, a| {
            let node = node_arg(s, a.get(0), "Selection.containsNode")?;
            let Some(((sn, _), (en, _))) = editing::selection_range(&sel.page) else { return Ok(s.boolean(false)) };
            let dom = sel.page.dom.borrow();
            if !dom.in_flat_tree(node) {
                return Ok(s.boolean(false));
            }
            Ok(s.boolean(dom.contains(sn, node).js()? || dom.contains(en, node).js()?))
        });
        def.method("toString", 0, |s, sel, _a| {
            // Text selected inside a focused text control is what the selection reports (Chrome): the control's own
            // selection is not part of the document's.
            if let Some(text) = crate::clipboard::focused_control_selection(&sel.page) {
                return Ok(s.string(&text));
            }
            let doc_text = match editing::selection_range(&sel.page) {
                Some((start, end)) if start != end => {
                    let r = RangeData::new(&sel.page, start.0)?;
                    set_point(&r, start.0, start.1, true)?;
                    set_point(&r, end.0, end.1, false)?;
                    Some(range_text(&r, true)?)
                }
                _ => None,
            };
            if let Some(text) = doc_text {
                return Ok(s.string(&text));
            }
            if let Some(ctrl) = sel.page.last_selected_control.get() {
                let dom = sel.page.dom.borrow();
                if dom.is_connected(ctrl).unwrap_or(false) && editing::is_text_entry_control(&dom, ctrl) {
                    if let (Ok(val), Ok((a, b))) = (dom.value(ctrl), dom.selection(ctrl)) {
                        let units: Vec<u16> = val.encode_utf16().collect();
                        let lo = (a.min(b) as usize).min(units.len());
                        let hi = (a.max(b) as usize).min(units.len());
                        return Ok(s.string(&String::from_utf16_lossy(&units[lo..hi])));
                    }
                }
            }
            Ok(s.string(""))
        });
        def.method("deleteFromDocument", 0, |s, sel, _a| {
            if let Some((anchor, focus)) = editing::legacy_endpoints(&sel.page) {
                // A composed selection may span roots even when its live
                // Range is collapsed. Deletion operates on that live Range.
                if anchor != focus {
                    let (start, end) = if editing::compare(&sel.page, anchor, focus) > 0 {
                        (focus, anchor)
                    } else {
                        (anchor, focus)
                    };
                    let to = delete_contents(&mut sel.page.dom.borrow_mut(), start, end)?;
                    sel.page.typing_values.take();
                    editing::retarget_selection(&sel.page, to, to);
                }
                editing::track_composed_caret(&sel.page);
            }
            Ok(s.undefined())
        });
        def.method("modify", 0, |s, sel, a| {
            let arg = |i: usize| if a.get(i).is_undefined() { Ok(String::new()) } else { dom_string(a.get(i)) };
            let (alter, direction, granularity) = (arg(0)?, arg(1)?, arg(2)?);
            crate::edit_commands::selection_modify(&sel.page, &alter, &direction, &granularity);
            Ok(s.undefined())
        });
    }
}

/// `getSelection()`: one Selection per page per realm.
pub fn get_selection<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(page.id() | (1 << 59), 0);
    crate::window::same_object(s, page, key, || s.wrap::<Selection>(SelectionData { page: page.clone() }, Some(key)))
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<AbstractRange>();
    engine.register::<OpaqueRange>();
    engine.register::<Range>();
    engine.register::<StaticRange>();
    engine.register::<Selection>();
}

#[cfg(test)]
mod tests {
    use super::without_opacity;

    #[test]
    fn copied_inline_styles_drop_opacity_only() {
        assert_eq!(without_opacity("opacity: 0.5; color: red").as_deref(), Some("color: red;"));
        assert_eq!(without_opacity("color: red; opacity: 0.5 !important").as_deref(), Some("color: red;"));
        assert_eq!(without_opacity("opacity: 0.5").as_deref(), Some(""));
        assert_eq!(without_opacity("color: red").as_deref(), None);
        // A `;` inside a string or a url() does not end a declaration; `opacity` inside a value is no property.
        assert_eq!(
            without_opacity("background: url(\"a;opacity:1\"); opacity: 0").as_deref(),
            Some("background: url(\"a;opacity:1\");")
        );
        assert_eq!(without_opacity("--opacity: 1; font-family: \"opacity\"").as_deref(), None);
    }
}
