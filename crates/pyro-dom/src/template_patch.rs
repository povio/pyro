//! WHATWG HTML “prepare content patching” for a parser-owned, detached fragment.
//! The tree builder still parses an ordinary template; its template-content
//! insertion point redirects to the patch target while that template is open.
use crate::dom::Dom;
use crate::fragment_filter::Disposition;
use crate::node::{element_flags::PARSER_INSERTED, parse_pi_attributes, NodeId, NodeKind, NIL};
use markup5ever::local_name;
use rustc_hash::FxHashMap;

enum PatchMode {
    StreamingTargeted {
        target: NodeId,
        start: NodeId,
        end: Option<NodeId>,
    },
    StreamingInPlace {
        template: NodeId,
    },
    Buffered {
        template: NodeId,
        name: Option<String>,
        sanitize: bool,
    },
}

struct Patch {
    mode: PatchMode,
}

#[derive(Default)]
pub(super) struct Patches {
    // In a scriptless document parse the actual document body is on the
    // open-elements stack whenever the parser inserts a template into it.
    pub(super) document_scope: bool,
    // The document's own parser (the loader's, `document.open()`'s): patched
    // contents become live as they are parsed, scripts and custom elements included.
    pub(super) live: bool,
    // A streaming fragment parser (`streamAppendHTMLUnsafe`) inserts into its target's own tree,
    // not into a document the parser owns: markers are searched in that tree.
    pub(super) stream_target: Option<u32>,
    // The tree builder asks for the template contents when inserting its
    // children. Nested template elements have different content fragments.
    by_contents: FxHashMap<u32, Patch>,
}

impl Patches {
    pub fn insertion(&self, dom: &Dom, parent: u32, before: u32) -> (u32, u32) {
        let Some(patch) = self.by_contents.get(&parent) else { return (parent, before) };
        match &patch.mode {
            PatchMode::StreamingTargeted { target, end, .. } => {
                let Ok(target) = dom.check(*target) else { return (parent, before) };
                let end = end.and_then(|id| dom.check(id).ok()).filter(|&idx| dom.n(idx).parent == target);
                (target, end.unwrap_or(NIL))
            }
            PatchMode::StreamingInPlace { template } => {
                let Ok(tpl_idx) = dom.check(*template) else { return (parent, before) };
                let tpl_parent = dom.n(tpl_idx).parent;
                if tpl_parent != NIL {
                    (tpl_parent, tpl_idx)
                } else {
                    (parent, before)
                }
            }
            PatchMode::Buffered { .. } => (parent, before),
        }
    }

