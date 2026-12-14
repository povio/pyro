//! Native node identity and automation geometry. Backend IDs do not retain DOM
//! nodes or old documents. Frontend mirror/mutation tracking remains unsupported.
use std::borrow::Cow;
use std::rc::{Rc, Weak};

use pyro_dom::{NodeId, NodeType};
use pyro_webapi::{node::Node, PageDom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::driver::FxHashMap;
use super::{remote, runtime::context_id, EngineHost, Queued};
use crate::msg::{self, CdpError, CdpResult};
use crate::target::{PageCommand, PageKey};

const MAX_BACKEND_NODES: usize = 4096;

/// A frame's parent frame and owner element: what walking up to the main
/// frame needs.
pub(super) type FrameLink = (Option<pyro_browser::FrameId>, Option<NodeId>);
const MAX_DESCRIPTION_NODES: usize = 1024;

struct BackendNode {
    document: Weak<PageDom>,
    node: NodeId,
}

#[derive(Default)]
pub(super) struct BackendNodes {
    ids: FxHashMap<u64, BackendNode>,
    reverse: FxHashMap<(usize, NodeId), u64>,
}

impl BackendNodes {
    pub(super) fn identify(&mut self, page: &Rc<PageDom>, node: NodeId, next: &mut u64) -> CdpResult<u64> {
        let key = (Rc::as_ptr(page) as usize, node);
        if let Some(id) = self.reverse.get(&key) {
            if self.ids.get(id).is_some_and(|entry| entry.document.upgrade().is_some_and(|old| Rc::ptr_eq(&old, page)))
            {
                return Ok(*id);
            }
        }
        if self.ids.len() >= MAX_BACKEND_NODES {
            self.ids.retain(|_, entry| {
                entry
                    .document
                    .upgrade()
                    .is_some_and(|document| !document.is_disposed() && document.dom.borrow().node(entry.node).is_ok())
            });
            self.reverse.retain(|_, id| self.ids.contains_key(id));
            if self.ids.len() >= MAX_BACKEND_NODES {
                return Err(CdpError::server("Too many backend node IDs"));
            }
        }
        if *next > i32::MAX as u64 {
            return Err(CdpError::server("Backend node ID space exhausted"));
        }
        let id = *next;
        *next += 1;
        self.ids.insert(id, BackendNode { document: Rc::downgrade(page), node });
        self.reverse.insert(key, id);
        Ok(id)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NodeParams<'a> {
    pub(super) node_id: Option<u64>,
    pub(super) backend_node_id: Option<u64>,
    #[serde(borrow)]
    pub(super) object_id: Option<Cow<'a, str>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DescribedNode {
    node_id: u64,
    backend_node_id: u64,
    node_type: u16,
    node_name: String,
    local_name: String,
    node_value: String,
    child_node_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    attributes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_document: Option<Box<DescribedNode>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<DescribedNode>>,
}

fn stale() -> CdpError {
    CdpError::server("Could not find node with given id")
}
fn dom_error(error: pyro_dom::DomError) -> CdpError {
    CdpError::server(format!("DOM error: {error:?}"))
}

fn fast_parse_describe_node(raw: &str) -> Option<(Option<u64>, Option<u64>, Option<&str>, Option<i32>, bool)> {
    let b = raw.as_bytes();
    let mut i = msg::skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = msg::skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return Some((None, None, None, None, false));
    }
    let (mut node_id, mut backend_node_id, mut object_id, mut depth, mut pierce) = (None, None, None, None, false);
    let mut seen: u8 = 0;
    loop {
        let (key, next) = msg::scan_plain_str(raw, i)?;
        i = msg::skip_json_ws(b, next);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = msg::skip_json_ws(b, i + 1);
        match key {
            "nodeId" => {
                if (seen & 1) != 0 { return None; }
                seen |= 1;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::parse_u64_digits(b, i)?;
                    node_id = Some(v);
                    i = end;
                }
            }
            "backendNodeId" => {
                if (seen & 2) != 0 { return None; }
                seen |= 2;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::parse_u64_digits(b, i)?;
                    backend_node_id = Some(v);
                    i = end;
                }
            }
            "objectId" => {
                if (seen & 4) != 0 { return None; }
                seen |= 4;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::scan_plain_str(raw, i)?;
                    object_id = Some(v);
                    i = end;
                }
            }
            "depth" => {
                if (seen & 8) != 0 { return None; }
                seen |= 8;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::parse_i64_digits(b, i)?;
                    depth = Some(i32::try_from(v).ok()?);
                    i = end;
                }
            }
            "pierce" => {
                if (seen & 16) != 0 { return None; }
                seen |= 16;
                let (v, end) = msg::parse_json_bool(b, i)?;
                pierce = v;
                i = end;
            }
            _ => {
                i = msg::skip_json_value(b, i, 0)?;
            }
        }
        i = msg::skip_json_ws(b, i);
        match b.get(i) {
            Some(&b',') => i = msg::skip_json_ws(b, i + 1),
            Some(&b'}') => {
                i = msg::skip_json_ws(b, i + 1);
                break;
            }
            _ => return None,
        }
    }
    (i == b.len()).then_some((node_id, backend_node_id, object_id, depth, pierce))
}

