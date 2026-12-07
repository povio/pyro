//! Paragraph alignment for the four justify commands. A raw line of inline
//! content in the editing host has no block of its own, so it needs a wrapper.

use std::rc::Rc;

use pyro_dom::stylo::declarations::DeclarationBlock;
use pyro_dom::{Dom, NodeId, NodeType};

use crate::editing::{self, Point};
use crate::page::PageDom;

pub(super) fn value_for(command: &str) -> Option<&'static str> {
    Some(match command {
        "justifyleft" => "left",
        "justifyright" => "right",
        "justifycenter" => "center",
        "justifyfull" => "justify",
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Paragraph {
    Block(NodeId),
    Line { host: NodeId, block: NodeId, first: NodeId, last: NodeId, trailing_break: Option<NodeId> },
    Anonymous { host: NodeId, first: Option<NodeId>, last: Option<NodeId> },
}

pub(super) fn is_inline(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    dom.node_type(node).ok() != Some(NodeType::Element)
        || matches!(
            page.layout().computed_style_value(dom, node, "display").as_str(),
            "inline" | "inline-block" | "inline-flex" | "inline-grid" | "inline-table" | "ruby" | "contents" | "none"
        )
}

fn paragraph(page: &PageDom, dom: &Dom, host: NodeId, mut node: NodeId) -> Paragraph {
    let seed = node;
    let mut child = None;
    while node != host {
        if !is_inline(page, dom, node) {
            return line_at_break(page, dom, host, node, seed).unwrap_or(Paragraph::Block(node));
        }
        child = Some(node);
        let Ok(Some(parent)) = dom.parent(node) else { break };
        node = parent;
    }
    if let Some(line) = line_at_break(page, dom, host, host, seed) {
        return line;
    }
    let mut first = child;
    let mut last = child;
    while let Some(prev) = first.and_then(|n| dom.prev_sibling(n).ok().flatten()) {
        if !is_inline(page, dom, prev) || editing::local(dom, prev) == "br" {
            break;
        }
        first = Some(prev);
    }
    while let Some(next) = last.and_then(|n| dom.next_sibling(n).ok().flatten()) {
        if !is_inline(page, dom, next) || last.is_some_and(|n| editing::local(dom, n) == "br") {
            break;
        }
        last = Some(next);
    }
    Paragraph::Anonymous { host, first, last }
}

/// BRs split one visual paragraph even inside nested phrasing elements.
fn line_at_break(page: &PageDom, dom: &Dom, host: NodeId, block: NodeId, seed: NodeId) -> Option<Paragraph> {
    if !dom.descendants(block).ok()?.any(|n| editing::local(dom, n) == "br") {
        return None;
    }
    let mut todo: Vec<_> = dom.children(block).ok()?.collect();
    todo.reverse();
    let mut first = None;
    let mut last = None;
    let mut target = false;
    let mut preceded_by_break = false;
    while let Some(n) = todo.pop() {
        let is_break = editing::local(dom, n) == "br";
        if is_break || !is_inline(page, dom, n) || editing::editing_host(dom, n) != Some(host) {
            if (target || n == seed && is_break) && (preceded_by_break || is_break) {
                return Some(Paragraph::Line {
                    host,
                    block,
                    first: first.unwrap_or(n),
                    last: last.unwrap_or(n),
                    trailing_break: is_break.then_some(n),
                });
            }
            if target {
                return None;
            }
            preceded_by_break = is_break;
            first = None;
            last = None;
            continue;
        }
        if dom.child_count(n).ok()? == 0 {
            first.get_or_insert(n);
            last = Some(n);
            target |= n == seed || dom.contains(seed, n).unwrap_or(false);
        } else {
            let index = todo.len();
            todo.extend(dom.children(n).ok()?);
            todo[index..].reverse();
        }
    }
    (target && preceded_by_break).then(|| Paragraph::Line {
        host,
        block,
        first: first.unwrap(),
        last: last.unwrap(),
        trailing_break: None,
    })
}

pub(super) fn visible(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    let mut cur = if dom.node_type(node).ok() == Some(NodeType::Element) {
        Some(node)
    } else {
        dom.parent_element(node).ok().flatten()
    };
    let layout = page.layout();
    if cur
        .is_some_and(|el| matches!(layout.computed_style_value(dom, el, "visibility").as_str(), "hidden" | "collapse"))
    {
        return false;
    }
    while let Some(el) = cur {
        if layout.computed_style_value(dom, el, "display") == "none" {
            return false;
        }
        cur = dom.parent_element(el).ok().flatten();
    }
    true
}

pub(super) fn selected_paragraphs(page: &PageDom, dom: &Dom, host: NodeId, start: Point, end: Point) -> Vec<Paragraph> {
    let mut paragraphs = Vec::new();
    if start != end {
        for n in dom.descendants(host).into_iter().flatten() {
            if dom.child_count(n).ok() != Some(0) {
                continue;
            }
            if !editing::is_text(dom, n) && dom.node_type(n).ok() != Some(NodeType::Element) {
                continue;
            }
            let (begin, finish) = if editing::is_text(dom, n) {
                if editing::len(dom, n) == 0 {
                    continue;
                }
                ((n, 0), (n, editing::len(dom, n)))
            } else {
                let (Ok(Some(parent)), Ok(index)) = (dom.parent(n), dom.index_in_parent(n)) else { continue };
                ((parent, index), (parent, index + 1))
            };
            if crate::range::compare_boundary_points_dom(dom, finish, start) <= 0
                || crate::range::compare_boundary_points_dom(dom, begin, end) >= 0
            {
                continue;
            }
            if !visible(page, dom, n) {
                continue;
            }
            // A range can cross non-editable content and reach a nested
            // editing host. Restrict each leaf's mutation to its own host.
            let Some(leaf_host) = editing::editing_host(dom, n) else {
                continue;
            };
            let p = paragraph(page, dom, leaf_host, n);
            if !paragraphs.contains(&p) {
                paragraphs.push(p);
            }
        }
    }
    // A range between the end of one inline node and the start of its
    // sibling has no selected characters but still occupies a paragraph.
    if paragraphs.is_empty() {
        let mut node = editing::deep_forward(dom, start).0;
        if node == start.0 && !editing::is_text(dom, node) {
            node = dom
                .child_at(start.0, start.1)
                .ok()
                .flatten()
                .or_else(|| start.1.checked_sub(1).and_then(|i| dom.child_at(start.0, i).ok().flatten()))
                .unwrap_or(node);
        }
        if visible(page, dom, node) && editing::editing_host(dom, node) == Some(host) {
            paragraphs.push(paragraph(page, dom, host, node));
        }
    }
    paragraphs
}

fn resolved(page: &PageDom, dom: &Dom, p: Paragraph) -> &'static str {
    let el = match p {
        Paragraph::Block(n) | Paragraph::Line { block: n, .. } => n,
        Paragraph::Anonymous { host, .. } => host,
    };
    let layout = page.layout();
    let align = layout.computed_style_value(dom, el, "text-align");
    match align.trim_start_matches("-webkit-").trim_start_matches("-moz-") {
        "center" => "center",
        "justify" => "justify",
        "right" => "right",
        "left" => "left",
        value => {
            let rtl = layout.computed_style_value(dom, el, "direction") == "rtl";
            if rtl != (value == "end") {
                "right"
            } else {
                "left"
            }
        }
    }
}

pub(super) fn selected_values(page: &PageDom) -> Vec<&'static str> {
    let Some((start, end)) = editing::selection_range(page) else { return Vec::new() };
    let dom = page.dom.borrow();
    let Some(host) = editing::editing_host(&dom, start.0) else { return Vec::new() };
    selected_paragraphs(page, &dom, host, start, end).into_iter().map(|p| resolved(page, &dom, p)).collect()
}