    pub fn prepare(&mut self, dom: &mut Dom, parser_doc: u32, scope: u32, template: u32) -> bool {
        let Some(el) = dom.n(template).element() else { return false };
        let contents = el.template_contents();
        // External content has a separate fetch and parsing lifecycle.
        if contents == NIL
            || el.attr("src").is_some()
            || el
                .attr("shadowrootmode")
                .is_some_and(|v| v.eq_ignore_ascii_case("open") || v.eq_ignore_ascii_case("closed"))
        {
            return false;
        }
        let Some(for_val) = el.attr("for") else { return false };
        let name = for_val.to_owned();
        let sanitize = el
            .attr("sanitize")
            .is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("sanitize"));
        let has_buffer = el.attr("buffer").is_some();
        let has_sanitize_attr = el.attr("sanitize").is_some();
        if name.is_empty() && !has_buffer && !has_sanitize_attr {
            return false;
        }
        let buffered = has_buffer || sanitize;
        // Never search outwards into the caller's fragment context, its
        // template contents, or a neighboring shadow tree.
        let owned_root = self.stream_target.map_or(parser_doc, |target| dom.root_idx(target));
        if !owned_scope(dom, scope, owned_root) {
            return false;
        }
        let scope = if self.document_scope && dom.body(dom.id_of(parser_doc)).ok().flatten() == Some(dom.id_of(scope)) {
            dom.n(scope).parent
        } else {
            scope
        };
        if !name.is_empty() && markers(dom, scope, &name).is_none() {
            return false;
        }
        if buffered {
            let tpl_id = dom.id_of(template);
            self.by_contents.insert(
                contents,
                Patch {
                    mode: PatchMode::Buffered {
                        template: tpl_id,
                        name: (!name.is_empty()).then_some(name),
                        sanitize,
                    },
                },
            );
            return false;
        }
        if name.is_empty() {
            let tpl_id = dom.id_of(template);
            self.by_contents.insert(contents, Patch { mode: PatchMode::StreamingInPlace { template: tpl_id } });
            return false;
        }
        let Some((start, end)) = markers(dom, scope, &name) else { return false };
        let target = dom.n(start).parent;
        let patch = Patch {
            mode: PatchMode::StreamingTargeted {
                target: dom.id_of(target),
                start: dom.id_of(start),
                end: end.map(|idx| dom.id_of(idx)),
            },
        };
        remove_between_markers(dom, start, end);
        self.by_contents.insert(contents, patch);
        true
    }

    pub fn close(&mut self, dom: &mut Dom, template: u32) {
        let Some(contents) = dom.n(template).element().map(|e| e.template_contents()) else { return };
        let Some(patch) = self.by_contents.remove(&contents) else { return };
        match patch.mode {
            PatchMode::StreamingTargeted { start, end, .. } => {
                remove_if_parented(dom, start);
                if let Some(end) = end.filter(|&id| id != start) {
                    remove_if_parented(dom, end);
                }
            }
            PatchMode::StreamingInPlace { template: tpl_id } => {
                remove_if_parented(dom, tpl_id);
            }
            PatchMode::Buffered { template: tpl_id, name, sanitize } => {
                if sanitize {
                    let filter = crate::sanitizer_defaults::safe_default();
                    sanitize_subtree(dom, contents, &filter);
                } else if self.live {
                    clear_parser_inserted_scripts(dom, contents);
                }
                let contents_id = dom.id_of(contents);
                match name {
                    None => {
                        if let Ok(Some(parent)) = dom.parent(tpl_id) {
                            move_children(dom, contents_id, parent, Some(tpl_id));
                            if self.live {
                                dom.queue_remove_template(tpl_id);
                            } else {
                                let _ = dom.remove_child(parent, tpl_id);
                            }
                        }
                    }
                    Some(name) => {
                        if let Ok(tpl_idx) = dom.check(tpl_id) {
                            let scope = dom.root_idx(tpl_idx);
                            if let Some((start, end)) = markers(dom, scope, &name) {
                                let target_id = dom.id_of(dom.n(start).parent);
                                let start_id = dom.id_of(start);
                                let end_id = end.map(|idx| dom.id_of(idx));
                                remove_between_markers(dom, start, end);
                                move_children(dom, contents_id, target_id, end_id);
                                remove_if_parented(dom, start_id);
                                if let Some(end_id) = end_id.filter(|&id| id != start_id) {
                                    remove_if_parented(dom, end_id);
                                }
                            }
                        }
                        if self.live {
                            dom.queue_remove_template(tpl_id);
                        } else {
                            remove_if_parented(dom, tpl_id);
                        }
                    }
                }
            }
        }
    }
}

fn remove_between_markers(dom: &mut Dom, start: u32, end: Option<u32>) {
    if end != Some(start) {
        let mut removed = Vec::new();
        let mut sibling = dom.n(start).next;
        while sibling != NIL && Some(sibling) != end {
            removed.push(dom.id_of(sibling));
            sibling = dom.n(sibling).next;
        }
        dom.set_in_template_patch(true);
        for node in removed {
            remove_if_parented(dom, node);
        }
        dom.set_in_template_patch(false);
    }
}

fn move_children(dom: &mut Dom, from_parent: NodeId, to_parent: NodeId, before: Option<NodeId>) {
    while let Ok(Some(child)) = dom.first_child(from_parent) {
        let _ = dom.insert_before(to_parent, child, before);
    }
}

fn clear_parser_inserted_scripts(dom: &mut Dom, root: u32) {
    let mut node = dom.n(root).first_child;
    while node != NIL {
        if let Some(el) = dom.n_mut(node).element_mut() {
            if el.name.local == local_name!("script")
                && (el.is_html() || el.name.ns == markup5ever::ns!(svg))
            {
                el.flags &= !PARSER_INSERTED;
            }
        }
        node = dom.following_in(node, root);
    }
}

