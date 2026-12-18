//! Intended editing range captured before the beforeinput listeners run.
use super::*;

pub(super) fn for_input(page: &Rc<PageDom>, host: NodeId, input_type: &str) -> Option<crate::range::StaticRangeData> {
    if matches!(input_type, "historyUndo" | "historyRedo") {
        return None;
    }
    let (start, end) = selection_range(page)?;
    let (start, end) = {
        let dom = page.dom.borrow();
        if editing_host(&dom, start.0) != Some(host) || editing_host(&dom, end.0) != Some(host) {
            return None;
        }
        if matches!(input_type, "deleteContentBackward" | "deleteContentForward" | "insertText") {
            let backward = input_type == "deleteContentBackward";
            let child_plan = (input_type != "insertText")
                .then(|| child_line::Deletion::plan(page, &dom, host, start, end, backward))
                .flatten();
            if let Some(plan) = child_plan {
                plan.range
            } else if start == end {
                if let Some(range) = empty_sole_list_item_range(&dom, host, start) {
                    range
                } else {
                    let (caret, span) = deletion_plan(page, &dom, host, start, backward);
                    let (from, to) = span.unwrap_or((caret, caret));
                    expand_sole_inline(page, &dom, host, start, backward, (from, to))
                }
            } else {
                normalize_non_collapsed(page, &dom, host, start, end)
            }
        } else if let Some((s, e)) = span_target_range(host).filter(|_| {
            matches!(
                input_type,
                "deleteWordBackward"
                    | "deleteWordForward"
                    | "deleteSoftLineBackward"
                    | "deleteSoftLineForward"
                    | "deleteByCut"
            )
        }) {
            (s, e)
        } else { (start, end) }
    };
    crate::range::StaticRangeData::from_points(page, start, end).ok()
}

fn empty_sole_list_item_range(dom: &Dom, host: NodeId, point: Point) -> Option<(Point, Point)> {
    if is_text(dom, point.0) || point.1 != 0 || local(dom, point.0) != "li" || !placeholder_block(dom, point.0) {
        return None;
    }
    let list = dom.parent(point.0).ok()??;
    if !matches!(local(dom, list).as_str(), "ul" | "ol") || dom.child_count(list).ok()? != 1 {
        return None;
    }
    let parent = dom.parent(list).ok()??;
    if matches!(local(dom, parent).as_str(), "td" | "th") || !(parent == host || editing_host(dom, parent) == Some(host)) {
        return None;
    }
    let idx = dom.index_in_parent(list).ok()?;
    Some(((parent, idx), (parent, idx + 1)))
}

fn rendered_edge_text(page: &PageDom, dom: &Dom, host: NodeId, node: NodeId) -> bool {
    is_text(dom, node)
        && is_editable(dom, node)
        && editing_host(dom, node) == Some(host)
        && (dom.char_data(node).ok().is_some_and(|s| !s.trim().is_empty())
            || page.layout().text_rect(dom, node).is_some_and(|r| r.width > 0.0))
}

fn normalize_non_collapsed(page: &PageDom, dom: &Dom, host: NodeId, mut start: Point, mut end: Point) -> (Point, Point) {
    let mut stepped_into_mixed_list = false;
    if start.0 == end.0 && !is_text(dom, start.0) && end.1 == start.1 + 1 {
        if let Ok(Some(child)) = dom.child_at(start.0, start.1) {
            if matches!(local(dom, child).as_str(), "ul" | "ol")
                && dom.children(child).ok().is_some_and(|mut c| c.any(|n| !is_editable(dom, n)))
            {
                start = (child, 0);
                end = (child, len(dom, child));
                stepped_into_mixed_list = true;
            }
        }
    }
    if !stepped_into_mixed_list && start.0 == end.0 && !is_text(dom, start.0) && end.1 == start.1 + 1 {
        if let Ok(Some(child)) = dom.child_at(start.0, start.1) {
            if matches!(local(dom, start.0).as_str(), "ul" | "ol")
                && local(dom, child) == "li"
                && end.1 == len(dom, start.0)
                && is_editable(dom, child)
            {
                start = (child, 0);
                end = (child, len(dom, child));
            } else if matches!(local(dom, child).as_str(), "ul" | "ol")
                && is_editable(dom, child)
                && dom.child_count(child).ok() == Some(1)
            {
                if let Ok(Some(li)) = dom.child_at(child, 0) {
                    if local(dom, li) == "li" && is_editable(dom, li) && !placeholder_block(dom, li) {
                        start = (li, 0);
                        end = (li, len(dom, li));
                    }
                }
            }
        }
    }
    if stepped_into_mixed_list && matches!(local(dom, start.0).as_str(), "ul" | "ol") {
        if let Ok(Some(first)) = dom.child_at(start.0, start.1) {
            if local(dom, first) == "li" && is_editable(dom, first) {
                if dom.child_count(first).ok() == Some(1)
                    && dom.first_child(first).ok().flatten().is_some_and(|br| local(dom, br) == "br")
                {
                    if let Ok(Some(br)) = dom.first_child(first) {
                        start = (br, 0);
                    }
                } else {
                    start = (first, 0);
                }
            }
        }
        if let Some(last_idx) = end.1.checked_sub(1) {
            if let Ok(Some(last)) = dom.child_at(end.0, last_idx) {
                if local(dom, last) == "li" && is_editable(dom, last) {
                    end = (last, len(dom, last));
                }
            }
        }
    }
    if !is_text(dom, start.0) {
        if let Ok(Some(child)) = dom.child_at(start.0, start.1) {
            if rendered_edge_text(page, dom, host, child) {
                start = (child, 0);
            }
        }
    }
    if !is_text(dom, end.0) {
        if let Some(idx) = end.1.checked_sub(1) {
            if let Ok(Some(child)) = dom.child_at(end.0, idx) {
                if rendered_edge_text(page, dom, host, child) {
                    end = (child, len(dom, child));
                }
            }
        }
    }
    trim_collapsed_boundary_ws(page, dom, host, start, end)
}