fn fast_parse_resolve_node(raw: &str) -> Option<(Option<u64>, Option<u64>, Option<&str>, Option<i64>, Option<&str>)> {
    let b = raw.as_bytes();
    let mut i = msg::skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = msg::skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return Some((None, None, None, None, None));
    }
    let (mut node_id, mut backend_node_id, mut object_id, mut ctx_id, mut group) = (None, None, None, None, None);
    let mut seen: u8 = 0;
    loop {
        let (key, next) = msg::scan_plain_str(raw, i)?;
        i = msg::skip_json_ws(b, next);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = msg::skip_json_ws(b, i + 1);
        match key {
            "nodeId" => {
                if (seen & 1) != 0 { return None; }
                seen |= 1;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::parse_u64_digits(b, i)?;
                    node_id = Some(v);
                    i = end;
                }
            }
            "backendNodeId" => {
                if (seen & 2) != 0 { return None; }
                seen |= 2;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::parse_u64_digits(b, i)?;
                    backend_node_id = Some(v);
                    i = end;
                }
            }
            "objectId" => {
                if (seen & 4) != 0 { return None; }
                seen |= 4;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::scan_plain_str(raw, i)?;
                    object_id = Some(v);
                    i = end;
                }
            }
            "executionContextId" => {
                if (seen & 8) != 0 { return None; }
                seen |= 8;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::parse_i64_digits(b, i)?;
                    ctx_id = Some(v);
                    i = end;
                }
            }
            "objectGroup" => {
                if (seen & 16) != 0 { return None; }
                seen |= 16;
                if b[i..].starts_with(b"null") { i += 4; } else {
                    let (v, end) = msg::scan_plain_str(raw, i)?;
                    group = Some(v);
                    i = end;
                }
            }
            _ => {
                i = msg::skip_json_value(b, i, 0)?;
            }
        }
        i = msg::skip_json_ws(b, i);
        match b.get(i) {
            Some(&b',') => i = msg::skip_json_ws(b, i + 1),
            Some(&b'}') => {
                i = msg::skip_json_ws(b, i + 1);
                break;
            }
            _ => return None,
        }
    }
    (i == b.len()).then_some((node_id, backend_node_id, object_id, ctx_id, group))
}

impl EngineHost {
    pub(super) fn resolve_dom_node(
        &mut self,
        cmd: &PageCommand<'_, '_>,
        p: &NodeParams<'_>,
    ) -> CdpResult<(Rc<PageDom>, NodeId)> {
        if usize::from(p.node_id.is_some())
            + usize::from(p.backend_node_id.is_some())
            + usize::from(p.object_id.is_some())
            != 1
        {
            return Err(CdpError::invalid_params("Specify exactly one nodeId, backendNodeId or objectId"));
        }
        if p.node_id.is_some() {
            return Err(CdpError::unsupported("DOM frontend node IDs"));
        }
        let (page, node) = if let Some(id) = p.backend_node_id {
            let state = self.pages.get(&cmd.page).ok_or_else(stale)?;
            let entry = state.dom_nodes.ids.get(&id).ok_or_else(stale)?;
            (entry.document.upgrade().ok_or_else(stale)?, entry.node)
        } else {
            let handles = self.sessions.get(cmd.session_id).ok_or_else(stale)?.handles.clone();
            let (context, object) = {
                let table = handles.borrow();
                let (context, object) = table.get(p.object_id.as_deref().expect("one selector"))?;
                (context, object.clone())
            };
            let realm = self.target_realm(cmd.page, Some(context))?;
            let scope = realm.scope().map_err(remote::js_to_cdp)?;
            let data =
                scope.unwrap::<Node>(object.get(&scope)).ok_or_else(|| CdpError::server("Object is not a DOM node"))?;
            (data.page().clone(), data.id)
        };
        // A surviving remote wrapper does not make a replaced document live.
        self.with_frame_of_document(cmd.page, &page, |_| ()).ok_or_else(stale)?;
        page.dom.borrow().node(node).map_err(dom_error)?;
        Ok((page, node))
    }

