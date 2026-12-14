//! Structural indent and outdent of the paragraphs intersecting a selection.
use super::alignment::{self, Paragraph};
use crate::{
    editing::{self, Point},
    page::PageDom,
};
use pyro_dom::stylo::declarations::DeclarationBlock;
use pyro_dom::{Dom, NodeId};
use std::rc::Rc;

fn property_of_indent(s: &str) -> bool {
    ["margin", "border", "padding"]
        .iter()
        .any(|p| s == *p || s.strip_prefix(*p).is_some_and(|rest| rest.starts_with('-')))
}

fn is_indent(dom: &Dom, el: NodeId) -> bool {
    if !dom.element(el).is_ok_and(|e| e.is_html()) {
        return false;
    }
    match editing::local(dom, el).as_str() {
        "blockquote" => true,
        "div" => dom.get_attribute(el, "style").ok().flatten().is_some_and(|s| {
            DeclarationBlock::parse(s).names().iter().any(|s| s == "margin" || s.starts_with("margin-"))
        }),
        _ => false,
    }
}

/// An indentation element can be joined if its only attributes are dir
/// and an inline style containing only indentation-related properties.
fn simple_indent(dom: &Dom, node: NodeId) -> bool {
    is_indent(dom, node)
        && dom.attributes(node).is_ok_and(|attrs| {
            attrs.iter().all(|a| {
                a.name.ns.is_empty()
                    && match &*a.name.local {
                        "dir" => true,
                        "style" => {
                            DeclarationBlock::parse(&a.value).names().iter().all(|name| property_of_indent(name))
                        }
                        _ => false,
                    }
            })
        })
}

fn list(dom: &Dom, n: NodeId) -> bool {
    matches!(editing::local(dom, n).as_str(), "ol" | "ul")
}

fn ancestor(dom: &Dom, mut n: NodeId, host: NodeId, predicate: impl Fn(&Dom, NodeId) -> bool) -> Option<NodeId> {
    while n != host {
        if editing::editing_host(dom, n) != Some(host) {
            break;
        }
        if predicate(dom, n) {
            return Some(n);
        }
        n = dom.parent_element(n).ok()??;
    }
    None
}

fn run(dom: &Dom, first: NodeId, last: NodeId) -> Vec<NodeId> {
    let mut nodes = vec![first];
    let mut n = first;
    while n != last {
        let Some(next) = dom.next_sibling(n).ok().flatten() else {
            return Vec::new();
        };
        n = next;
        nodes.push(n);
    }
    nodes
}

fn wrapper_for(dom: &Dom, node: NodeId, host: NodeId) -> Option<NodeId> {
    let parent = dom.parent_element(node).ok()??;
    ancestor(dom, parent, host, |d, n| simple_indent(d, n) || list(d, n))
        .or_else(|| ancestor(dom, parent, host, |d, n| is_indent(d, n) || list(d, n)))
}

fn split_li_mixed_blocks(dom: &mut Dom, li: NodeId, separator: &str, points: &mut [Point; 2]) -> Option<()> {
    let kids: Vec<NodeId> = dom.children(li).ok()?.collect();
    let has_block = kids.iter().any(|&c| {
        editing::is_block(dom, c)
            || matches!(
                editing::local(dom, c).as_str(),
                "table" | "xmp" | "listing" | "address" | "article" | "aside" | "figure" | "figcaption" | "main" | "nav"
            )
    });
    if !has_block {
        rename(dom, li, separator, points)?;
        return Some(());
    }
    let parent = dom.parent(li).ok()??;
    let doc = dom.node_document(li).ok()?;
    let mut run: Option<NodeId> = None;
    for child in kids {
        let is_blk = editing::is_block(dom, child)
            || matches!(
                editing::local(dom, child).as_str(),
                "table" | "xmp" | "listing" | "address" | "article" | "aside" | "figure" | "figcaption" | "main" | "nav"
            );
        if is_blk {
            run = None;
            let li_idx = dom.index_in_parent(li).ok()?;
            let c_idx = dom.index_in_parent(child).ok()?;
            for p in &mut *points {
                if p.0 == li && p.1 == c_idx {
                    *p = (parent, li_idx);
                } else if p.0 == li && p.1 > c_idx {
                    p.1 -= 1;
                } else if p.0 == parent && p.1 >= li_idx {
                    p.1 += 1;
                }
            }
            dom.insert_before(parent, child, Some(li)).ok()?;
        } else {
            let wrapper = match run {
                Some(w) => w,
                None => {
                    let w = dom.create_element(doc, separator).ok()?;
                    dom.insert_before(parent, w, Some(li)).ok()?;
                    run = Some(w);
                    w
                }
            };
            let w_len = dom.child_count(wrapper).ok()?;
            let c_idx = dom.index_in_parent(child).ok()?;
            for p in &mut *points {
                if p.0 == li && p.1 == c_idx {
                    *p = (wrapper, w_len);
                } else if p.0 == li && p.1 > c_idx {
                    p.1 -= 1;
                }
            }
            dom.append_child(wrapper, child).ok()?;
        }
    }
    unwrap(dom, li, points)
}