fn remap(point: &mut Point, host: NodeId, wrapper: NodeId, start: u32, count: u32) {
    if point.0 == host && point.1 >= start {
        if point.1 <= start + count {
            *point = (wrapper, point.1 - start);
        } else {
            point.1 -= count - 1;
        }
    }
}

/// Split the inline containers at an edge of the line. The original keeps
/// its ID and the cloned right-hand portion keeps the remaining attributes.
pub(crate) fn split_edge(dom: &mut Dom, block: NodeId, mut edge: NodeId, after: bool, points: &mut [Point]) -> Option<NodeId> {
    while let Some(parent) = dom.parent(edge).ok()? {
        if parent == block {
            return Some(edge);
        }
        let gp = dom.parent(parent).ok()??;
        let cut = dom.index_in_parent(edge).ok()? + u32::from(after);
        let count = dom.child_count(parent).ok()?;
        if cut > 0 && cut < count {
            let right = dom.clone_node(parent, false, None).ok()?;
            dom.remove_attribute(right, "id").ok()?;
            let next = dom.next_sibling(parent).ok()?;
            dom.insert_before(gp, right, next).ok()?;
            let mut cur = dom.child_at(parent, cut).ok()?;
            while let Some(child) = cur {
                cur = dom.next_sibling(child).ok()?;
                dom.append_child(right, child).ok()?;
            }
            for p in &mut *points {
                if p.0 == parent && p.1 > cut {
                    *p = (right, p.1 - cut);
                } else if p.0 == gp && p.1 > dom.index_in_parent(parent).ok()? {
                    p.1 += 1;
                }
            }
            edge = if after { parent } else { right };
        } else {
            edge = parent;
        }
    }
    None
}