/// When a non-collapsed range crosses a block boundary or an `<hr>`, expand
/// into adjacent collapsible trailing/leading whitespace that would otherwise
/// remain orphaned once the boundary is deleted.
pub(super) fn trim_collapsed_boundary_ws(
    page: &PageDom,
    dom: &Dom,
    host: NodeId,
    mut start: Point,
    mut end: Point,
) -> (Point, Point) {
    let start_block = layout_block_of(page, dom, start.0, host);
    let end_block = layout_block_of(page, dom, end.0, host);
    let hr_between = start_block == end_block
        && dom.descendants(start_block).ok().is_some_and(|mut ds| {
            ds.any(|n| {
                local(dom, n) == "hr"
                    && editing_host(dom, n) == Some(host)
                    && crate::range::compare_boundary_points_dom(dom, (n, 0), start) > 0
                    && crate::range::compare_boundary_points_dom(dom, (n, len(dom, n)), end) < 0
            })
        });
    if start_block != end_block || hr_between {
        if is_text(dom, start.0) {
            if let Some(ws_start) = trailing_collapsed_ws_start(page, dom, host, start.0) {
                if start.1 >= ws_start {
                    start.1 = ws_start;
                }
            }
        } else {
            let prev = deep_backward(dom, start);
            if is_text(dom, prev.0) && prev.1 == len(dom, prev.0) && editing_host(dom, prev.0) == Some(host) {
                if let Some(ws_start) = trailing_collapsed_ws_start(page, dom, host, prev.0) {
                    start = (prev.0, ws_start);
                }
            }
        }
        if is_text(dom, end.0) {
            if let Some(ws_end) = leading_collapsed_ws_end(page, dom, host, end.0) {
                if end.1 <= ws_end {
                    end.1 = ws_end;
                }
            }
        } else {
            let next = deep_forward(dom, end);
            if is_text(dom, next.0) && next.1 == 0 && editing_host(dom, next.0) == Some(host) {
                if let Some(ws_end) = leading_collapsed_ws_end(page, dom, host, next.0) {
                    end = (next.0, ws_end);
                }
            }
        }
    }
    (start, end)
}

fn collapsible_ws_byte(b: u8, sig_nl: bool) -> bool {
    matches!(b, b' ' | b'\t' | b'\r') || (!sig_nl && b == b'\n')
}

fn block_edge_side(page: &PageDom, dom: &Dom, host: NodeId, mut node: NodeId, forward: bool) -> bool {
    let block = layout_block_of(page, dom, node, host);
    loop {
        let sib = if forward { dom.next_sibling(node) } else { dom.prev_sibling(node) }.ok().flatten();
        if let Some(mut s) = sib {
            loop {
                if !rendered(page, dom, s) {
                    break;
                }
                if is_text(dom, s) {
                    let sig = crate::edit_commands::newlines_significant_in(page, dom, s);
                    let empty = dom.char_data(s).ok().is_some_and(|t| {
                        t.is_empty()
                            || (super::whitespace::collapses(page, dom, s)
                                && t.bytes().all(|b| collapsible_ws_byte(b, sig)))
                    });
                    if empty {
                        break;
                    }
                    return false;
                }
                if dom.node_type(s).ok() != Some(NodeType::Element) {
                    break;
                }
                if is_block(dom, s) || !is_container(dom, s) {
                    let tag = local(dom, s);
                    return is_block(dom, s) || tag == "hr" || (!forward && tag == "br");
                }
                if let Some(child) = if forward { dom.first_child(s) } else { dom.last_child(s) }.ok().flatten() {
                    s = child;
                } else {
                    break;
                }
            }
            node = sib.unwrap();
        } else {
            let Ok(Some(p)) = dom.parent(node) else { return true };
            if p == block || p == host || is_block(dom, p) {
                return true;
            }
            node = p;
        }
    }
}

pub(super) fn leading_collapsed_ws_end(page: &PageDom, dom: &Dom, host: NodeId, node: NodeId) -> Option<u32> {
    if !is_text(dom, node) || !super::whitespace::collapses(page, dom, node) || !block_edge_side(page, dom, host, node, false) {
        return None;
    }
    let text = dom.char_data(node).ok()?;
    let sig = crate::edit_commands::newlines_significant_in(page, dom, node);
    let end = text.bytes().take_while(|&b| collapsible_ws_byte(b, sig)).count();
    (end > 0).then(|| pyro_dom::dom::utf16_len(&text[..end]))
}