/// Normalize mixed inline/sublist `<li>` items inside `parent_list` intersecting
/// `[start, end]` into separate `<li>` items and sibling sublists so outdenting
/// preserves sublists and surrounding inline content cleanly.
fn normalize_sublists_in(dom: &mut Dom, host: NodeId, start: Point, end: Point, increase: bool, points: &mut [Point; 2]) {
    normalize_sublists_for_toggle(dom, host, None, start, end, increase, points);
}

/// Normalize mixed inline/sublist `<li>` items; when `toggle_tag` is `Some(t)`,
/// items in a different-type list are split only when the selection starts inside
/// a child sublist or extends past the `<li>`.
pub(super) fn normalize_sublists_for_toggle(
    dom: &mut Dom,
    host: NodeId,
    toggle_tag: Option<&str>,
    start: Point,
    end: Point,
    increase: bool,
    points: &mut [Point; 2],
) {
    let Ok(all_nodes) = dom.descendants(host) else { return };
    let mut lis = Vec::new();
    for n in all_nodes.skip(1) {
        if editing::local(dom, n) != "li" || editing::editing_host(dom, n) != Some(host) {
            continue;
        }
        let has_sublist = dom.children(n).ok().is_some_and(|mut cs| cs.any(|c| list(dom, c)));
        let Some(parent_el) = dom.parent_element(n).ok().flatten().filter(|&p| list(dom, p)) else {
            continue;
        };
        if !has_sublist {
            continue;
        }
        if increase {
            let last_sublist_idx = dom
                .children(n)
                .ok()
                .and_then(|cs| cs.enumerate().filter(|&(_, c)| list(dom, c)).map(|(i, _)| i as u32).last());
            if let Some(idx) = last_sublist_idx {
                if crate::range::compare_boundary_points_dom(dom, (n, idx + 1), start) <= 0 {
                    continue;
                }
            }
        }
        let (Ok(Some(parent)), Ok(idx)) = (dom.parent(n), dom.index_in_parent(n)) else { continue };
        if crate::range::compare_boundary_points_dom(dom, (parent, idx), end) <= 0
            && crate::range::compare_boundary_points_dom(dom, start, (parent, idx + 1)) <= 0
        {
            if let Some(target_tag) = toggle_tag {
                if editing::local(dom, parent_el) != target_tag {
                    let starts_in_sub = dom
                        .children(n)
                        .ok()
                        .is_some_and(|mut cs| cs.any(|c| list(dom, c) && dom.contains(c, start.0).unwrap_or(false)));
                    let spans_past = crate::range::compare_boundary_points_dom(dom, (parent, idx + 1), end) <= 0;
                    if !starts_in_sub && !spans_past {
                        continue;
                    }
                }
            }
            lis.push(n);
        }
    }
    for li in lis {
        let Some(parent_list) = dom.parent(li).ok().flatten() else { continue };
        let Ok(doc) = dom.node_document(li) else { continue };
        let children: Vec<NodeId> = dom.children(li).map(|c| c.collect()).unwrap_or_default();
        if children.len() <= 1 {
            continue;
        }
        let mut current_li: Option<NodeId> = None;
        for child in children {
            if list(dom, child) {
                current_li = None;
                let li_idx = dom.index_in_parent(li).unwrap_or(0);
                let c_idx = dom.index_in_parent(child).unwrap_or(0);
                for p in &mut *points {
                    if p.0 == li && p.1 == c_idx {
                        *p = (parent_list, li_idx);
                    } else if p.0 == li && p.1 > c_idx {
                        p.1 -= 1;
                    } else if p.0 == parent_list && p.1 >= li_idx {
                        p.1 += 1;
                    }
                }
                let _ = dom.insert_before(parent_list, child, Some(li));
            } else {
                let target_li = match current_li {
                    Some(t) => t,
                    None => {
                        let Ok(t) = dom.create_element(doc, "li") else { break };
                        let li_idx = dom.index_in_parent(li).unwrap_or(0);
                        for p in &mut *points {
                            if p.0 == parent_list && p.1 >= li_idx {
                                p.1 += 1;
                            }
                        }
                        let _ = dom.insert_before(parent_list, t, Some(li));
                        current_li = Some(t);
                        t
                    }
                };
                let t_len = dom.child_count(target_li).unwrap_or(0);
                let c_idx = dom.index_in_parent(child).unwrap_or(0);
                for p in &mut *points {
                    if p.0 == li && p.1 == c_idx {
                        *p = (target_li, t_len);
                    } else if p.0 == li && p.1 > c_idx {
                        p.1 -= 1;
                    }
                }
                let _ = dom.append_child(target_li, child);
            }
        }
        let _ = unwrap(dom, li, points);
    }
}

pub(super) fn unwrap(dom: &mut Dom, el: NodeId, points: &mut [Point; 2]) -> Option<()> {
    let p = dom.parent(el).ok()??;
    let at = dom.index_in_parent(el).ok()?;
    let count = dom.child_count(el).ok()?;
    for point in &mut *points {
        if point.0 == el {
            *point = (p, at + point.1);
        } else if point.0 == p && point.1 > at {
            point.1 = point.1 - 1 + count;
        }
    }
    while let Some(child) = dom.first_child(el).ok()? {
        dom.insert_before(p, child, Some(el)).ok()?;
    }
    dom.remove_child(p, el).ok()?;
    Some(())
}