    fn describe_dom_node(
        &mut self,
        key: PageKey,
        page: &Rc<PageDom>,
        node: NodeId,
        depth: u32,
        remaining: &mut usize,
        doc_el: Option<NodeId>,
    ) -> CdpResult<DescribedNode> {
        if *remaining == 0 {
            return Err(CdpError::server("DOM description exceeds node budget"));
        }
        *remaining -= 1;
        let backend =
            self.pages.get_mut(&key).ok_or_else(stale)?.dom_nodes.identify(page, node, &mut self.next_backend_node)?;
        let (mut value, children, owns_frame) = {
            let dom = page.dom.borrow();
            let native = dom.node(node).map_err(dom_error)?;
            let ty = native.kind.node_type();
            let (child_count, children) = if depth > 0 {
                let mut kids = Vec::new();
                for c in dom.children(node).map_err(dom_error)? {
                    if kids.len() >= *remaining {
                        return Err(CdpError::server("DOM description exceeds node budget"));
                    }
                    kids.push(c);
                }
                (kids.len(), kids)
            } else {
                (dom.children(node).map_err(dom_error)?.count(), Vec::new())
            };
            let local = match &native.kind {
                pyro_dom::NodeKind::Element(e) => e.name.local.to_string(),
                _ => String::new(),
            };
            let attributes = if ty == NodeType::Element {
                Some(
                    dom.attributes(node)
                        .map_err(dom_error)?
                        .iter()
                        .flat_map(|a| [a.qualified_name(), a.value.to_string()])
                        .collect(),
                )
            } else {
                None
            };
            let value = DescribedNode {
                node_id: 0,
                backend_node_id: backend,
                node_type: ty as u16,
                node_name: dom.node_name(node).map_err(dom_error)?,
                local_name: local,
                node_value: native.kind.char_data().unwrap_or("").to_owned(),
                child_node_count: child_count,
                attributes,
                frame_id: None,
                content_document: None,
                children: None,
            };
            let owns_frame = node == page.document() || doc_el == Some(node);
            (value, children, owns_frame)
        };
        let state = self.pages.get(&key).ok_or_else(stale)?;
        let page_id = state.id;
        if owns_frame {
            value.frame_id = Some(self.with_frame_of_document(key, page, |f| f.id.0.clone()).ok_or_else(stale)?);
        }
        if let Some(child_id) = self.thread.browser.frame_of_owner(page_id, node) {
            value.frame_id = Some(child_id.0.clone());
            if depth > 0 {
                if let Some(child) =
                    self.thread.browser.with_frame(page_id, &child_id, |f| f.page_dom.clone()).flatten()
                {
                    let child_doc_el = child.dom.borrow().document_element(child.document()).map_err(dom_error)?;
                    value.content_document = Some(Box::new(self.describe_dom_node(
                        key,
                        &child,
                        child.document(),
                        depth - 1,
                        remaining,
                        child_doc_el,
                    )?));
                }
            }
        }
        if depth > 0 {
            if children.len() > *remaining {
                return Err(CdpError::server("DOM description exceeds node budget"));
            }
            let mut described = Vec::with_capacity(children.len());
            for child in children {
                described.push(self.describe_dom_node(key, page, child, depth - 1, remaining, doc_el)?);
            }
            value.children = Some(described);
        }
        Ok(value)
    }