pub(super) fn align_line(
    dom: &mut Dom,
    host: NodeId,
    block: NodeId,
    first: NodeId,
    last: NodeId,
    trailing_break: Option<NodeId>,
    points: &mut [Point; 2],
) -> Option<NodeId> {
    // A previous selected line may have split the original block. Locate
    // its current copy from this line's untouched leaf.
    let block = if dom.contains(block, first).ok()? { block } else { editing::block_of(dom, first, host) };
    let split_block =
        block != host && matches!(editing::local(dom, block).as_str(), "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
    let parent = if split_block { dom.parent(block).ok()?? } else { block };
    let left = split_edge(dom, parent, first, false, points)?;
    let right = split_edge(dom, parent, last, true, points)?;
    let el = if split_block {
        left
    } else {
        let doc = dom.node_document(parent).ok()?;
        let el = dom.create_element(doc, "div").ok()?;
        let at = dom.index_in_parent(left).ok()?;
        dom.insert_before(parent, el, Some(left)).ok()?;
        let mut next = Some(left);
        let mut count = 0;
        while let Some(n) = next {
            next = dom.next_sibling(n).ok()?;
            dom.append_child(el, n).ok()?;
            count += 1;
            if n == right {
                break;
            }
        }
        for point in &mut *points {
            remap(point, parent, el, at, count);
        }
        el
    };
    // The new block supplies the newline. Keep a lone BR as the placeholder
    // when the selected line itself was empty.
    if let Some(br) = trailing_break.filter(|&br| br != first) {
        let mut child = br;
        while let Some(p) = dom.parent(child).ok()? {
            let ix = dom.index_in_parent(child).ok()?;
            for point in &mut *points {
                if point.0 == child {
                    *point = (p, ix);
                } else if point.0 == p && point.1 > ix {
                    point.1 -= 1;
                }
            }
            dom.remove_child(p, child).ok()?;
            if p == host || p == parent || p == el || dom.child_count(p).ok()? > 0 {
                break;
            }
            child = p;
        }
    }
    Some(el)
}

fn local_html(dom: &Dom, node: NodeId, tag: &str) -> bool {
    dom.element(node).is_ok_and(|el| el.is_html() && &**el.local_name() == tag)
}

fn is_block_node_spec(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    dom.node_type(node).ok() == Some(NodeType::Element)
        && !matches!(
            page.layout().computed_style_value(dom, node, "display").as_str(),
            "inline" | "inline-block" | "inline-table" | "inline-flex" | "inline-grid" | "none" | "contents"
        )
}

fn is_inline_node_spec(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    !is_block_node_spec(page, dom, node)
}

fn is_editable_spec(dom: &Dom, host: NodeId, node: NodeId) -> bool {
    node != host && editing::editing_host(dom, node) == Some(host)
}

fn is_whitespace_node_spec(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    if !editing::is_text(dom, node) {
        return false;
    }
    let Ok(data) = dom.char_data(node) else { return false };
    if data.is_empty() {
        return true;
    }
    let Some(parent) = dom.parent_element(node).ok().flatten() else { return false };
    let layout = page.layout();
    match layout.computed_style_value(dom, parent, "white-space-collapse").as_str() {
        "collapse" => data.bytes().all(|b| matches!(b, b'\t' | b'\n' | b'\r' | b' ')),
        "preserve-breaks" => data.bytes().all(|b| matches!(b, b'\t' | b'\r' | b' ')),
        "" => match layout.computed_style_value(dom, parent, "white-space").as_str() {
            "normal" | "nowrap" => data.bytes().all(|b| matches!(b, b'\t' | b'\n' | b'\r' | b' ')),
            "pre-line" => data.bytes().all(|b| matches!(b, b'\t' | b'\r' | b' ')),
            _ => false,
        },
        _ => false,
    }
}

fn prev_in_subtree(dom: &Dom, node: NodeId, root: NodeId) -> Option<NodeId> {
    if let Ok(Some(prev)) = dom.prev_sibling(node) {
        let mut cur = prev;
        while let Ok(Some(last)) = dom.last_child(cur) {
            cur = last;
        }
        return Some(cur);
    }
    let parent = dom.parent(node).ok().flatten()?;
    (parent != root).then_some(parent)
}

fn next_in_subtree(dom: &Dom, node: NodeId, root: NodeId) -> Option<NodeId> {
    if let Ok(Some(first)) = dom.first_child(node) {
        return Some(first);
    }
    let mut cur = node;
    while cur != root {
        if let Ok(Some(next)) = dom.next_sibling(cur) {
            return Some(next);
        }
        cur = dom.parent(cur).ok().flatten()?;
    }
    None
}

fn next_skipping_descendants(dom: &Dom, mut node: NodeId, root: NodeId) -> Option<NodeId> {
    while node != root {
        if let Ok(Some(next)) = dom.next_sibling(node) {
            return Some(next);
        }
        node = dom.parent(node).ok().flatten()?;
    }
    None
}

fn is_collapsed_ws_spec(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    if !is_whitespace_node_spec(page, dom, node) {
        return false;
    }
    if editing::len(dom, node) == 0 {
        return true;
    }
    let Some(parent) = dom.parent(node).ok().flatten() else { return true };
    let layout = page.layout();
    let mut anc = Some(parent);
    while let Some(el) = anc {
        if dom.node_type(el).ok() == Some(NodeType::Element)
            && layout.computed_style_value(dom, el, "display") == "none"
        {
            return true;
        }
        anc = dom.parent(el).ok().flatten();
    }
    let mut block = parent;
    while !is_block_node_spec(page, dom, block) {
        let Some(p) = dom.parent(block).ok().flatten() else { break };
        block = p;
    }
    let mut cur = prev_in_subtree(dom, node, block);
    while let Some(n) = cur {
        if is_block_node_spec(page, dom, n) || local_html(dom, n, "br") {
            return true;
        }
        if (editing::is_text(dom, n) && !is_whitespace_node_spec(page, dom, n)) || local_html(dom, n, "img") {
            break;
        }
        cur = prev_in_subtree(dom, n, block);
    }
    let mut cur = next_in_subtree(dom, node, block);
    while let Some(n) = cur {
        if is_block_node_spec(page, dom, n) || local_html(dom, n, "br") {
            return true;
        }
        if (editing::is_text(dom, n) && !is_whitespace_node_spec(page, dom, n)) || local_html(dom, n, "img") {
            break;
        }
        cur = next_in_subtree(dom, n, block);
    }
    false
}

fn is_extraneous_br_spec(page: &PageDom, dom: &Dom, br: NodeId) -> bool {
    if !local_html(dom, br, "br") {
        return false;
    }
    if dom.parent(br).ok().flatten().is_some_and(|p| local_html(dom, p, "li") && dom.child_count(p).ok() == Some(1)) {
        return false;
    }
    let mut block = match dom.parent(br).ok().flatten() {
        Some(p) => p,
        None => return false,
    };
    while !is_block_node_spec(page, dom, block) {
        let Some(p) = dom.parent(block).ok().flatten() else { break };
        block = p;
    }
    // Extraneous if nothing visible follows it in this block before a block child/end,
    // and visible non-BR inline content precedes it on the same line.
    let mut fwd = next_in_subtree(dom, br, block);
    while let Some(n) = fwd {
        if is_block_node_spec(page, dom, n) {
            break;
        }
        if page.layout().computed_style_value(dom, n, "display") == "none" {
            fwd = next_skipping_descendants(dom, n, block);
            continue;
        }
        if (editing::is_text(dom, n) && !is_collapsed_ws_spec(page, dom, n))
            || local_html(dom, n, "img")
            || local_html(dom, n, "br")
        {
            return false;
        }
        fwd = next_in_subtree(dom, n, block);
    }
    let mut bwd = prev_in_subtree(dom, br, block);
    while let Some(n) = bwd {
        if is_block_node_spec(page, dom, n) || local_html(dom, n, "br") {
            return false;
        }
        if (editing::is_text(dom, n) && !is_collapsed_ws_spec(page, dom, n)) || local_html(dom, n, "img") {
            return true;
        }
        bwd = prev_in_subtree(dom, n, block);
    }
    false
}

fn is_visible_spec(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    let layout = page.layout();
    let mut anc = if dom.node_type(node).ok() == Some(NodeType::Element) {
        Some(node)
    } else {
        dom.parent_element(node).ok().flatten()
    };
    while let Some(el) = anc {
        if layout.computed_style_value(dom, el, "display") == "none" {
            return false;
        }
        anc = dom.parent_element(el).ok().flatten();
    }
    if is_block_node_spec(page, dom, node) {
        return true;
    }
    if editing::is_text(dom, node) {
        return !is_collapsed_ws_spec(page, dom, node);
    }
    if local_html(dom, node, "img") {
        return true;
    }
    if local_html(dom, node, "br") {
        return !is_extraneous_br_spec(page, dom, node);
    }
    dom.children(node).ok().is_some_and(|mut c| c.any(|child| is_visible_spec(page, dom, child)))
}

fn is_invisible_spec(page: &PageDom, dom: &Dom, node: NodeId) -> bool {
    !is_visible_spec(page, dom, node)
}

fn is_block_start_point(page: &PageDom, dom: &Dom, host: NodeId, (node, offset): Point) -> bool {
    if node == host && offset == 0 {
        return true;
    }
    offset > 0
        && dom.child_at(node, offset - 1).ok().flatten().is_some_and(|c| {
            is_visible_spec(page, dom, c) && (is_block_node_spec(page, dom, c) || local_html(dom, c, "br"))
        })
}

fn is_block_end_point(page: &PageDom, dom: &Dom, host: NodeId, (node, offset): Point) -> bool {
    if node == host && offset == editing::len(dom, host) {
        return true;
    }
    dom.child_at(node, offset)
        .ok()
        .flatten()
        .is_some_and(|c| is_visible_spec(page, dom, c) && is_block_node_spec(page, dom, c))
}

fn is_block_boundary_point(page: &PageDom, dom: &Dom, host: NodeId, point: Point) -> bool {
    is_block_start_point(page, dom, host, point) || is_block_end_point(page, dom, host, point)
}

fn block_extend_range(page: &PageDom, dom: &Dom, host: NodeId, start: Point, end: Point) -> (Point, Point) {
    let find_li = |mut node: NodeId| -> Option<NodeId> {
        while node != host {
            if local_html(dom, node, "li") {
                return Some(node);
            }
            node = dom.parent(node).ok().flatten()?;
        }
        None
    };
    let (mut sn, mut so) = start;
    if let Some(li) = find_li(sn) {
        if let (Ok(Some(p)), Ok(idx)) = (dom.parent(li), dom.index_in_parent(li)) {
            sn = p;
            so = idx;
        }
    }
    if !is_block_start_point(page, dom, host, (sn, so)) {
        loop {
            if so == 0 {
                if sn == host {
                    break;
                }
                let Ok(Some(p)) = dom.parent(sn) else { break };
                let Ok(idx) = dom.index_in_parent(sn) else { break };
                sn = p;
                so = idx;
            } else {
                so -= 1;
            }
            if is_block_boundary_point(page, dom, host, (sn, so)) {
                break;
            }
        }
    }
    while so == 0 && sn != host {
        let Ok(Some(p)) = dom.parent(sn) else { break };
        let Ok(idx) = dom.index_in_parent(sn) else { break };
        sn = p;
        so = idx;
    }

    let (mut en, mut eo) = end;
    if let Some(li) = find_li(en) {
        if let (Ok(Some(p)), Ok(idx)) = (dom.parent(li), dom.index_in_parent(li)) {
            en = p;
            eo = idx + 1;
        }
    }
    if !is_block_end_point(page, dom, host, (en, eo)) {
        loop {
            if eo >= editing::len(dom, en) {
                if en == host {
                    break;
                }
                let Ok(Some(p)) = dom.parent(en) else { break };
                let Ok(idx) = dom.index_in_parent(en) else { break };
                en = p;
                eo = idx + 1;
            } else {
                eo += 1;
            }
            if is_block_boundary_point(page, dom, host, (en, eo)) {
                break;
            }
        }
    }
    while eo == editing::len(dom, en) && en != host {
        let Ok(Some(p)) = dom.parent(en) else { break };
        let Ok(idx) = dom.index_in_parent(en) else { break };
        en = p;
        eo = idx + 1;
    }
    ((sn, so), (en, eo))
}

fn is_contained(dom: &Dom, node: NodeId, start: Point, end: Point) -> bool {
    crate::range::compare_boundary_points_dom(dom, (node, 0), start) > 0
        && crate::range::compare_boundary_points_dom(dom, (node, editing::len(dom, node)), end) < 0
}

fn contained_nodes(
    dom: &Dom,
    host: NodeId,
    start: Point,
    end: Point,
    include_descendants: bool,
    predicate: impl Fn(NodeId) -> bool,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    let Ok(all) = dom.descendants(host) else { return out };
    let mut skip_until: Option<NodeId> = None;
    for node in all.skip(1) {
        if let Some(anc) = skip_until {
            if dom.contains(anc, node).unwrap_or(false) {
                continue;
            }
            skip_until = None;
        }
        if is_contained(dom, node, start, end) && predicate(node) {
            out.push(node);
            if !include_descendants {
                skip_until = Some(node);
            }
        }
    }
    out
}

fn move_preserving_points(dom: &mut Dom, node: NodeId, new_parent: NodeId, new_index: Option<u32>, points: &mut [Point]) -> Option<()> {
    let old_parent = dom.parent(node).ok()??;
    let old_index = dom.index_in_parent(node).ok()?;
    let target_index = new_index.unwrap_or_else(|| dom.child_count(new_parent).unwrap_or(0));
    if old_parent == new_parent {
        // Reordering within same parent shouldn't arise in wrap/splitParent.
        let before = dom.child_at(new_parent, target_index).ok().flatten();
        dom.insert_before(new_parent, node, before).ok()?;
        return Some(());
    }
    for p in points.iter_mut() {
        if p.0 == new_parent && p.1 > target_index {
            p.1 += 1;
        } else if p.0 == old_parent && (p.1 == old_index || p.1 == old_index + 1) {
            p.0 = new_parent;
            p.1 = target_index + (p.1 - old_index);
        } else if p.0 == old_parent && p.1 > old_index + 1 {
            p.1 -= 1;
        }
    }
    let before = dom.child_at(new_parent, target_index).ok().flatten();
    dom.insert_before(new_parent, node, before).ok()?;
    Some(())
}

fn insert_new_preserving_points(dom: &mut Dom, parent: NodeId, node: NodeId, before: Option<NodeId>, points: &mut [Point]) -> Option<()> {
    let idx = match before {
        Some(b) => dom.index_in_parent(b).ok()?,
        None => dom.child_count(parent).ok()?,
    };
    for p in points.iter_mut() {
        if p.0 == parent && p.1 >= idx {
            p.1 += 1;
        }
    }
    dom.insert_before(parent, node, before).ok()?;
    Some(())
}

fn remove_preserving_points(dom: &mut Dom, node: NodeId, points: &mut [Point]) -> Option<()> {
    let parent = dom.parent(node).ok()??;
    let idx = dom.index_in_parent(node).ok()?;
    for p in points.iter_mut() {
        if p.0 == node || dom.contains(node, p.0).unwrap_or(false) {
            *p = (parent, idx);
        } else if p.0 == parent && p.1 > idx {
            p.1 -= 1;
        }
    }
    dom.remove_child(parent, node).ok()?;
    Some(())
}

fn remove_extraneous_breaks_before(page: &PageDom, dom: &mut Dom, host: NodeId, node: NodeId, points: &mut [Point]) {
    let Some(mut cur) = dom.prev_sibling(node).ok().flatten() else { return };
    while let Ok(Some(last)) = dom.last_child(cur) {
        cur = last;
    }
    let parent = dom.parent(node).ok().flatten();
    while is_invisible_spec(page, dom, cur) && !is_extraneous_br_spec(page, dom, cur) && Some(cur) != parent {
        let Some(prev) = prev_in_subtree(dom, cur, host) else { return };
        cur = prev;
    }
    if is_editable_spec(dom, host, cur) && is_extraneous_br_spec(page, dom, cur) {
        remove_preserving_points(dom, cur, points);
    }
}

fn remove_extraneous_breaks_at_end(page: &PageDom, dom: &mut Dom, host: NodeId, node: NodeId, points: &mut [Point]) {
    let mut cur = node;
    while let Ok(Some(last)) = dom.last_child(cur) {
        cur = last;
    }
    while is_invisible_spec(page, dom, cur) && !is_extraneous_br_spec(page, dom, cur) && cur != node {
        let Some(prev) = prev_in_subtree(dom, cur, node) else { return };
        cur = prev;
    }
    if cur != node && is_editable_spec(dom, host, cur) && is_extraneous_br_spec(page, dom, cur) {
        while let Some(p) = dom.parent(cur).ok().flatten() {
            if is_editable_spec(dom, host, p) && is_invisible_spec(page, dom, p) {
                cur = p;
            } else {
                break;
            }
        }
        remove_preserving_points(dom, cur, points);
    }
}

fn follows_line_break_spec(page: &PageDom, dom: &Dom, host: NodeId, mut node: NodeId) -> bool {
    let mut offset = 0u32;
    while !is_block_boundary_point(page, dom, host, (node, offset)) {
        if offset > 0 {
            if let Ok(Some(child)) = dom.child_at(node, offset - 1) {
                if is_visible_spec(page, dom, child) {
                    return false;
                }
            }
        }
        if offset == 0 || dom.child_count(node).unwrap_or(0) == 0 {
            if node == host {
                return true;
            }
            let (Ok(Some(p)), Ok(idx)) = (dom.parent(node), dom.index_in_parent(node)) else { return true };
            node = p;
            offset = idx;
        } else if let Ok(Some(child)) = dom.child_at(node, offset - 1) {
            node = child;
            offset = editing::len(dom, child);
        } else {
            return true;
        }
    }
    true
}

fn precedes_line_break_spec(page: &PageDom, dom: &Dom, host: NodeId, mut node: NodeId) -> bool {
    let mut offset = editing::len(dom, node);
    while !is_block_boundary_point(page, dom, host, (node, offset)) {
        if let Ok(Some(child)) = dom.child_at(node, offset) {
            if is_visible_spec(page, dom, child) {
                return false;
            }
        }
        if offset >= editing::len(dom, node) || dom.child_count(node).unwrap_or(0) == 0 {
            if node == host {
                return true;
            }
            let (Ok(Some(p)), Ok(idx)) = (dom.parent(node), dom.index_in_parent(node)) else { return true };
            node = p;
            offset = idx + 1;
        } else if let Ok(Some(child)) = dom.child_at(node, offset) {
            node = child;
            offset = 0;
        } else {
            return true;
        }
    }
    true
}

fn split_parent_spec(page: &PageDom, dom: &mut Dom, host: NodeId, node_list: &[NodeId], points: &mut [Point]) -> Option<()> {
    let &first = node_list.first()?;
    let &last = node_list.last()?;
    let orig_parent = dom.parent(first).ok()??;
    if !is_editable_spec(dom, host, orig_parent) || dom.parent(orig_parent).ok()?.is_none() {
        return Some(());
    }
    let orig_first = dom.first_child(orig_parent).ok()?;
    let orig_last = dom.last_child(orig_parent).ok()?;
    let first_in = orig_first.is_some_and(|n| node_list.contains(&n));
    let last_in = orig_last.is_some_and(|n| node_list.contains(&n));
    if first_in {
        remove_extraneous_breaks_before(page, dom, host, orig_parent, points);
    }
    let follows_lb = first_in && follows_line_break_spec(page, dom, host, orig_parent);
    let precedes_lb = last_in && precedes_line_break_spec(page, dom, host, orig_parent);
    let gp = dom.parent(orig_parent).ok()??;
    let doc = dom.node_document(orig_parent).ok()?;

    if !first_in && last_in {
        let insert_at = dom.index_in_parent(orig_parent).ok()? + 1;
        for &n in node_list.iter().rev() {
            move_preserving_points(dom, n, gp, Some(insert_at), points)?;
        }
        if precedes_lb && !precedes_line_break_spec(page, dom, host, last) {
            let br = dom.create_element(doc, "br").ok()?;
            let next = dom.next_sibling(last).ok()?;
            insert_new_preserving_points(dom, gp, br, next, points)?;
        }
        remove_extraneous_breaks_at_end(page, dom, host, orig_parent, points);
        return Some(());
    }

    if !first_in {
        let cloned = dom.clone_node(orig_parent, false, None).ok()?;
        let _ = dom.remove_attribute(orig_parent, "id");
        insert_new_preserving_points(dom, gp, cloned, Some(orig_parent), points)?;
        while let Some(child) = dom.first_child(orig_parent).ok()? {
            if child == first {
                break;
            }
            move_preserving_points(dom, child, cloned, None, points)?;
        }
    }

    for &n in node_list {
        let at = dom.index_in_parent(orig_parent).ok()?;
        move_preserving_points(dom, n, gp, Some(at), points)?;
    }

    if follows_lb && !follows_line_break_spec(page, dom, host, first) {
        let br = dom.create_element(doc, "br").ok()?;
        insert_new_preserving_points(dom, gp, br, Some(first), points)?;
    }
    if is_inline_node_spec(page, dom, last)
        && !local_html(dom, last, "br")
        && dom.first_child(orig_parent).ok()?.is_some_and(|c| local_html(dom, c, "br"))
        && !is_inline_node_spec(page, dom, orig_parent)
    {
        if let Some(br) = dom.first_child(orig_parent).ok()? {
            remove_preserving_points(dom, br, points);
        }
    }
    if dom.child_count(orig_parent).ok() == Some(0) {
        remove_preserving_points(dom, orig_parent, points);
        if precedes_lb && !precedes_line_break_spec(page, dom, host, last) {
            let br = dom.create_element(doc, "br").ok()?;
            let parent_of_last = dom.parent(last).ok()??;
            let next = dom.next_sibling(last).ok()?;
            insert_new_preserving_points(dom, parent_of_last, br, next, points)?;
        }
    } else {
        remove_extraneous_breaks_before(page, dom, host, orig_parent, points);
    }
    if dom.next_sibling(last).ok()?.is_none() {
        if let Some(p) = dom.parent(last).ok()? {
            remove_extraneous_breaks_at_end(page, dom, host, p, points);
        }
    }
    Some(())
}

fn remove_preserving_descendants(page: &PageDom, dom: &mut Dom, host: NodeId, node: NodeId, points: &mut [Point]) {
    let children: Vec<NodeId> = dom.children(node).map(|c| c.collect()).unwrap_or_default();
    if children.is_empty() {
        remove_preserving_points(dom, node, points);
    } else {
        split_parent_spec(page, dom, host, &children, points);
    }
}

fn rename_preserving_points(dom: &mut Dom, el: NodeId, new_name: &str, points: &mut [Point]) -> Option<NodeId> {
    let parent = dom.parent(el).ok()??;
    let doc = dom.node_document(el).ok()?;
    let replacement = dom.create_element(doc, new_name).ok()?;
    insert_new_preserving_points(dom, parent, replacement, Some(el), points)?;
    for attr in dom.attributes(el).ok()?.to_vec() {
        let ns = (!attr.name.ns.is_empty()).then_some(&*attr.name.ns);
        let _ = dom.set_attribute_ns(replacement, ns, &attr.qualified_name(), &attr.value);
    }
    while let Some(child) = dom.first_child(el).ok()? {
        move_preserving_points(dom, child, replacement, None, points)?;
    }
    remove_preserving_points(dom, el, points)?;
    Some(replacement)
}

fn is_allowed_div_child(dom: &Dom, child: NodeId) -> bool {
    if dom.element(child).is_ok_and(|el| {
        el.is_html()
            && matches!(
                &**el.local_name(),
                "body" | "caption" | "col" | "colgroup" | "frame" | "frameset" | "head" | "html"
                    | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" | "dd" | "dt" | "li"
            )
    }) {
        return false;
    }
    true
}

fn alignment_value_at(page: &PageDom, dom: &Dom, mut node: NodeId) -> &'static str {
    let layout = page.layout();
    while dom.node_type(node).ok() != Some(NodeType::Element)
        || matches!(layout.computed_style_value(dom, node, "display").as_str(), "inline" | "none")
    {
        let Some(p) = dom.parent(node).ok().flatten() else { return "left" };
        node = p;
    }
    let align = layout.computed_style_value(dom, node, "text-align");
    let stripped = align.trim_start_matches("-webkit-").trim_start_matches("-moz-");
    let resolved = if stripped == "auto" { "start" } else { stripped };
    match resolved {
        "center" => "center",
        "justify" => "justify",
        "right" => "right",
        "left" => "left",
        value => {
            let rtl = layout.computed_style_value(dom, node, "direction") == "rtl";
            if rtl != (value == "end") { "right" } else { "left" }
        }
    }
}