fn sanitize_subtree(dom: &mut Dom, parent: u32, filter: &crate::fragment_filter::FragmentFilter) {
    let mut children = Vec::new();
    let mut c = dom.n(parent).first_child;
    while c != NIL {
        children.push(dom.id_of(c));
        c = dom.n(c).next;
    }
    let parent_id = dom.id_of(parent);
    for child_id in children {
        let Ok(idx) = dom.check(child_id) else { continue };
        let action = match &dom.n(idx).kind {
            NodeKind::Comment(_) => (!filter.comments).then_some(Disposition::Remove),
            NodeKind::ProcessingInstruction(pi) => {
                let keep = filter
                    .processing_instructions
                    .as_ref()
                    .map_or(!filter.remove_processing_instructions.contains(pi.target.as_ref()), |allow| {
                        allow.contains(pi.target.as_ref())
                    });
                (!keep).then_some(Disposition::Remove)
            }
            NodeKind::Element(el) => Some(filter.disposition(&el.name)),
            _ => None,
        };
        if let Some(Disposition::Remove) = action {
            let _ = dom.remove_child(parent_id, child_id);
            continue;
        }
        if let Some(el) = dom.n(idx).element() {
            let el_name = el.name.clone();
            let to_remove: Vec<_> = el
                .attrs
                .iter()
                .filter(|a| !filter.allows_attribute(&el_name, &a.name, &a.value))
                .map(|a| a.name.clone())
                .collect();
            if !to_remove.is_empty() {
                if let Some(el_mut) = dom.n_mut(idx).element_mut() {
                    if to_remove.iter().any(|q| &*q.local == "is") {
                        el_mut.is_value = None;
                    }
                    el_mut.attrs.retain(|a| !to_remove.contains(&a.name));
                }
            }
            sanitize_subtree(dom, idx, filter);
        }
    }
}

impl Dom {
    pub fn template_markers(&self, template: NodeId, name: &str) -> Option<(NodeId, Option<NodeId>)> {
        let tpl_idx = self.check(template).ok()?;
        let scope = self.root_idx(tpl_idx);
        let (start, end) = markers(self, scope, name)?;
        Some((self.id_of(start), end.map(|idx| self.id_of(idx))))
    }

    pub fn remove_between_template_markers(&mut self, start: NodeId, end: Option<NodeId>) {
        let Ok(start_idx) = self.check(start) else { return };
        let end_idx = end.and_then(|id| self.check(id).ok());
        remove_between_markers(self, start_idx, end_idx);
    }

    pub fn move_children_before(&mut self, from: NodeId, to: NodeId, before: Option<NodeId>) {
        move_children(self, from, to, before);
    }

    pub fn sanitize_template_contents(&mut self, contents: NodeId) {
        let Ok(idx) = self.check(contents) else { return };
        let filter = crate::sanitizer_defaults::safe_default();
        sanitize_subtree(self, idx, &filter);
    }

    pub fn clear_template_script_flags(&mut self, contents: NodeId) {
        let Ok(idx) = self.check(contents) else { return };
        clear_parser_inserted_scripts(self, idx);
    }
}

fn owned_scope(dom: &Dom, mut scope: u32, doc: u32) -> bool {
    loop {
        let root = dom.root_idx(scope);
        if root == doc {
            return true;
        }
        match &dom.n(root).kind {
            NodeKind::Fragment(f)
                if f.host != NIL
                    && !dom.n(f.host).element().is_some_and(|e| e.name.local == local_name!("template")) =>
            {
                scope = f.host
            }
            _ => return false,
        }
    }
}

fn remove_if_parented(dom: &mut Dom, node: NodeId) {
    // In a live document a script may have moved or removed it since.
    if let Ok(Some(parent)) = dom.parent(node) {
        let _ = dom.remove_child(parent, node);
    }
}

fn markers(dom: &Dom, scope: u32, name: &str) -> Option<(u32, Option<u32>)> {
    let mut node = dom.n(scope).first_child;
    while node != NIL {
        if let NodeKind::ProcessingInstruction(pi) = &dom.n(node).kind {
            if matches!(pi.target.as_ref(), "marker" | "start")
                && parse_pi_attributes(&pi.data)
                    .is_some_and(|attrs| attrs.iter().any(|(key, value)| key == "name" && value == name))
            {
                if pi.target.as_ref() == "marker" {
                    return Some((node, Some(node)));
                }
                let mut depth = 0usize;
                let mut sibling = dom.n(node).next;
                while sibling != NIL {
                    if let NodeKind::ProcessingInstruction(pi) = &dom.n(sibling).kind {
                        match pi.target.as_ref() {
                            "start" => depth += 1,
                            "end" if depth == 0 => return Some((node, Some(sibling))),
                            "end" => depth -= 1,
                            _ => {}
                        }
                    }
                    sibling = dom.n(sibling).next;
                }
                return Some((node, None));
            }
        }
        node = dom.following_in(node, scope);
    }
    None
}