    pub(super) fn dom_domain(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        match action {
            "enable" | "disable" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P {
                    include_whitespace: Option<String>,
                }
                let p: P = cmd.command.params()?;
                if p.include_whitespace.as_deref().is_some_and(|v| v != "none") {
                    return Err(CdpError::unsupported("DOM whitespace mirror tracking"));
                }
                self.session_mut(cmd.session_id)?.dom_enabled = action == "enable";
                return Ok(Some(json!({})));
            }
            "getFrameOwner" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P {
                    frame_id: String,
                }
                let p: P = cmd.command.params()?;
                let state = self.pages.get(&cmd.page).ok_or_else(stale)?;
                let frame =
                    self.thread.browser.frame(state.id, &pyro_browser::FrameId(p.frame_id)).ok_or_else(stale)?;
                let owner = frame.owner.ok_or_else(stale)?;
                let parent = self
                    .thread
                    .browser
                    .frame(state.id, frame.parent.as_ref().ok_or_else(stale)?)
                    .and_then(|f| f.page_dom)
                    .ok_or_else(stale)?;
                let backend = self.pages.get_mut(&cmd.page).ok_or_else(stale)?.dom_nodes.identify(
                    &parent,
                    owner,
                    &mut self.next_backend_node,
                )?;
                return Ok(Some(json!({"backendNodeId": backend})));
            }
            "describeNode" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P<'a> {
                    node_id: Option<u64>,
                    backend_node_id: Option<u64>,
                    #[serde(borrow)]
                    object_id: Option<Cow<'a, str>>,
                    depth: Option<i32>,
                    #[serde(default)]
                    pierce: bool,
                }
                #[derive(Serialize)]
                struct DescribeNodeResult {
                    node: DescribedNode,
                }
                let p: P<'_> = match cmd.command.raw_params().and_then(|r| fast_parse_describe_node(r.get())) {
                    Some((node_id, backend_node_id, object_id, depth, pierce)) => P {
                        node_id,
                        backend_node_id,
                        object_id: object_id.map(Cow::Borrowed),
                        depth,
                        pierce,
                    },
                    None => cmd.command.params_borrowed()?,
                };
                let (page, node) = self.resolve_dom_node(
                    cmd,
                    &NodeParams { node_id: p.node_id, backend_node_id: p.backend_node_id, object_id: p.object_id },
                )?;
                if p.pierce {
                    return Err(CdpError::unsupported("DOM pierced subtree descriptions"));
                }
                let depth = p.depth.unwrap_or(1);
                if !(0..=32).contains(&depth) {
                    return Err(CdpError::invalid_params("DOM depth must be between 0 and 32"));
                }
                let doc_el = page.dom.borrow().document_element(page.document()).map_err(dom_error)?;
                let mut remaining = MAX_DESCRIPTION_NODES;
                let node = self.describe_dom_node(cmd.page, &page, node, depth as u32, &mut remaining, doc_el)?;
                self.collector.push(Queued::Frame(msg::result_frame(
                    cmd.command.id,
                    &DescribeNodeResult { node },
                    Some(cmd.session_id),
                )));
                return Ok(None);
            }
            "resolveNode" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P<'a> {
                    node_id: Option<u64>,
                    backend_node_id: Option<u64>,
                    #[serde(borrow)]
                    object_id: Option<Cow<'a, str>>,
                    execution_context_id: Option<i64>,
                    #[serde(borrow)]
                    object_group: Option<Cow<'a, str>>,
                }
                #[derive(Serialize)]
                struct ResolveNodeResult {
                    object: crate::runtime_protocol::RemoteObject,
                }
                let p: P<'_> = match cmd.command.raw_params().and_then(|r| fast_parse_resolve_node(r.get())) {
                    Some((node_id, backend_node_id, object_id, execution_context_id, object_group)) => P {
                        node_id,
                        backend_node_id,
                        object_id: object_id.map(Cow::Borrowed),
                        execution_context_id,
                        object_group: object_group.map(Cow::Borrowed),
                    },
                    None => cmd.command.params_borrowed()?,
                };
                let (page, node) = self.resolve_dom_node(
                    cmd,
                    &NodeParams { node_id: p.node_id, backend_node_id: p.backend_node_id, object_id: p.object_id },
                )?;
                let realm = if let Some(id) = p.execution_context_id {
                    let realm = self.target_realm(cmd.page, Some(id))?;
                    let target_id = realm.id();
                    let belongs = self
                        .with_frame_of_document(cmd.page, &page, |f| f.realms.iter().any(|r| r.realm.id() == target_id))
                        .ok_or_else(stale)?;
                    if !belongs {
                        return Err(CdpError::server("Execution context belongs to a different frame"));
                    }
                    realm
                } else {
                    self.with_frame_of_document(cmd.page, &page, |f| {
                        f.realms.iter().find(|r| r.world.is_none()).map(|r| r.realm.clone())
                    })
                    .flatten()
                    .ok_or_else(stale)?
                };
                let scope = realm.scope().map_err(remote::js_to_cdp)?;
                let object = pyro_webapi::wrap_node(&scope, &page, node).map_err(remote::js_to_cdp)?;
                let described = remote::describe(&scope, object.value(), false)?;
                let handles = self.sessions.get(cmd.session_id).ok_or_else(stale)?.handles.clone();
                let obj = remote::register(described, &handles, context_id(realm.id()), p.object_group.as_deref())?;
                self.collector.push(Queued::Frame(msg::result_frame(
                    cmd.command.id,
                    &ResolveNodeResult { object: obj },
                    Some(cmd.session_id),
                )));
                return Ok(None);
            }
            "getBoxModel"
            | "getContentQuads"
            | "scrollIntoViewIfNeeded"
            | "focus"
            | "setFileInputFiles" => {}
            _ => return Err(CdpError::unsupported(&cmd.command.method)),
        }
        let p: NodeParams<'_> = cmd.command.params_borrowed()?;
        let (page, node) = self.resolve_dom_node(cmd, &p)?;
        let result = match action {
            // Files by path, as Playwright sends for a local browser; input
            // and change fire as when a user picks them.
            "setFileInputFiles" => {
                #[derive(Deserialize)]
                struct P {
                    files: Vec<String>,
                }
                let p: P = cmd.command.params()?;
                if super::driver::not_a_file_input(&page, node).is_some() {
                    return Err(CdpError::server("Node is not a file input element"));
                }
                let files =
                    p.files.iter().map(|f| super::driver::read_upload_path(f)).collect::<CdpResult<Vec<_>>>()?;
                super::driver::set_file_input(&page, node, &files).map_err(CdpError::server)?;
                json!({})
            }
            _ => {
                let frame = self.with_frame_of_document(cmd.page, &page, |f| (f.parent.clone(), f.owner));
                let frame = frame.ok_or_else(stale)?;
                // Child frames report main-frame viewport coordinates, as Chrome
                // does for same-process iframes.
                let transforms = if action == "focus" { Vec::new() } else { self.frame_transforms(cmd.page, &frame)? };
                let to_root = |mut q| {
                    for transform in &transforms {
                        q = transform.quad(q);
                    }
                    q
                };
                let (rect, quads) = {
                    let dom = page.dom.borrow();
                    if dom.root_node(node, true).map_err(dom_error)? != page.document() {
                        return Err(CdpError::server("Node is detached from document"));
                    }
                    if dom.node_type(node).map_err(dom_error)? != NodeType::Element {
                        return Err(CdpError::server("Node does not have a layout object"));
                    }
                    let layout = page.layout();
                    let quads = matches!(action, "getBoxModel" | "getContentQuads")
                        .then(|| layout.box_quads(&dom, node))
                        .flatten();
                    let rect = if quads.is_some() {
                        pyro_dom::layout::Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }
                    } else {
                        layout
                            .client_rect(&dom, node)
                            .ok_or_else(|| CdpError::server("Node does not have a layout object"))?
                    };
                    (rect, quads)
                };
                // Quantize local layout geometry before projecting it through
                // iframe owners. Transformed root coordinates retain fractions.
                let rect = rect.layout_units();
                let (rx, ry) = (rect.x, rect.y);
                let quad =
                    to_root([rx, ry, rx + rect.width, ry, rx + rect.width, ry + rect.height, rx, ry + rect.height]);
                #[derive(Serialize)]
                struct BoxModel {
                    content: [f64; 8],
                    padding: [f64; 8],
                    border: [f64; 8],
                    margin: [f64; 8],
                    width: i64,
                    height: i64,
                }
                #[derive(Serialize)]
                struct BoxModelResult {
                    model: BoxModel,
                }
                #[derive(Serialize)]
                struct ContentQuadsResult {
                    quads: Vec<[f64; 8]>,
                }
                match (action, quads) {
                    ("getBoxModel", Some(q)) => {
                        let border = offset_quad(q.border, 0.0, 0.0, !q.transformed);
                        let unit = |v: [f64; 4]| if q.transformed { v } else { v.map(pyro_dom::layout::layout_unit) };
                        let (b, p, m) = (unit(q.border_widths), unit(q.padding), unit(q.margin));
                        let inset = |by: [f64; 4]| inset_quad(&border, q.width, q.height, by, q.transformed);
                        let padding = inset(b);
                        let content = inset([b[0] + p[0], b[1] + p[1], b[2] + p[2], b[3] + p[3]]);
                        let margin = inset(m.map(|v| -v));
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &BoxModelResult {
                                model: BoxModel {
                                    content: to_root(content),
                                    padding: to_root(padding),
                                    border: to_root(border),
                                    margin: to_root(margin),
                                    width: q.width.round() as i64,
                                    height: q.height.round() as i64,
                                },
                            },
                            Some(cmd.session_id),
                        )));
                        return Ok(None);
                    }
                    ("getContentQuads", Some(q)) => {
                        let quads: Vec<[f64; 8]> = if q.fragments.is_empty() {
                            vec![to_root(offset_quad(q.border, 0.0, 0.0, !q.transformed))]
                        } else {
                            q.fragments.iter().map(|f| to_root(offset_quad(*f, 0.0, 0.0, true))).collect()
                        };
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &ContentQuadsResult { quads },
                            Some(cmd.session_id),
                        )));
                        return Ok(None);
                    }
                    ("getBoxModel", None) => {
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &BoxModelResult {
                                model: BoxModel {
                                    content: quad,
                                    padding: quad,
                                    border: quad,
                                    margin: quad,
                                    width: rect.width.round() as i64,
                                    height: rect.height.round() as i64,
                                },
                            },
                            Some(cmd.session_id),
                        )));
                        return Ok(None);
                    }
                    ("getContentQuads", None) => {
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &ContentQuadsResult { quads: vec![quad] },
                            Some(cmd.session_id),
                        )));
                        return Ok(None);
                    }
                    ("focus", _) => {
                        if !page.dom.borrow().is_focusable(node).map_err(dom_error)? {
                            return Err(CdpError::server("Node is not focusable"));
                        }
                        pyro_webapi::input::focus_element(&page, node);
                        json!({})
                    }
                    ("scrollIntoViewIfNeeded", _) => {
                        #[derive(Deserialize)]
                        struct Area {
                            x: f64,
                            y: f64,
                            width: f64,
                            height: f64,
                        }
                        #[derive(Deserialize)]
                        struct P {
                            rect: Option<Area>,
                        }
                        let rect = cmd.command.params::<P>()?.rect;
                        reveal(&page, node);
                        // `rect` (relative to the node's border box; Playwright sends it
                        // for positional clicks): after revealing the node, scroll the
                        // window by the least amount that brings the area into view.
                        if let Some(area) = rect {
                            reveal_area(&page, node, area.x, area.y, area.width, area.height);
                        }
                        // Then each owning iframe inside its parent document.
                        let page_id = self.pages.get(&cmd.page).ok_or_else(stale)?.id;
                        let mut cur = frame;
                        while let (Some(parent_id), Some(owner)) = cur {
                            let parent = self
                                .thread
                                .browser
                                .with_frame(page_id, &parent_id, |f| (f.parent.clone(), f.owner, f.page_dom.clone()));
                            let Some((parent, parent_owner, parent_dom)) = parent else { break };
                            if let Some(parent_dom) = parent_dom.as_ref() {
                                reveal(parent_dom, owner);
                            }
                            cur = (parent, parent_owner);
                        }
                        json!({})
                    }
                    _ => unreachable!(),
                }
            }
        };
        Ok(Some(result))
    }
}