fn justify_sibling_matches(dom: &Dom, node: NodeId, alignment: &str) -> bool {
    if !local_html(dom, node, "div") {
        return false;
    }
    let Ok(attrs) = dom.attributes(node) else { return false };
    attrs.iter().all(|a| {
        if !a.name.ns.is_empty() {
            return false;
        }
        match &*a.name.local {
            "align" => a.value.eq_ignore_ascii_case(alignment),
            "style" => {
                let decls = crate::css::parse_declarations(&a.value);
                decls.len() == 1
                    && decls[0].name.eq_ignore_ascii_case("text-align")
                    && decls[0].value.eq_ignore_ascii_case(alignment)
            }
            _ => false,
        }
    })
}

fn wrap_for_justify(
    page: &PageDom,
    dom: &mut Dom,
    host: NodeId,
    mut node_list: Vec<NodeId>,
    alignment: &str,
    points: &mut [Point],
) -> Option<()> {
    if node_list.iter().all(|&n| is_invisible_spec(page, dom, n))
        && !node_list.iter().any(|&n| local_html(dom, n, "br"))
    {
        return None;
    }
    if dom.parent(node_list[0]).ok()?.is_none() {
        return None;
    }
    if is_inline_node_spec(page, dom, *node_list.last()?) && !local_html(dom, *node_list.last()?, "br") {
        if let Some(next) = dom.next_sibling(*node_list.last()?).ok().flatten() {
            if local_html(dom, next, "br") {
                node_list.push(next);
            }
        }
    }
    while let Some(prev) = dom.prev_sibling(node_list[0]).ok().flatten() {
        if is_invisible_spec(page, dom, prev) {
            node_list.insert(0, prev);
        } else {
            break;
        }
    }
    while let Some(next) = dom.next_sibling(*node_list.last()?).ok().flatten() {
        if is_invisible_spec(page, dom, next) {
            node_list.push(next);
        } else {
            break;
        }
    }

    let prev_sib = dom.prev_sibling(node_list[0]).ok().flatten();
    let next_sib = dom.next_sibling(*node_list.last()?).ok().flatten();
    let doc = dom.node_document(node_list[0]).ok()?;
    let (new_parent, insert_before_first) = if let Some(prev) = prev_sib.filter(|&n| is_editable_spec(dom, host, n) && justify_sibling_matches(dom, n, alignment)) {
        (prev, true)
    } else if let Some(next) = next_sib.filter(|&n| is_editable_spec(dom, host, n) && justify_sibling_matches(dom, n, alignment)) {
        (next, false)
    } else {
        let div = dom.create_element(doc, "div").ok()?;
        let _ = dom.set_attribute(div, "style", &format!("text-align: {alignment};"));
        let orig_p = dom.parent(node_list[0]).ok()??;
        insert_new_preserving_points(dom, orig_p, div, Some(node_list[0]), points)?;
        (div, true)
    };

    let orig_parent = dom.parent(node_list[0]).ok()??;
    if insert_before_first {
        if !is_inline_node_spec(page, dom, new_parent)
            && dom.children(new_parent).ok()?.filter(|&c| is_visible_spec(page, dom, c)).last().is_some_and(|c| is_inline_node_spec(page, dom, c))
            && node_list.iter().copied().find(|&n| is_visible_spec(page, dom, n)).is_some_and(|n| is_inline_node_spec(page, dom, n))
            && !dom.last_child(new_parent).ok()?.is_some_and(|c| local_html(dom, c, "br"))
        {
            let br = dom.create_element(doc, "br").ok()?;
            insert_new_preserving_points(dom, new_parent, br, None, points)?;
        }
        for &n in &node_list {
            move_preserving_points(dom, n, new_parent, None, points)?;
        }
    } else {
        if !is_inline_node_spec(page, dom, new_parent)
            && dom.children(new_parent).ok()?.find(|&c| is_visible_spec(page, dom, c)).is_some_and(|c| is_inline_node_spec(page, dom, c))
            && node_list.iter().copied().filter(|&n| is_visible_spec(page, dom, n)).last().is_some_and(|n| is_inline_node_spec(page, dom, n))
            && !local_html(dom, *node_list.last()?, "br")
        {
            let br = dom.create_element(doc, "br").ok()?;
            let first_child = dom.first_child(new_parent).ok()?;
            insert_new_preserving_points(dom, new_parent, br, first_child, points)?;
        }
        for &n in node_list.iter().rev() {
            move_preserving_points(dom, n, new_parent, Some(0), points)?;
        }
    }

    if is_editable_spec(dom, host, orig_parent) && dom.child_count(orig_parent).ok() == Some(0) {
        remove_preserving_points(dom, orig_parent, points);
    }

    if let Some(next) = dom.next_sibling(new_parent).ok().flatten().filter(|&n| is_editable_spec(dom, host, n) && justify_sibling_matches(dom, n, alignment)) {
        if !is_inline_node_spec(page, dom, new_parent)
            && dom.last_child(new_parent).ok()?.is_some_and(|c| is_inline_node_spec(page, dom, c) && !local_html(dom, c, "br"))
            && dom.first_child(next).ok()?.is_some_and(|c| is_inline_node_spec(page, dom, c))
        {
            let br = dom.create_element(doc, "br").ok()?;
            insert_new_preserving_points(dom, new_parent, br, None, points)?;
        }
        while let Some(child) = dom.first_child(next).ok()? {
            move_preserving_points(dom, child, new_parent, None, points)?;
        }
        remove_preserving_points(dom, next, points);
    }

    remove_extraneous_breaks_before(page, dom, host, new_parent, points);
    remove_extraneous_breaks_at_end(page, dom, host, new_parent, points);
    Some(())
}