pub(super) fn rename(dom: &mut Dom, node: NodeId, tag: &str, points: &mut [Point; 2]) -> Option<NodeId> {
    let parent = dom.parent(node).ok()??;
    let el = dom.create_element(dom.node_document(parent).ok()?, tag).ok()?;
    for a in dom.attributes(node).ok()?.to_vec() {
        let ns = (!a.name.ns.is_empty()).then_some(&*a.name.ns);
        dom.set_attribute_ns(el, ns, &a.qualified_name(), &a.value).ok()?;
    }
    while let Some(n) = dom.first_child(node).ok()? {
        dom.append_child(el, n).ok()?;
    }
    dom.replace_child(parent, el, node).ok()?;
    for p in points {
        if p.0 == node {
            p.0 = el;
        }
    }
    Some(el)
}

fn inline_leaf(dom: &Dom, n: NodeId) -> bool {
    editing::is_text(dom, n) || (!editing::is_block(dom, n) && editing::local(dom, n) != "br")
}

fn remove_node_adjust(dom: &mut Dom, node: NodeId, points: &mut [Point; 2]) -> Option<()> {
    let p = dom.parent(node).ok()??;
    let ix = dom.index_in_parent(node).ok()?;
    for point in points {
        if point.0 == node {
            *point = (p, ix);
        } else if point.0 == p && point.1 > ix {
            point.1 -= 1;
        }
    }
    dom.remove_child(p, node).ok()?;
    Some(())
}

fn remove_break_with_empty_parents(
    dom: &mut Dom,
    host: NodeId,
    stop: NodeId,
    br: NodeId,
    points: &mut [Point; 2],
) -> Option<()> {
    let mut child = br;
    while let Some(p) = dom.parent(child).ok()? {
        remove_node_adjust(dom, child, points)?;
        if p == host || p == stop || dom.child_count(p).ok()? > 0 {
            break;
        }
        child = p;
    }
    Some(())
}