/// The affine map from an iframe's content coordinates to its parent's
/// viewport. Border quads include transforms on the owner and its ancestors;
/// the content inset is measured along the owner's local axes.
#[derive(Clone)]
pub(super) struct FrameTransform {
    origin: (f64, f64),
    x_axis: (f64, f64),
    y_axis: (f64, f64),
    clip: Option<(f64, f64)>,
}

impl FrameTransform {
    pub(super) fn of_owner_with_child(page: &PageDom, owner: NodeId, child: Option<&PageDom>) -> Option<Self> {
        let placement = child.and_then(|c| pyro_webapi::layout_api::svg_subdoc_placement(page, owner, c));
        let layout = page.layout();
        let dom = page.dom.borrow();
        let (fx, fy, clip) = match placement {
            Some((fx, fy, fw, fh)) => (fx, fy, Some((fw, fh))),
            None => (0.0, 0.0, layout.content_size(&dom, owner)),
        };
        let rect = layout.client_rect(&dom, owner)?;
        let inset = layout.content_offset(&dom, owner).unwrap_or_default();
        let (ox, oy) = (inset.0 + fx, inset.1 + fy);
        if let Some(q) = layout.box_quads(&dom, owner).filter(|q| q.transformed && q.width > 0.0 && q.height > 0.0) {
            let x_axis = ((q.border[2] - q.border[0]) / q.width, (q.border[3] - q.border[1]) / q.width);
            let y_axis = ((q.border[6] - q.border[0]) / q.height, (q.border[7] - q.border[1]) / q.height);
            Some(Self {
                origin: (
                    q.border[0] + ox * x_axis.0 + oy * y_axis.0,
                    q.border[1] + ox * x_axis.1 + oy * y_axis.1,
                ),
                x_axis,
                y_axis,
                clip,
            })
        } else {
            Some(Self {
                origin: (
                    pyro_dom::layout::layout_unit(rect.x + ox),
                    pyro_dom::layout::layout_unit(rect.y + oy),
                ),
                x_axis: (1.0, 0.0),
                y_axis: (0.0, 1.0),
                clip,
            })
        }
    }