pub(super) fn trailing_collapsed_ws_start(page: &PageDom, dom: &Dom, host: NodeId, node: NodeId) -> Option<u32> {
    if !is_text(dom, node) || !super::whitespace::collapses(page, dom, node) || !block_edge_side(page, dom, host, node, true) {
        return None;
    }
    let text = dom.char_data(node).ok()?;
    let sig = crate::edit_commands::newlines_significant_in(page, dom, node);
    let trail = text.bytes().rev().take_while(|&b| collapsible_ws_byte(b, sig)).count();
    (trail > 0).then(|| pyro_dom::dom::utf16_len(&text[..text.len() - trail]))
}

/// Expand a single-text-node deletion spanning the entire text node across any
/// sole-child inline wrappers (`<p>a<span>b[]</span>c</p>` -> `<p>a[<span>b</span>]c</p>`).
fn expand_sole_inline(page: &PageDom, dom: &Dom, host: NodeId, caret: Point, backward: bool, (mut from, mut to): (Point, Point)) -> (Point, Point) {
    if from.0 != to.0 || !is_text(dom, from.0) || from.1 != 0 || to.1 != len(dom, from.0) {
        return (from, to);
    }
    let block = layout_block_of(page, dom, from.0, host);
    let mut cur = from.0;
    while let Ok(Some(parent)) = dom.parent(cur) {
        if parent == host || parent == block || is_layout_block(page, dom, parent) || dom.child_count(parent).ok() != Some(1) {
            break;
        }
        let Ok(Some(gp)) = dom.parent(parent) else { break };
        let Ok(idx) = dom.index_in_parent(parent) else { break };
        let inside = dom.contains(parent, caret.0).unwrap_or(false);
        if backward || inside {
            from = (gp, idx);
        }
        if !backward || inside {
            to = (gp, idx + 1);
        }
        if !inside {
            if backward {
                to = caret;
            } else {
                from = caret;
            }
        }
        cur = parent;
    }
    (from, to)
}

fn character(dom: &Dom, p: Point, backward: bool) -> Option<(Point, Point)> {
    let (_, span) = super::character::step(dom.char_data(p.0).ok()?, p.1, backward);
    span.map(|(from, to)| ((p.0, from), (p.0, to)))
}

/// A hidden descendant cannot supply a visible editable character.
pub(crate) fn rendered(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    let mut current = if dom.node_type(node).ok() == Some(NodeType::Element) {
        Some(node)
    } else {
        dom.parent_element(node).ok().flatten()
    };
    let layout = page.layout();
    if current.is_none_or(|el| layout.computed_style_value(dom, el, "visibility") != "visible") {
        return false;
    }
    while let Some(el) = current {
        if layout.computed_style_value(dom, el, "display") == "none" {
            return false;
        }
        current = dom.parent_element(el).ok().flatten();
    }
    true
}