fn indent_line(
    dom: &mut Dom,
    host: NodeId,
    block: NodeId,
    first: NodeId,
    last: NodeId,
    trailing_break: Option<NodeId>,
    has_next_line: bool,
    points: &mut [Point; 2],
) -> Option<Vec<NodeId>> {
    let block = if dom.contains(block, first).ok()? { block } else { editing::block_of(dom, first, host) };
    let split_block = block != host
        && matches!(editing::local(dom, block).as_str(), "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
    if split_block {
        let el = alignment::align_line(dom, host, block, first, last, trailing_break, points)?;
        if dom.child_count(el).ok() == Some(1)
            && dom.first_child(el).ok().flatten().is_some_and(|c| editing::local(dom, c) == "br")
        {
            let br = dom.first_child(el).ok()??;
            unwrap(dom, el, points)?;
            return Some(vec![br]);
        }
        return Some(vec![el]);
    }
    let left = alignment::split_edge(dom, block, first, false, points)?;
    let right = alignment::split_edge(dom, block, last, true, points)?;
    let mut nodes = run(dom, left, right);
    if nodes.len() > 1 && editing::local(dom, first) == "br" {
        if let Some(p) = dom.parent(first).ok().flatten() {
            if p != block && dom.child_count(p).ok() == Some(1) {
                let first_node = nodes.remove(0);
                remove_node_adjust(dom, first_node, points)?;
            }
        }
    }
    if nodes.len() == 1 && first == last && editing::local(dom, first) == "br" && nodes[0] != first {
        while let Some(p) = dom.parent(first).ok().flatten() {
            if p == block || dom.child_count(p).ok() != Some(1) {
                break;
            }
            unwrap(dom, p, points)?;
        }
        if dom.parent(first).ok().flatten() == Some(block) {
            nodes[0] = first;
        }
    }
    if let Some(br) = trailing_break.filter(|&br| br != first) {
        if has_next_line && dom.parent(br).ok().flatten() == Some(block) {
            if !nodes.contains(&br) {
                nodes.push(br);
            }
        } else if !has_next_line {
            remove_break_with_empty_parents(dom, host, block, br, points)?;
        }
    }
    Some(nodes)
}

fn indent(dom: &mut Dom, nodes: &[NodeId], host: NodeId, points: &mut [Point; 2]) -> Option<()> {
    let first = *nodes.first()?;
    let last = *nodes.last()?;
    let parent = dom.parent(first).ok()??;
    let tag = if list(dom, parent) { editing::local(dom, parent) } else { "blockquote".into() };
    // Only join simple adjacent wrappers. Keep cited or independently
    // styled quotations as distinct elements.
    let simple = |n: NodeId| {
        editing::editing_host(dom, n) == Some(host)
            && if tag == "blockquote" { simple_indent(dom, n) } else { list(dom, n) && editing::local(dom, n) == tag }
    };
    let is_ws = |n: NodeId| {
        editing::is_text(dom, n) && dom.char_data(n).is_ok_and(|s| s.chars().all(char::is_whitespace))
    };
    let mut left_ws = Vec::new();
    let mut prev = dom.prev_sibling(first).ok()?;
    while prev.is_some_and(&is_ws) {
        let n = prev?;
        left_ws.push(n);
        prev = dom.prev_sibling(n).ok()?;
    }
    left_ws.reverse();
    let mut left = prev.filter(|&n| simple(n));
    let mut right_ws = Vec::new();
    let mut next = dom.next_sibling(last).ok()?;
    while next.is_some_and(&is_ws) {
        let n = next?;
        right_ws.push(n);
        next = dom.next_sibling(n).ok()?;
    }
    let right = next.filter(|&n| simple(n));
    if left.is_none() && list(dom, parent) {
        if let Some(prev_li) = prev.filter(|&n| editing::local(dom, n) == "li") {
            let mut last_child = dom.last_child(prev_li).ok().flatten();
            let mut trailing_ws = Vec::new();
            while let Some(c) = last_child.filter(|&n| {
                editing::is_text(dom, n) && dom.char_data(n).is_ok_and(|s| s.chars().all(char::is_whitespace))
            }) {
                trailing_ws.push(c);
                last_child = dom.prev_sibling(c).ok().flatten();
            }
            if let Some(sub) = last_child.filter(|&n| {
                editing::editing_host(dom, n) == Some(host)
                    && list(dom, n)
                    && editing::local(dom, n) == tag
                    && dom.prev_sibling(n).ok().flatten().is_some()
            }) {
                for ws in trailing_ws.into_iter().rev() {
                    let _ = dom.append_child(sub, ws);
                }
                let ins_at = dom.index_in_parent(prev_li).ok()? + 1;
                let next_sib = dom.next_sibling(prev_li).ok().flatten();
                dom.insert_before(parent, sub, next_sib).ok()?;
                for point in &mut *points {
                    if point.0 == parent && point.1 >= ins_at {
                        point.1 += 1;
                    }
                }
                left = Some(sub);
            }
        }
    }
    let mut move_nodes = Vec::with_capacity(left_ws.len() + nodes.len() + right_ws.len());
    if left.is_some() {
        move_nodes.extend(left_ws);
    }
    move_nodes.extend_from_slice(nodes);
    if right.is_some() {
        move_nodes.extend(right_ws);
    }
    let mut at = dom.index_in_parent(*move_nodes.first()?).ok()?;
    let created = left.is_none() && right.is_none();
    if created && tag == "blockquote" {
        if let Some(prev_br) = dom.prev_sibling(*move_nodes.first()?).ok().flatten() {
            if editing::local(dom, prev_br) == "br"
                && dom.prev_sibling(prev_br).ok().flatten().is_some_and(|n| inline_leaf(dom, n))
            {
                remove_node_adjust(dom, prev_br, points)?;
                at -= 1;
            }
        }
    }
    let wrapper = if let Some(el) = left.or(right) {
        el
    } else {
        let el = dom.create_element(dom.node_document(parent).ok()?, &tag).ok()?;
        dom.insert_before(parent, el, Some(first)).ok()?;
        el
    };
    let mut offset = if left.is_some() { dom.child_count(wrapper).ok()? } else { 0 };
    let before = if right == Some(wrapper) { dom.first_child(wrapper).ok()? } else { None };
    let sep_left = left.is_some()
        && tag == "blockquote"
        && dom.last_child(wrapper).ok().flatten().is_some_and(|n| inline_leaf(dom, n))
        && nodes.first().is_some_and(|&n| inline_leaf(dom, n));
    if sep_left {
        if let Ok(br) = dom.create_element(dom.node_document(wrapper).ok()?, "br") {
            let _ = dom.append_child(wrapper, br);
            offset += 1;
        }
    }
    let sep_right = right == Some(wrapper)
        && tag == "blockquote"
        && before.is_some_and(|n| inline_leaf(dom, n))
        && nodes.last().is_some_and(|&n| inline_leaf(dom, n));
    for &n in &move_nodes {
        dom.insert_before(wrapper, n, before).ok()?;
    }
    let count = move_nodes.len() as u32;
    for point in &mut *points {
        if point.0 == parent && point.1 >= at {
            if point.1 <= at + count {
                *point = (wrapper, offset + point.1 - at);
            } else {
                point.1 = point.1 - count + u32::from(created);
            }
        } else if point.0 == wrapper && before.is_some() {
            point.1 += count;
        }
    }
    if sep_right {
        if let Ok(br) = dom.create_element(dom.node_document(wrapper).ok()?, "br") {
            if dom.insert_before(wrapper, br, before).is_ok() {
                for point in &mut *points {
                    if point.0 == wrapper && point.1 >= count {
                        point.1 += 1;
                    }
                }
            }
        }
    }
    if left.is_some() {
        if let Some(next) = right {
            if tag == "blockquote"
                && nodes.last().is_some_and(|&n| inline_leaf(dom, n))
                && dom.first_child(next).ok().flatten().is_some_and(|n| inline_leaf(dom, n))
            {
                let doc = dom.node_document(wrapper).ok()?;
                let br = dom.create_element(doc, "br").ok()?;
                dom.append_child(wrapper, br).ok()?;
            }
            let existing = dom.child_count(wrapper).ok()?;
            let index = dom.index_in_parent(next).ok()?;
            for point in &mut *points {
                if point.0 == next {
                    *point = (wrapper, existing + point.1);
                } else if point.0 == parent && point.1 > index {
                    point.1 -= 1;
                }
            }
            while let Some(child) = dom.first_child(next).ok()? {
                dom.append_child(wrapper, child).ok()?;
            }
            dom.remove_child(parent, next).ok()?;
        }
    }
    Some(())
}

fn wrap_blockquote(
    dom: &mut Dom,
    parent: NodeId,
    nodes: &[NodeId],
    before: Option<NodeId>,
    points: &mut [Point; 2],
) -> Option<()> {
    let is_ws = |d: &Dom, n: NodeId| {
        editing::is_text(d, n) && d.char_data(n).is_ok_and(|s| s.chars().all(char::is_whitespace))
    };
    if nodes.is_empty() || nodes.iter().all(|&n| is_ws(dom, n)) {
        return Some(());
    }
    let at = dom.index_in_parent(*nodes.first()?).ok()?;
    let bq = dom.create_element(dom.node_document(parent).ok()?, "blockquote").ok()?;
    dom.insert_before(parent, bq, before).ok()?;
    let count = nodes.len() as u32;
    for &n in nodes {
        dom.append_child(bq, n).ok()?;
    }
    for point in points {
        if point.0 == parent && point.1 >= at {
            if point.1 <= at + count {
                *point = (bq, point.1 - at);
            } else {
                point.1 = point.1 - count + 1;
            }
        }
    }
    Some(())
}

fn outdent_from_indent(
    dom: &mut Dom,
    nodes: &[NodeId],
    outer: NodeId,
    points: &mut [Point; 2],
) -> Option<()> {
    let first = *nodes.first()?;
    let mut ancestors = Vec::new();
    let mut cur = dom.parent_element(first).ok()?;
    while let Some(a) = cur {
        ancestors.push(a);
        if a == outer {
            break;
        }
        cur = dom.parent_element(a).ok()?;
    }
    if ancestors.last().copied() != Some(outer) {
        return None;
    }
    let mut target_first = first;
    let mut target_last = *nodes.last()?;
    for &anc in &ancestors {
        let kids: Vec<NodeId> = dom.children(anc).ok()?.collect();
        let start_idx = kids.iter().position(|&k| k == target_first)?;
        let end_idx = kids.iter().position(|&k| k == target_last)?;
        if start_idx > 0 {
            wrap_blockquote(dom, anc, &kids[..start_idx], Some(target_first), points)?;
        }
        if end_idx + 1 < kids.len() {
            let after_ref = dom.next_sibling(target_last).ok()?;
            wrap_blockquote(dom, anc, &kids[end_idx + 1..], after_ref, points)?;
        }
        target_first = anc;
        target_last = anc;
    }
    dom.remove_attribute(outer, "dir").ok()?;
    if let Some(text) = dom.get_attribute(outer, "style").ok()? {
        let mut s = DeclarationBlock::parse(text);
        for name in s.names() {
            if property_of_indent(&name) {
                s.remove(&name);
            }
        }
        if s.is_empty() {
            dom.remove_attribute(outer, "style").ok()?;
        } else {
            dom.set_attribute(outer, "style", &s.css_text()).ok()?;
        }
    }
    if dom.attributes(outer).ok()?.is_empty() {
        unwrap(dom, outer, points)
    } else {
        if editing::local(dom, outer) != "div" {
            rename(dom, outer, "div", points)?;
        }
        Some(())
    }
}

fn outdent(page: &PageDom, dom: &mut Dom, nodes: &[NodeId], host: NodeId, points: &mut [Point; 2]) -> Option<()> {
    let first = *nodes.first()?;
    let last = *nodes.last()?;
    let outer = wrapper_for(dom, first, host)?;
    if !list(dom, outer) {
        return outdent_from_indent(dom, nodes, outer, points);
    }
    let parent = dom.parent_element(outer).ok()??;
    // Split only the ancestor portions outside the selected paragraphs.
    // A boundary at the split can be expressed as either the end of
    // the left list or the beginning of its right fragment. Keep selected
    // element offsets attached to the selected run.
    let offsets = points.map(|(n, off)| {
        if n != outer || dom.parent(first).ok()? != Some(outer) || dom.parent(last).ok()? != Some(outer) {
            return None;
        }
        let start = dom.index_in_parent(first).ok()?;
        (off >= start && off <= dom.index_in_parent(last).ok()? + 1).then(|| off - start)
    });
    let right_item = if dom.parent(last).ok()? == Some(outer) { dom.next_sibling(last).ok()? } else { None };
    let middle = alignment::split_edge(dom, parent, first, false, points)?;
    alignment::split_edge(dom, parent, last, true, points)?;
    let middle_tag = editing::local(dom, middle);
    let is_ws_text = |dom: &pyro_dom::Dom, id: NodeId| {
        editing::is_text(dom, id)
            && dom.char_data(id).is_ok_and(|s| s.chars().all(char::is_whitespace))
    };
    let left = dom.prev_sibling(middle).ok().flatten();
    let right = dom.next_sibling(middle).ok().flatten();
    for (side, is_left) in [(left, true), (right, false)] {
        let Some(side) = side else { continue };
        if editing::local(dom, side) != middle_tag || (!list(dom, side) && !is_indent(dom, side)) {
            continue;
        }
        let kids: Vec<_> = dom.children(side).ok()?.collect();
        if kids.is_empty() {
            continue;
        }
        if kids.iter().all(|&c| is_ws_text(dom, c)) {
            unwrap(dom, side, points)?;
            continue;
        }
        if !list(dom, side) {
            continue;
        }
        if is_left {
            while let Some(ws) = dom.children(side).ok().and_then(|it| it.last()) {
                if !is_ws_text(dom, ws) {
                    break;
                }
                let side_len = dom.child_count(side).ok()?;
                let mid_idx = dom.index_in_parent(middle).ok()?;
                dom.insert_before(parent, ws, Some(middle)).ok()?;
                for (node, off) in points.iter_mut() {
                    if *node == side && *off >= side_len {
                        *off -= 1;
                    } else if *node == parent && *off >= mid_idx {
                        *off += 1;
                    }
                }
            }
        } else {
            while let Some(ws) = dom.children(side).ok().and_then(|mut it| it.next()) {
                if !is_ws_text(dom, ws) {
                    break;
                }
                let right_idx = dom.index_in_parent(side).ok()?;
                dom.insert_before(parent, ws, Some(side)).ok()?;
                for (node, off) in points.iter_mut() {
                    if *node == side && *off > 0 {
                        *off -= 1;
                    } else if *node == parent && *off >= right_idx {
                        *off += 1;
                    }
                }
            }
        }
    }
    for (p, offset) in points.iter_mut().zip(offsets) {
        if let Some(offset) = offset {
            *p = (middle, offset);
        }
    }
    if list(dom, middle) {
        let items: Vec<_> = dom.children(middle).ok()?.collect();
        let item_kids: Vec<_> = items
            .iter()
            .flat_map(|&li| dom.children(li).into_iter().flatten())
            .collect();
        let parent = if parent != host
            && editing::local(dom, parent) == "div"
            && dom.attributes(parent).ok()?.is_empty()
            && dom.child_count(parent).ok() == Some(1)
            && dom.parent_element(parent).ok()?.is_some_and(|li| {
                editing::local(dom, li) == "li"
                    && dom
                        .parent_element(li)
                        .ok()
                        .flatten()
                        .is_some_and(|ol| list(dom, ol) && editing::editing_host(dom, ol) == Some(host))
            }) {
            let li = dom.parent_element(parent).ok()??;
            unwrap(dom, parent, points)?;
            li
        } else {
            parent
        };
        if parent != host
            && editing::local(dom, parent) == "li"
            && dom
                .parent_element(parent)
                .ok()?
                .is_some_and(|n| list(dom, n) && editing::editing_host(dom, n) == Some(host))
        {
            let saved = editing::paragraph_join::snapshot_styles(page, dom, &item_kids);
            let outer_list = dom.parent_element(parent).ok()??;
            let before = dom.next_sibling(parent).ok()?;
            let at = dom.index_in_parent(parent).ok()? + 1;
            let count = items.len() as u32;
            // Only the remainder split from this list belongs after the
            // promoted items. Other children of the containing li (possibly
            // non-editable) retain their original parent and identity.
            let remainder = right_item
                .and_then(|n| dom.parent_element(n).ok().flatten())
                .filter(|&n| n != middle && dom.parent_element(n).ok().flatten() == Some(parent));
            for point in &mut *points {
                if point.0 == middle {
                    *point = (outer_list, at + point.1);
                } else if point.0 == outer_list && point.1 >= at {
                    point.1 += count + u32::from(remainder.is_some());
                }
            }
            for n in items {
                dom.insert_before(outer_list, n, before).ok()?;
            }
            if let Some(tail) = remainder {
                let index = dom.index_in_parent(tail).ok()?;
                for point in &mut *points {
                    if point.0 == parent && point.1 > index {
                        point.1 -= 1;
                    }
                }
                dom.insert_before(outer_list, tail, before).ok()?;
            } else if let Some(after_mid) = dom.next_sibling(middle).ok()? {
                let trailing: Vec<NodeId> = dom.children(parent).ok()?.skip_while(|&c| c != after_mid).collect();
                if !trailing.is_empty() {
                    let tail_li = dom.create_element(dom.node_document(outer_list).ok()?, "li").ok()?;
                    let mid_idx = dom.index_in_parent(middle).ok()?;
                    for point in &mut *points {
                        if point.0 == parent && point.1 > mid_idx {
                            *point = (tail_li, point.1 - mid_idx - 1);
                        }
                    }
                    for node in trailing {
                        dom.append_child(tail_li, node).ok()?;
                    }
                    dom.insert_before(outer_list, tail_li, before).ok()?;
                }
            }
            let res = unwrap(dom, middle, points);
            editing::paragraph_join::apply_preserved_styles(page, dom, saved);
            return res;
        }
        if !list(dom, parent) {
            for attr in ["reversed", "start", "type"] {
                let _ = dom.remove_attribute(middle, attr);
            }
            let separator = dom.document_data(dom.node_document(parent).ok()?).ok()?.default_paragraph_separator;
            for n in items {
                if editing::local(dom, n) == "li" {
                    split_li_mixed_blocks(dom, n, separator, points)?;
                }
            }
            if !dom.attributes(middle).ok()?.is_empty() {
                rename(dom, middle, "div", points)?;
                return Some(());
            }
            return unwrap(dom, middle, points);
        }
        let saved = editing::paragraph_join::snapshot_styles(page, dom, &item_kids);
        let res = unwrap(dom, middle, points);
        editing::paragraph_join::apply_preserved_styles(page, dom, saved);
        res
    } else {
        None
    }
}

pub(super) fn apply(page: &Rc<PageDom>, host: NodeId, increase: bool) {
    let Some((s, e)) = editing::selection_range(page) else {
        return;
    };
    let Some((a, f)) = editing::selection(page) else {
        return;
    };
    let mut points = [a, f];
    if s == e && s.1 > 0 {
        let dom = page.dom.borrow();
        let siblings = dom.child_at(s.0, s.1 - 1).ok().flatten().zip(dom.child_at(s.0, s.1).ok().flatten());
        // A boundary between two block siblings lies in neither paragraph.
        if siblings.is_some_and(|(left, right)| {
            !alignment::is_inline(page, &dom, left) && !alignment::is_inline(page, &dom, right)
        }) {
            return;
        }
    }
    let input_type = if increase { "formatIndent" } else { "formatOutdent" };
    let saved = super::save(page, host);
    let mut dom = page.dom.borrow_mut();
    normalize_sublists_in(&mut dom, host, s, e, increase, &mut points);
    let (s, e) = if crate::range::compare_boundary_points_dom(&dom, points[0], points[1]) <= 0 {
        (points[0], points[1])
    } else {
        (points[1], points[0])
    };
    let paragraphs = alignment::selected_paragraphs(page, &dom, host, s, e);
    let mut groups: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
    for i in 0..paragraphs.len() {
        let para = paragraphs[i];
        let seed = match para {
            Paragraph::Block(n) => n,
            Paragraph::Line { first, .. } => first,
            Paragraph::Anonymous { first, host, .. } => first.unwrap_or(host),
        };
        let Some(owner) = editing::editing_host(&dom, seed) else {
            continue;
        };
        let li = ancestor(&dom, seed, owner, |d, n| {
            editing::local(d, n) == "li" && d.parent_element(n).ok().flatten().is_some_and(|p| list(d, p))
        });
        let nodes = if let Some(item) = li {
            vec![item]
        } else {
            if !increase && ancestor(&dom, seed, owner, |d, n| is_indent(d, n) || list(d, n)).is_none() {
                continue;
            }
            match para {
                Paragraph::Block(n)
                    if is_indent(&dom, n) || matches!(editing::local(&dom, n).as_str(), "td" | "th" | "caption") =>
                {
                    dom.children(n).map(|it| it.collect()).unwrap_or_default()
                }
                Paragraph::Block(n) => vec![n],
                Paragraph::Anonymous { first: Some(l), last: Some(r), .. } => run(&dom, l, r),
                Paragraph::Anonymous { host, .. } if increase => {
                    let Some(doc) = dom.node_document(host).ok() else {
                        continue;
                    };
                    let Some(br) = dom.create_element(doc, "br").ok() else {
                        continue;
                    };
                    if dom.append_child(host, br).is_err() {
                        continue;
                    }
                    vec![br]
                }
                Paragraph::Anonymous { .. } => continue,
                Paragraph::Line { host, block, first, last, trailing_break } if increase => {
                    let has_next_line = matches!(
                        paragraphs.get(i + 1),
                        Some(Paragraph::Line { block: next_block, .. }) if *next_block == block
                    );
                    let Some(line) =
                        indent_line(&mut dom, host, block, first, last, trailing_break, has_next_line, &mut points)
                    else {
                        continue;
                    };
                    line
                }
                Paragraph::Line { host, block, first, last, trailing_break } => {
                    if is_indent(&dom, block) && !list(&dom, block) {
                        if let Ok(Some(prev_br)) = dom.prev_sibling(first) {
                            if editing::local(&dom, prev_br) == "br" {
                                if let Ok(Some(br_parent)) = dom.parent(prev_br) {
                                    let _ = dom.remove_child(br_parent, prev_br);
                                }
                            }
                        }
                        let Some(middle) = alignment::split_edge(&mut dom, block, first, false, &mut points) else {
                            continue;
                        };
                        let _ = alignment::split_edge(&mut dom, block, last, true, &mut points);
                        if let Ok(Some(prev)) = dom.prev_sibling(middle) {
                            if editing::local(&dom, prev) == "span"
                                && dom.attributes(prev).is_ok_and(|a| a.is_empty())
                            {
                                let _ = unwrap(&mut dom, prev, &mut points);
                            }
                        }
                        if let Some(br) = trailing_break {
                            if let Ok(Some(br_parent)) = dom.parent(br) {
                                let _ = dom.remove_child(br_parent, br);
                            }
                        }
                        vec![middle]
                    } else {
                        let Some(line) =
                            alignment::align_line(&mut dom, host, block, first, last, trailing_break, &mut points)
                        else {
                            continue;
                        };
                        vec![line]
                    }
                }
            }
        };
        for n in nodes {
            if editing::editing_host(&dom, n) != Some(owner) || n == owner {
                continue;
            }
            if !increase && wrapper_for(&dom, n, owner).is_none() {
                continue;
            }
            if let Some((prev_owner, g)) = groups.last_mut() {
                if g.contains(&n) {
                    continue;
                }
                if *prev_owner == owner && g.last().and_then(|&k| dom.next_sibling(k).ok().flatten()) == Some(n) {
                    g.push(n);
                    continue;
                }
            }
            groups.push((owner, vec![n]));
        }
    }
    if increase {
        elevate_indent_groups(&dom, &mut groups);
    }
    let mut changed = false;
    for (owner, nodes) in groups {
        let mut target_nodes = nodes;
        if let Some(&first_li) = target_nodes.first().filter(|&&n| editing::local(&dom, n) == "li") {
            if let Some(parent_list) = dom.parent_element(first_li).ok().flatten().filter(|&p| list(&dom, p)) {
                let all_children: Vec<NodeId> = dom.children(parent_list).map(|it| it.collect()).unwrap_or_default();
                let list_only = all_children.iter().all(|c| !editing::is_text(&dom, *c) && target_nodes.contains(c));
                if !increase && list_only && wrapper_for(&dom, parent_list, owner).is_some_and(|w| !list(&dom, w)) {
                    target_nodes = vec![parent_list];
                }
            }
        }
        changed |= if increase {
            indent(&mut dom, &target_nodes, owner, &mut points)
        } else {
            outdent(page, &mut dom, &target_nodes, owner, &mut points)
        }
        .is_some();
    }
    drop(dom);
    if changed {
        super::inline_value::reselect(page, (s, e), points);
        if let Some(saved) = saved {
            let mut history = page.undo.borrow_mut();
            if !history.replaying {
                history.typing = None;
                history.push(super::Step { target: host, saved });
            }
        }
        editing::input_event(page, host, "input", input_type, None, false);
    } else {
        editing::input_event(page, host, "input", input_type, None, false);
    }
}

/// Elevate indent groups that span all non-whitespace children of an enclosing
/// indentation container (`blockquote` or indented `div`) so the container is
/// indented as a unit, then coalesce newly adjacent sibling groups.
fn elevate_indent_groups(dom: &Dom, groups: &mut Vec<(NodeId, Vec<NodeId>)>) {
    let is_ws = |n: NodeId| {
        editing::is_text(dom, n) && dom.char_data(n).is_ok_and(|s| s.chars().all(char::is_whitespace))
    };
    loop {
        let mut changed = false;
        for (owner, nodes) in groups.iter_mut() {
            let Some(&first) = nodes.first() else { continue };
            let Some(parent) = dom.parent_element(first).ok().flatten() else { continue };
            let list_elevate = list(dom, parent)
                && (nodes.len() > 1 || dom.parent_element(parent).ok().flatten().is_some_and(|gp| list(dom, gp)));
            if parent == *owner || (!is_indent(dom, parent) && !list_elevate) || editing::editing_host(dom, parent) != Some(*owner) {
                continue;
            }
            if nodes.iter().all(|&n| dom.parent(n).ok().flatten() == Some(parent))
                && dom
                    .children(parent)
                    .ok()
                    .is_some_and(|mut cs| cs.all(|c| nodes.contains(&c) || is_ws(c)))
            {
                *nodes = vec![parent];
                changed = true;
            }
        }
        let mut merged: Vec<(NodeId, Vec<NodeId>)> = Vec::with_capacity(groups.len());
        for (owner, mut nodes) in groups.drain(..) {
            if let Some((prev_owner, prev_nodes)) = merged.last_mut() {
                if *prev_owner == owner
                    && prev_nodes
                        .last()
                        .and_then(|&k| dom.next_sibling(k).ok().flatten())
                        == nodes.first().copied()
                {
                    prev_nodes.append(&mut nodes);
                    changed = true;
                    continue;
                }
            }
            merged.push((owner, nodes));
        }
        *groups = merged;
        if !changed {
            break;
        }
    }
    // If every cell of a table is covered by the selected groups, indent the table as a whole.
    let mut i = 0;
    while i < groups.len() {
        let owner = groups[i].0;
        let Some(&first) = groups[i].1.first() else {
            i += 1;
            continue;
        };
        let Some(table) = editing::enclosing_html(dom, first, &["table"])
            .filter(|&t| t != owner && editing::editing_host(dom, t) == Some(owner))
        else {
            i += 1;
            continue;
        };
        let mut j = i;
        while j < groups.len()
            && groups[j].0 == owner
            && groups[j].1.iter().all(|&n| dom.contains(table, n).unwrap_or(false))
        {
            j += 1;
        }
        let all_cells_covered = dom.descendants(table).ok().is_some_and(|ds| {
            let mut has_cell = false;
            for c in ds {
                if !matches!(editing::local(dom, c).as_str(), "td" | "th")
                    || editing::enclosing_html(dom, c, &["table"]) != Some(table)
                {
                    continue;
                }
                has_cell = true;
                let ok = dom.children(c).ok().is_some_and(|mut kids| {
                    kids.all(|k| {
                        is_ws(k)
                            || groups[i..j].iter().any(|(_, ns)| ns.iter().any(|&n| n == k || dom.contains(n, k).unwrap_or(false)))
                    })
                });
                if !ok {
                    return false;
                }
            }
            has_cell
        });
        if all_cells_covered {
            groups.splice(i..j, std::iter::once((owner, vec![table])));
        }
        i += 1;
    }
}