    pub(super) fn outside_clip(&self, x: f64, y: f64) -> bool {
        self.clip.is_some_and(|(w, h)| x < 0.0 || y < 0.0 || x >= w || y >= h)
    }

    fn quad(&self, mut q: [f64; 8]) -> [f64; 8] {
        for point in q.chunks_exact_mut(2) {
            let (x, y) = (point[0], point[1]);
            point[0] = self.origin.0 + x * self.x_axis.0 + y * self.y_axis.0;
            point[1] = self.origin.1 + x * self.x_axis.1 + y * self.y_axis.1;
        }
        q
    }

    pub(super) fn inverse_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let det = self.x_axis.0 * self.y_axis.1 - self.x_axis.1 * self.y_axis.0;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let (x, y) = (x - self.origin.0, y - self.origin.1);
        Some(((x * self.y_axis.1 - y * self.y_axis.0) / det, (y * self.x_axis.0 - x * self.x_axis.1) / det))
    }
}

/// A quad moved by a child frame's offset; `units` quantizes the points to
/// layout units, as Chromium reports untransformed geometry.
fn offset_quad(q: [f64; 8], ox: f64, oy: f64, units: bool) -> [f64; 8] {
    let mut out = q;
    for i in 0..4 {
        out[2 * i] += ox;
        out[2 * i + 1] += oy;
    }
    if units {
        out = out.map(pyro_dom::layout::layout_unit);
    }
    out
}