pub(super) fn deletion_plan(
    page: &PageDom,
    dom: &Dom,
    host: NodeId,
    caret: Point,
    backward: bool,
) -> (Point, Option<(Point, Point)>) {
    if let Some(join) = paragraph_join::NestedJoin::at(page, dom, host, caret, backward) {
        return (caret, join.range(dom));
    }
    let mut p = editable_edge(dom, caret, !backward);
    // Don't descend from a parent boundary into hidden content, or cross forward
    // from an anonymous line's end into a child block (`foo{}<p><br>`).
    if p != caret && !rendered(page, dom, p.0) {
        p = caret;
    } else if backward
        && !is_text(dom, caret.0)
        && layout_block_of(page, dom, p.0, host) != layout_block_of(page, dom, caret.0, host)
        && dom.child_at(caret.0, caret.1).ok().flatten().is_some_and(|n| {
            local(dom, n) == "br" && editing_host(dom, n) == Some(host)
        })
    {
        p = caret;
    } else if !backward
        && !is_text(dom, caret.0)
        && layout_block_of(page, dom, p.0, host) != layout_block_of(page, dom, caret.0, host)
    {
        if super::placeholder_block_in(page, dom, caret.0) {
            p = caret;
        } else {
            let prev = deep_backward(dom, caret);
            if prev != caret
                && layout_block_of(page, dom, prev.0, host) == layout_block_of(page, dom, caret.0, host)
                && !is_layout_block(page, dom, prev.0)
            {
                p = prev;
            }
        }
    }
    let mut normalized = caret;
    let mut right_ws_end = None;
    let mut left_ws_start = None;
    if is_text(dom, p.0) {
        if !rendered(page, dom, p.0) || editing_host(dom, p.0) != Some(host) {
            return (caret, Some((caret, caret)));
        }
        if let Ok(text) = dom.char_data(p.0) {
            let collapses = super::whitespace::collapses(page, dom, p.0);
            let sig_nl = crate::edit_commands::newlines_significant_in(page, dom, p.0);
            if collapses && sig_nl {
                if let Ok((byte, _)) = pyro_dom::dom::utf16_range(text, p.1, 0) {
                    if backward && byte > 0 {
                        let trimmed = text[..byte].trim_end_matches([' ', '\t']);
                        if trimmed.ends_with('\n') {
                            let from_b = trimmed[..trimmed.len() - 1].trim_end_matches([' ', '\t']).len();
                            let from_u16 = pyro_dom::dom::utf16_len(&text[..from_b]);
                            return (normalized, Some(((p.0, from_u16), (p.0, p.1))));
                        }
                    } else if !backward && byte < text.len() {
                        let trimmed = text[byte..].trim_start_matches([' ', '\t']);
                        if trimmed.starts_with('\n') {
                            let nl_at = byte + text[byte..].len() - trimmed.len();
                            let after = &text[nl_at + 1..];
                            let to_b = nl_at + 1 + (after.len() - after.trim_start_matches([' ', '\t']).len());
                            let to_u16 = pyro_dom::dom::utf16_len(&text[..to_b]);
                            return (normalized, Some(((p.0, p.1), (p.0, to_u16))));
                        }
                    }
                }
            }
            if backward {
                if let Some(ws_end) = leading_collapsed_ws_end(page, dom, host, p.0) {
                    if p.1 <= ws_end {
                        right_ws_end = Some(ws_end);
                        p.1 = 0;
                    }
                }
            } else if let Some(ws_start) = trailing_collapsed_ws_start(page, dom, host, p.0) {
                if p.1 >= ws_start {
                    left_ws_start = Some(ws_start);
                    p.1 = len(dom, p.0);
                }
            }
            if collapses && right_ws_end.is_none() && left_ws_start.is_none() {
                if let Ok((byte, _)) = pyro_dom::dom::utf16_range(text, p.1, 0) {
                    let before_run = text[..byte].bytes().rev().take_while(|&b| collapsible_ws_byte(b, sig_nl)).count();
                    let after_run = text[byte..].bytes().take_while(|&b| collapsible_ws_byte(b, sig_nl)).count();
                    if ((backward && before_run > 0) || (!backward && after_run > 0)) && before_run + after_run >= 2 {
                        let from_u16 = pyro_dom::dom::utf16_len(&text[..byte - before_run]);
                        let to_u16 = pyro_dom::dom::utf16_len(&text[..byte + after_run]);
                        return (normalized, Some(((p.0, from_u16), (p.0, to_u16))));
                    }
                }
            }
            let (offset, span) = super::character::step(text, p.1, backward);
            if p == caret && right_ws_end.is_none() && left_ws_start.is_none() {
                normalized = (p.0, offset);
            }
            p.1 = offset;
            if let Some((from, to)) = span {
                // When deleting backward a single leading collapsible ASCII space that is collapsed
                // against a trailing ASCII space in the immediately preceding sibling text node,
                // include that visible trailing space so Backspace removes a visible character.
                if backward
                    && from == 0
                    && to == 1
                    && text.starts_with(' ')
                    && collapses
                {
                    let same_block = layout_block_of(page, dom, p.0, host);
                    let prev_text = dom.prev_sibling(p.0).ok().flatten().and_then(|sib| {
                        if is_text(dom, sib) {
                            Some(sib)
                        } else {
                            let edge = editable_edge(dom, (sib, len(dom, sib)), false);
                            is_text(dom, edge.0).then_some(edge.0)
                        }
                    });
                    if let Some(prev) = prev_text.filter(|&n| {
                        editing_host(dom, n) == Some(host)
                            && layout_block_of(page, dom, n, host) == same_block
                            && rendered(page, dom, n)
                            && dom.char_data(n).ok().is_some_and(|s| s.ends_with(' '))
                            && super::whitespace::collapses(page, dom, n)
                    }) {
                        let prev_len = len(dom, prev);
                        if prev_len > 0 {
                            return (normalized, Some(((prev, prev_len - 1), (p.0, to))));
                        }
                    }
                }
                if !backward
                    && to == len(dom, p.0)
                    && from + 1 == to
                    && text.ends_with(' ')
                    && collapses
                {
                    let same_block = layout_block_of(page, dom, p.0, host);
                    let mut cur = p.0;
                    let next_sib = loop {
                        if let Ok(Some(sib)) = dom.next_sibling(cur) {
                            break Some(sib);
                        }
                        let Ok(Some(parent)) = dom.parent(cur) else { break None };
                        if cur == same_block || parent == host || layout_block_of(page, dom, parent, host) != same_block {
                            break None;
                        }
                        cur = parent;
                    };
                    let next_text = next_sib.and_then(|sib| {
                        if is_text(dom, sib) {
                            Some(sib)
                        } else {
                            let edge = editable_edge(dom, (sib, 0), true);
                            is_text(dom, edge.0).then_some(edge.0)
                        }
                    });
                    if let Some(next) = next_text.filter(|&n| {
                        editing_host(dom, n) == Some(host)
                            && layout_block_of(page, dom, n, host) == same_block
                            && rendered(page, dom, n)
                            && dom.char_data(n).ok().is_some_and(|s| s.starts_with(' '))
                            && super::whitespace::collapses(page, dom, n)
                            && len(dom, n) > 0
                    }) {
                        return (normalized, Some(((p.0, from), (next, 1))));
                    }
                }
                return (normalized, Some(((p.0, from), (p.0, to))));
            }
        }
    }
    let span = at_edge(page, dom, host, p, backward)
        .or_else(|| {
            // If `editable_edge` stepped into an empty element (e.g. `<custom-element></custom-element>`)
            // and no other content was found in `host`, delete that empty element.
            if p.0 != caret.0
                && !is_text(dom, p.0)
                && is_container(dom, p.0)
                && !is_atomic_replaced(dom, p.0)
                && dom.child_count(p.0).ok() == Some(0)
                && is_editable(dom, p.0)
                && editing_host(dom, p.0) == Some(host)
                && !matches!(local(dom, p.0).as_str(), "td" | "th" | "li" | "dt" | "dd" | "caption")
            {
                if let (Ok(Some(parent)), Ok(idx)) = (dom.parent(p.0), dom.index_in_parent(p.0)) {
                    return Some(((parent, idx), (parent, idx + 1)));
                }
            }
            None
        })
        .map(|(mut from, mut to)| {
        // A paragraph boundary cannot merge through text-only elements or
        // across a table cell. Keep the advertised range collapsed there.
        let child_text_only = from.0 == to.0
            && to.1 == from.1 + 1
            && dom
                .child_at(from.0, from.1)
                .ok()
                .flatten()
                .is_some_and(|c| matches!(local(dom, c).as_str(), "script" | "style" | "title"));
        if in_text_only_element(dom, p.0)
            || child_text_only
            || cell(dom, host, from.0) != cell(dom, host, p.0)
            || cell(dom, host, to.0) != cell(dom, host, p.0)
            || (from.0 != to.0
                && (in_text_only_element(dom, from.0)
                    || in_text_only_element(dom, to.0)
                    || cell(dom, host, from.0) != cell(dom, host, to.0)))
        {
            let br_target = if cell(dom, host, from.0) != cell(dom, host, to.0) {
                if backward && cell(dom, host, to.0).is_some() {
                    if local(dom, from.0) == "br" && editing_host(dom, from.0) == Some(host) {
                        dom.parent(from.0).ok().flatten().zip(dom.index_in_parent(from.0).ok()).map(|(bp, bi)| (bp, bi, from.0))
                    } else if !is_text(dom, from.0) && from.1 > 0 {
                        dom.child_at(from.0, from.1 - 1).ok().flatten()
                            .filter(|&c| local(dom, c) == "br" && editing_host(dom, c) == Some(host))
                            .map(|c| (from.0, from.1 - 1, c))
                    } else {
                        None
                    }
                } else if !backward {
                    let next_br = if !is_text(dom, p.0) {
                        dom.child_at(p.0, p.1).ok().flatten()
                    } else if p.1 == len(dom, p.0) {
                        let mut cur = p.0;
                        loop {
                            if let Ok(Some(sib)) = dom.next_sibling(cur) {
                                break Some(sib);
                            }
                            let Some(par) = dom.parent(cur).ok().flatten() else { break None };
                            if par == host || is_block(dom, par) { break None; }
                            cur = par;
                        }
                    } else {
                        None
                    };
                    next_br
                        .filter(|&c| {
                            local(dom, c) == "br"
                                && editing_host(dom, c) == Some(host)
                                && dom.next_sibling(c).ok().flatten().is_none_or(|n| is_layout_block(page, dom, n))
                        })
                        .and_then(|c| dom.parent(c).ok().flatten().zip(dom.index_in_parent(c).ok()).map(|(bp, bi)| (bp, bi, c)))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((bp, bi, _br)) = br_target.filter(|&(bp, _, br)| {
                (bp == host || matches!(local(dom, bp).as_str(), "td" | "th") || (!backward && is_block(dom, bp)))
                    && dom
                        .prev_sibling(br)
                        .ok()
                        .flatten()
                        .is_some_and(|prev| local(dom, prev) != "br" && !is_layout_block(page, dom, prev))
            }) {
                ((bp, bi), (bp, bi + 1))
            } else {
                (p, p)
            }
        } else {
            if from.0 == to.0 && to.1 == from.1 + 1 {
                if let Ok(Some(child)) = dom.child_at(from.0, from.1) {
                    let tag = local(dom, child);
                    if tag == "hr" {
                        if backward {
                            if from.1 > 0 && dom.child_at(from.0, from.1 - 1).ok().flatten().is_some_and(|c| local(dom, c) == "br") {
                                from.1 -= 1;
                            } else {
                                let prev = editable_edge(dom, from, false);
                                if is_text(dom, prev.0) && prev.1 == len(dom, prev.0) {
                                    if let Some(ws) = trailing_collapsed_ws_start(page, dom, host, prev.0) {
                                        from = (prev.0, ws);
                                    }
                                }
                            }
                            if let Some(ws) = right_ws_end {
                                if to.0 != p.0 || to.1 <= ws {
                                    to = (p.0, ws);
                                }
                            } else {
                                let next = editable_edge(dom, to, true);
                                if is_text(dom, next.0) && next.1 == 0 {
                                    if let Some(ws) = leading_collapsed_ws_end(page, dom, host, next.0) {
                                        to = (next.0, ws);
                                    }
                                }
                            }
                        }
                    } else if tag == "br" {
                        if backward {
                            if let Some(ws) = right_ws_end {
                                to = (p.0, ws);
                            }
                        } else {
                            if dom.child_at(to.0, to.1).ok().flatten().is_some_and(|c| local(dom, c) == "hr") {
                                to.1 += 1;
                            } else {
                                let next = editable_edge(dom, to, true);
                                if is_text(dom, next.0) && next.1 == 0 {
                                    if let Some(ws) = leading_collapsed_ws_end(page, dom, host, next.0) {
                                        to = (next.0, ws);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if layout_block_of(page, dom, from.0, host) != layout_block_of(page, dom, to.0, host) {
                if let Some(ws) = left_ws_start {
                    if !backward && from.0 == p.0 {
                        from.1 = from.1.min(ws);
                    }
                } else if is_text(dom, from.0) {
                    if let Some(ws) = trailing_collapsed_ws_start(page, dom, host, from.0) {
                        if from.1 >= ws {
                            from.1 = ws;
                        }
                    }
                }
                if let Some(ws) = right_ws_end {
                    if backward && to.0 == p.0 {
                        to.1 = to.1.max(ws);
                    }
                } else if is_text(dom, to.0) {
                    if let Some(ws) = leading_collapsed_ws_end(page, dom, host, to.0) {
                        if to.1 <= ws {
                            to.1 = ws;
                        }
                    }
                }
            }
            (from, to)
        }
    });
    (normalized, span.or_else(|| (normalized != caret).then_some((p, p))))
}

fn cell(dom: &Dom, host: NodeId, mut n: NodeId) -> Option<NodeId> {
    loop {
        if matches!(local(dom, n).as_str(), "td" | "th" | "caption") {
            return Some(n);
        }
        if n == host {
            return None;
        }
        n = dom.parent_element(n).ok()??;
    }
}

/// Whether a caret can be reached beyond a locked block in this editor.
/// A visible inline object or BR supplies a position, as does editable
/// rendered text. A locked block's own text belongs to neither side.
fn has_content_beyond(page: &PageDom, dom: &Dom, host: NodeId, mut node: NodeId, backward: bool) -> bool {
    let layout = page.layout();
    while node != host {
        let sibling = if backward { dom.prev_sibling(node) } else { dom.next_sibling(node) };
        let Some(next) = sibling.ok().flatten() else {
            let Some(parent) = dom.parent(node).ok().flatten() else { break };
            node = parent;
            continue;
        };
        node = next;
        let Ok(mut subtree) = dom.descendants(node) else { continue };
        if subtree.any(|n| {
            if is_text(dom, n) {
                let text = dom.char_data(n).unwrap_or("");
                return !text.is_empty() && editing_host(dom, n) == Some(host) && rendered(page, dom, n)
                    && (text.chars().any(|c| !matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'))
                        || layout.text_rect(dom, n).is_some_and(|r| r.width > 0.0));
            }
            if dom.node_type(n).ok() != Some(NodeType::Element) || !rendered(page, dom, n) {
                return false;
            }
            if editing_host(dom, n) == Some(host) {
                return !is_container(dom, n);
            }
            dom.parent(n).ok().flatten().is_some_and(|parent| editing_host(dom, parent) == Some(host))
                && !is_editable(dom, n)
                && layout.style().computed(dom, n).is_some_and(|s| s.box_kind == pyro_dom::style::BoxKind::Inline)
        }) {
            return true;
        }
    }
    false
}

fn at_edge(page: &PageDom, dom: &Dom, host: NodeId, p: Point, backward: bool) -> Option<(Point, Point)> {
    // Walk out of the inline ancestry at an edge, staying inside the host.
    let mut node = p.0;
    let mut sibling = if is_text(dom, node) {
        None
    } else {
        let index = if backward { p.1.checked_sub(1) } else { Some(p.1) };
        index.and_then(|i| dom.child_at(node, i).ok().flatten())
    };
    let mut skipped = false;
    let mut first_skipped_empty: Option<NodeId> = None;
    let (sibling, edge) = loop {
        while sibling.is_none() && node != host {
            sibling = if backward { dom.prev_sibling(node) } else { dom.next_sibling(node) }.ok()?;
            node = dom.parent(node).ok()??;
        }
        let Some(candidate) = sibling else {
            if backward {
                let block = layout_block_of(page, dom, p.0, host);
                if block != host && placeholder_block_in(page, dom, block) {
                    if let Some(parent) = dom.parent(block).ok().flatten() {
                        let flex_grid_first = parent != host
                            && dom.prev_sibling(block).ok().flatten().is_none()
                            && matches!(
                                page.layout().computed_style_value(dom, parent, "display").as_str(),
                                "flex" | "inline-flex" | "grid" | "inline-grid"
                            );
                        if !flex_grid_first {
                            if let Ok(idx) = dom.index_in_parent(block) {
                                return Some(((parent, idx), (block, len(dom, block))));
                            }
                        }
                    }
                }
            }
            if let Some(empty) = first_skipped_empty {
                if let (Ok(Some(parent)), Ok(idx)) = (dom.parent(empty), dom.index_in_parent(empty)) {
                    return Some(((parent, idx), (parent, idx + 1)));
                }
            }
            return skipped.then_some((p, p));
        };
        if !is_text(dom, candidate) && dom.node_type(candidate).ok() != Some(NodeType::Element) {
            skipped = true;
            node = candidate;
            sibling = None;
            continue;
        }
        if !rendered(page, dom, candidate) {
            // visibility can be overridden on descendants. Continue at a
            // visible leaf if this subtree has one; display:none cannot.
            let el = if dom.node_type(candidate).ok() == Some(NodeType::Element) {
                Some(candidate)
            } else {
                dom.parent_element(candidate).ok().flatten()
            };
            if el.is_some_and(|el| {
                page.layout().computed_style_value(dom, el, "display") != "none"
                    && page.layout().computed_style_value(dom, el, "visibility") != "visible"
            }) {
                let leaves = dom.descendants(candidate).ok()?.skip(1).filter(|&n| {
                    ((is_text(dom, n) && len(dom, n) > 0)
                        || (dom.node_type(n).ok() == Some(NodeType::Element) && !is_container(dom, n)))
                        && rendered(page, dom, n)
                });
                let visible = if backward { leaves.last() } else { leaves.into_iter().next() };
                if let Some(leaf) = visible {
                    if editing_host(dom, leaf) != Some(host) {
                        return Some((p, p));
                    }
                    sibling = Some(leaf);
                    node = dom.parent(leaf).ok()??;
                    continue;
                }
            }
            skipped = true;
            node = candidate;
            sibling = None;
            continue;
        }
        if editing_host(dom, candidate) != Some(host) {
            // Non-editable children are atomic to this editor. Remove their
            // element, if targeted, without ever modifying its descendants.
            let parent = dom.parent(candidate).ok()??;
            if editing_host(dom, parent) == Some(host)
                && !is_editable(dom, candidate)
                && dom.node_type(candidate).ok() == Some(NodeType::Element)
            {
                let block = layout_block_of(page, dom, p.0, host);
                if backward
                    && is_layout_block(page, dom, candidate)
                    && block != host
                    && dom.parent(block).ok()? == Some(parent)
                    && dom.next_sibling(candidate).ok()? == Some(block)
                    && placeholder_block_in(page, dom, block)
                {
                    return Some(((parent, dom.index_in_parent(block).ok()?), (block, len(dom, block))));
                }
                // A terminal locked block has no editable position to delete
                // towards. Between two runs of content it remains atomic.
                if is_text(dom, editable_edge(dom, p, backward).0)
                    && page.layout().style().computed(dom, candidate).is_some_and(|s| s.box_kind == pyro_dom::style::BoxKind::Block)
                    && !has_content_beyond(page, dom, host, candidate, backward)
                {
                    return Some((p, p));
                }
                let at = dom.index_in_parent(candidate).ok()?;
                return Some(((parent, at), (parent, at + 1)));
            }
            return Some((p, p));
        }
        if is_container(dom, candidate)
            && !is_atomic_replaced(dom, candidate)
            && dom.child_count(candidate).ok() == Some(0)
            && is_editable(dom, candidate)
            && editing_host(dom, candidate) == Some(host)
            && !matches!(local(dom, candidate).as_str(), "td" | "th" | "li" | "dt" | "dd" | "caption")
        {
            skipped = true;
            if first_skipped_empty.is_none() {
                first_skipped_empty = Some(candidate);
            }
            node = candidate;
            sibling = None;
            continue;
        }
        let edge = if is_text(dom, candidate) || (is_container(dom, candidate) && !is_atomic_replaced(dom, candidate)) {
            editable_edge(dom, (candidate, if backward { len(dom, candidate) } else { 0 }), !backward)
        } else {
            (candidate, 0)
        };
        let collapsed_inter_block_ws = is_text(dom, edge.0)
            && (layout_block_of(page, dom, edge.0, host) != layout_block_of(page, dom, p.0, host)
                || (p.0 == host && !is_text(dom, p.0)))
            && super::whitespace::collapses(page, dom, edge.0)
            && dom.char_data(edge.0).ok().is_some_and(|s| !s.is_empty() && s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')))
            && page.layout().text_rect(dom, edge.0).is_none_or(|r| r.width == 0.0);
        if !rendered(page, dom, edge.0) || (is_text(dom, edge.0) && len(dom, edge.0) == 0) || collapsed_inter_block_ws {
            skipped = true;
            node = edge.0;
            sibling = None;
            continue;
        }
        if !is_text(dom, edge.0) && is_container(dom, edge.0) && !is_atomic_replaced(dom, edge.0) {
            let at = if backward { edge.1.checked_sub(1) } else { Some(edge.1) };
            let adj = at.and_then(|i| dom.child_at(edge.0, i).ok().flatten());
            let same_block = layout_block_of(page, dom, edge.0, host) == layout_block_of(page, dom, p.0, host);
            let noneditable_adj = matches!(local(dom, edge.0).as_str(), "ul" | "ol")
                && adj.is_some_and(|c| editing_host(dom, c) != Some(host) && !is_editable(dom, c));
            let non_element_adj = adj.is_some_and(|c| !is_text(dom, c) && dom.node_type(c).ok() != Some(NodeType::Element));
            if same_block || noneditable_adj || non_element_adj {
                // An inline formatting shell or list container can end at an empty child or at
                // a non-editable/replaced/comment child. Continue from that boundary.
                sibling = adj;
                node = edge.0;
                skipped = true;
                continue;
            }
        }
        break (candidate, edge);
    };
    if layout_block_of(page, dom, edge.0, host) != layout_block_of(page, dom, p.0, host) {
        if local(dom, edge.0) == "hr" && editing_host(dom, edge.0) == Some(host) {
            let parent = dom.parent(edge.0).ok()??;
            let offset = dom.index_in_parent(edge.0).ok()?;
            return Some(((parent, offset), (parent, offset + 1)));
        }
        let edge = if backward
            && super::is_user_input()
            && !is_text(dom, edge.0)
            && edge.1 > 0
            && !super::placeholder_block_in(page, dom, layout_block_of(page, dom, edge.0, host))
            && dom.child_at(edge.0, edge.1 - 1).ok().flatten().is_some_and(|br| {
                local(dom, br) == "br" && editing_host(dom, br) == Some(host)
            })
        {
            (edge.0, edge.1 - 1)
        } else {
            edge
        };
        let to_p = if backward {
            let to_block = layout_block_of(page, dom, p.0, host);
            let from_block = layout_block_of(page, dom, edge.0, host);
            if to_block != host
                && super::placeholder_block_in(page, dom, to_block)
                && !super::placeholder_block_in(page, dom, from_block)
            {
                (to_block, len(dom, to_block))
            } else {
                p
            }
        } else {
            p
        };
        return Some(if backward { (edge, to_p) } else { (p, edge) });
    }
    if is_text(dom, edge.0) {
        return character(dom, edge, backward);
    }
    if !is_container(dom, sibling) || is_atomic_replaced(dom, sibling) {
        // A trailing break holding open its block is not a character. A
        // forward deletion can instead cross the next paragraph boundary.
        let block = layout_block_of(page, dom, sibling, host);
        let trailing_collapsed_only = |start_node: NodeId| {
            let mut cur = next_in_block(dom, host, start_node);
            while let Some(n) = cur {
                if layout_block_of(page, dom, n, host) != block {
                    break;
                }
                let ok_ws = is_text(dom, n)
                    && super::whitespace::collapses(page, dom, n)
                    && dom.char_data(n).ok().is_some_and(|s| s.bytes().all(|b| b.is_ascii_whitespace()))
                    && page.layout().text_rect(dom, n).is_none_or(|r| r.width == 0.0);
                if !ok_ws && rendered(page, dom, n) {
                    return false;
                }
                cur = next_in_block(dom, host, n);
            }
            true
        };
        if local(dom, sibling) == "br"
            && (next_in_block(dom, host, sibling).is_none_or(|n| is_layout_block(page, dom, n))
                || (block != host && trailing_collapsed_only(sibling)))
        {
            if !backward {
                let after = if block != host
                    && !dom.next_sibling(sibling).ok().flatten().is_some_and(|n| is_layout_block(page, dom, n))
                {
                    dom.parent(block).ok().flatten().zip(dom.index_in_parent(block).ok()).map(|(p, i)| (p, i + 1))
                } else {
                    let mut cur = sibling;
                    loop {
                        let Some(p_cur) = dom.parent(cur).ok().flatten() else { break None };
                        if p_cur == host || dom.next_sibling(cur).ok().flatten().is_some() {
                            break dom.index_in_parent(cur).ok().map(|i| (p_cur, i + 1));
                        }
                        cur = p_cur;
                    }
                };
                if let Some(after) = after {
                    if let Some((from, to)) = at_edge(page, dom, host, after, false) {
                        // Crossing from <p>abc<br></p> into anonymous text `def` hits `at_edge`'s
                        // single-character branch `("def", 0)->("def", 1)`. Stop at `from` (`("def", 0)`).
                        let dest = if from != to && is_text(dom, from.0) && from.0 == to.0 && from.1 == 0
                            && layout_block_of(page, dom, from.0, host) != block
                        {
                            from
                        } else {
                            to
                        };
                        let dest_block = layout_block_of(page, dom, dest.0, host);
                        if from != to && dest_block != block {
                            let nested = dom.contains(block, dest_block).unwrap_or(false)
                                || dom.contains(dest_block, block).unwrap_or(false);
                            let start_at = if block != host && super::placeholder_block_in(page, dom, block) {
                                (block, 0)
                            } else if nested && super::is_user_input() {
                                dom.parent(sibling)
                                    .ok()
                                    .flatten()
                                    .zip(dom.index_in_parent(sibling).ok())
                                    .unwrap_or(p)
                            } else {
                                p
                            };
                            return Some((start_at, dest));
                        }
                    }
                }
            }
            return Some((p, p));
        }
        let parent = dom.parent(sibling).ok()??;
        let offset = dom.index_in_parent(sibling).ok()?;
        return Some(((parent, offset), (parent, offset + 1)));
    }
    None
}