pub(super) fn apply(page: &Rc<PageDom>, host: NodeId, target: &'static str) {
    let Some((start, end)) = editing::selection_range(page) else { return };
    let Some((anchor, focus)) = editing::selection(page) else { return };
    let mut points = [anchor, focus, start, end];
    let input_type = match target {
        "left" => "formatJustifyLeft",
        "right" => "formatJustifyRight",
        "center" => "formatJustifyCenter",
        _ => "formatJustifyFull",
    };
    super::record_host_edit(page, host, input_type);
    let mut dom = page.dom.borrow_mut();

    let (ext_start, ext_end) = block_extend_range(page, &dom, host, points[2], points[3]);
    let element_list: Vec<NodeId> = contained_nodes(&dom, host, ext_start, ext_end, true, |node| {
        dom.node_type(node).ok() == Some(NodeType::Element)
            && is_editable_spec(&dom, host, node)
            && (dom.has_attribute(node, "align").unwrap_or(false)
                || dom.get_attribute(node, "style").ok().flatten().is_some_and(|s| {
                    !DeclarationBlock::parse(s).value("text-align").is_empty()
                })
                || local_html(&dom, node, "center"))
    });

    for element in element_list {
        if !dom.is_connected(element).unwrap_or(false) {
            continue;
        }
        let _ = dom.remove_attribute(element, "align");
        if let Ok(Some(raw)) = dom.get_attribute(element, "style") {
            let mut style = DeclarationBlock::parse(raw);
            if style.remove("text-align") {
                if style.is_empty() {
                    let _ = dom.remove_attribute(element, "style");
                } else {
                    let _ = dom.set_attribute(element, "style", &style.css_text());
                }
            }
        }
        let has_attrs = dom.attributes(element).is_ok_and(|a| !a.is_empty());
        if (local_html(&dom, element, "div") || local_html(&dom, element, "span") || local_html(&dom, element, "center")) && !has_attrs {
            remove_preserving_descendants(page, &mut dom, host, element, &mut points);
        } else if local_html(&dom, element, "center") && has_attrs {
            rename_preserving_points(&mut dom, element, "div", &mut points);
        }
    }

    let (ext_start, ext_end) = block_extend_range(page, &dom, host, points[2], points[3]);
    let mut node_list: Vec<NodeId> = contained_nodes(&dom, host, ext_start, ext_end, false, |node| {
        is_editable_spec(&dom, host, node)
            && is_allowed_div_child(&dom, node)
            && alignment_value_at(page, &dom, node) != target
    });

    while !node_list.is_empty() {
        let mut sublist = vec![node_list.remove(0)];
        while !node_list.is_empty() {
            let last = *sublist.last().unwrap();
            let next_target = node_list[0];
            if dom.next_sibling(last).ok().flatten() == Some(next_target) {
                sublist.push(node_list.remove(0));
                continue;
            }
            if dom.parent(last).ok().flatten() == dom.parent(next_target).ok().flatten()
                && is_inline_node_spec(page, &dom, last)
            {
                let mut bridge = Vec::new();
                let mut cur = dom.next_sibling(last).ok().flatten();
                let mut ok = false;
                while let Some(mid) = cur {
                    if mid == next_target {
                        ok = true;
                        break;
                    }
                    if !is_inline_node_spec(page, &dom, mid) || !is_allowed_div_child(&dom, mid) {
                        break;
                    }
                    bridge.push(mid);
                    cur = dom.next_sibling(mid).ok().flatten();
                }
                if ok {
                    sublist.extend(bridge);
                    sublist.push(node_list.remove(0));
                    continue;
                }
            }
            break;
        }
        wrap_for_justify(page, &mut dom, host, sublist, target, &mut points);
    }

    drop(dom);
    super::inline_value::reselect(page, (start, end), [points[0], points[1]]);
    super::note_host_edited(page, host);
    editing::input_event(page, host, "input", input_type, None, false);
}