/// `border` (clockwise from its top-left corner, an affine image of a
/// `width` x `height` box when `transformed`, else that box itself) inset by
/// `by` (top, right, bottom, left; negative grows it), mapped like the box.
fn inset_quad(border: &[f64; 8], width: f64, height: f64, by: [f64; 4], transformed: bool) -> [f64; 8] {
    // What one CSS px along the box's own x and y axes moves in the page.
    let axis = |dx: f64, dy: f64, len: f64, fallback: (f64, f64)| {
        if transformed && len > 0.0 {
            (dx / len, dy / len)
        } else {
            fallback
        }
    };
    let ux = axis(border[2] - border[0], border[3] - border[1], width, (1.0, 0.0));
    let uy = axis(border[6] - border[0], border[7] - border[1], height, (0.0, 1.0));
    let (width, height) = if transformed { (width, height) } else { (border[2] - border[0], border[7] - border[1]) };
    let at = |u: f64, v: f64| (border[0] + u * ux.0 + v * uy.0, border[1] + u * ux.1 + v * uy.1);
    let (top, right, bottom, left) = (by[0], by[1], by[2], by[3]);
    let corners =
        [at(left, top), at(width - right, top), at(width - right, height - bottom), at(left, height - bottom)];
    [corners[0].0, corners[0].1, corners[1].0, corners[1].1, corners[2].0, corners[2].1, corners[3].0, corners[3].1]
}

/// `DOM.scrollIntoViewIfNeeded` for `node` in its document, queueing the scroll events.
pub(super) fn reveal(page: &Rc<PageDom>, node: NodeId) {
    let moved = page.layout.borrow_mut().scroll_into_view_if_needed_targets(&page.dom.borrow(), node);
    for target in moved {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
            pyro_dom::layout::ScrollTarget::Viewport => None,
        };
        pyro_webapi::layout_api::fire_scroll(page, node);
    }
}

/// Tries center alignment without bypassing the driver's subsequent hit test.
pub(super) fn reveal_centered(page: &Rc<PageDom>, node: NodeId) -> bool {
    let moved = page.layout.borrow_mut().scroll_into_view_centered_targets(&page.dom.borrow(), node);
    let changed = !moved.is_empty();
    for target in moved {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
            pyro_dom::layout::ScrollTarget::Viewport => None,
        };
        pyro_webapi::layout_api::fire_scroll(page, node);
    }
    changed
}

/// What Playwright's pointer actions do after their hit target was intercepted: a forced
/// `scrollIntoView` per retry, `end`, `center`, then `start` on both axes
/// (`_retryPointerAction`), so the target leaves what covers it and a scroll can dismiss
/// what dismisses on scroll (a tooltip). Center first, as before; `end` and `start` when it
/// moves nothing: a target at the far end of a scroller already at its limit (a
/// `position: sticky` actions column) only moves away from it.
pub(super) fn reveal_past_interception(page: &Rc<PageDom>, node: NodeId) -> bool {
    use pyro_dom::layout::ScrollAlign;
    if reveal_centered(page, node) {
        return true;
    }
    for align in [ScrollAlign::End, ScrollAlign::Start] {
        let moved = page.layout.borrow_mut().scroll_into_view_aligned_script_targets(&page.dom.borrow(), node, align, align);
        if moved.is_empty() {
            continue;
        }
        for target in moved {
            let node = match target {
                pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
                pyro_dom::layout::ScrollTarget::Viewport => None,
            };
            pyro_webapi::layout_api::fire_scroll(page, node);
        }
        return true;
    }
    false
}

/// Scrolls the window so the node-relative area is visible, as little as
/// possible (nearest edge), queueing a scroll event when it moved.
fn reveal_area(page: &Rc<PageDom>, node: NodeId, x: f64, y: f64, width: f64, height: f64) {
    let dom = page.dom.borrow();
    let mut layout = page.layout.borrow_mut();
    let origin = layout.bounding_client_rect(&dom, node);
    let (left, top) = (origin.left() + x, origin.top() + y);
    let nearest = |start: f64, size: f64, viewport: f64, scroll: i32| -> Option<i32> {
        let end = start + size.max(0.0);
        let delta = if start < 0.0 {
            start
        } else if end > viewport {
            (end - viewport).min(start)
        } else {
            return None;
        };
        // (The viewport clamps it to its range, negative too: `window_scroll_to`.)
        Some((scroll as f64 + delta).trunc().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
    };
    let dx = nearest(left, width, layout.inner_width() as f64, layout.scroll_x());
    let dy = nearest(top, height, layout.inner_height() as f64, layout.scroll_y());
    if (dx.is_some() || dy.is_some()) && layout.window_scroll_to(&dom, dx, dy) {
        drop(layout);
        drop(dom);
        pyro_webapi::layout_api::fire_scroll(page, None);
    }
}

impl EngineHost {
    /// Child-to-parent content-box transforms, innermost first. Geometry
    /// must cross every frame boundary, including transformed ancestors.
    /// `frame` is the frame's parent id and owner element.
    pub(super) fn frame_transforms(&self, page: PageKey, frame: &FrameLink) -> CdpResult<Vec<FrameTransform>> {
        let page_id = self.pages.get(&page).ok_or_else(stale)?.id;
        let mut transforms = Vec::new();
        let mut cur = frame.clone();
        while let (Some(parent_id), Some(owner)) = cur {
            let parent = self
                .thread
                .browser
                .with_frame(page_id, &parent_id, |f| (f.parent.clone(), f.owner, f.page_dom.clone()));
            let (parent, parent_owner, dom) = parent.ok_or_else(stale)?;
            let dom = dom.ok_or_else(stale)?;
            let child = self
                .thread
                .browser
                .frame_of_owner(page_id, owner)
                .and_then(|fid| self.thread.browser.with_frame(page_id, &fid, |f| f.page_dom.clone()).flatten());
            transforms.push(
                FrameTransform::of_owner_with_child(&dom, owner, child.as_deref())
                    .ok_or_else(|| CdpError::server("Frame owner does not have a layout object"))?,
            );
            cur = (parent, parent_owner);
        }
        Ok(transforms)
    }

    /// Page.fileChooserOpened to the sessions intercepting file choosers, with
    /// the input's backend node id (resolved by Playwright via DOM.resolveNode).
    pub(super) fn file_chooser_opened(
        &mut self,
        page: PageKey,
        frame_id: &pyro_browser::FrameId,
        input: NodeId,
        multiple: bool,
    ) {
        let sessions = self.sessions_of(page, |s| s.intercept_file_chooser);
        if sessions.is_empty() {
            return;
        }
        let Some(state) = self.pages.get(&page) else { return };
        let Some(document) = self.thread.browser.with_frame(state.id, frame_id, |f| f.page_dom.clone()).flatten()
        else {
            return;
        };
        let Some(state) = self.pages.get_mut(&page) else { return };
        let Ok(backend) = state.dom_nodes.identify(&document, input, &mut self.next_backend_node) else { return };
        let mode = if multiple { "selectMultiple" } else { "selectSingle" };
        for s in &sessions {
            self.event(
                "Page.fileChooserOpened",
                &serde_json::json!({ "frameId": frame_id.0, "mode": mode, "backendNodeId": backend }),
                s,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn backend_table_is_bounded_nonretaining_and_generation_checked() {
        let dom = Rc::new(RefCell::new(pyro_dom::Dom::new()));
        let doc = dom.borrow_mut().create_document(pyro_dom::DocumentKind::Html, "about:blank");
        dom.borrow_mut().set_document_active(doc, true).unwrap();
        let page = PageDom::new(dom.clone(), doc);
        let mut table = BackendNodes::default();
        let mut next = 1;
        let first = dom.borrow_mut().create_element(doc, "div").unwrap();
        let first_id = table.identify(&page, first, &mut next).unwrap();
        for _ in 1..MAX_BACKEND_NODES {
            let node = dom.borrow_mut().create_element(doc, "div").unwrap();
            table.identify(&page, node, &mut next).unwrap();
        }
        let extra = dom.borrow_mut().create_element(doc, "div").unwrap();
        assert!(table.identify(&page, extra, &mut next).is_err());
        assert_eq!(Rc::strong_count(&page), 1, "backend IDs do not retain binding documents");
        dom.borrow_mut().collect_garbage();
        assert!(dom.borrow().node(first).is_err());
        let replacement = dom.borrow_mut().create_element(doc, "span").unwrap();
        let replacement_id = table.identify(&page, replacement, &mut next).unwrap();
        assert_ne!(replacement_id, first_id);
        assert!(!table.ids.contains_key(&first_id), "full-table sweep discards dead generations");
        drop(page);
        assert!(table.ids.values().all(|entry| entry.document.upgrade().is_none()));
    }
}
