//! External `<template for="..." src="...">` partial updates (streaming & buffered).
use std::rc::Rc;

use pyro_dom::parse::streaming::StreamingFragmentParser;
use pyro_dom::parse::ParseStep;
use pyro_dom::NodeId;
use pyro_webapi::PageDom;

use crate::loader::{element_referrer_policy, FetchRequest, Resource, ResourceKind};
use crate::{Browser, FrameKey, LoaderId};

pub(crate) struct TemplateStream {
    page: FrameKey,
    loader: LoaderId,
    bindings: Rc<PageDom>,
    template: NodeId,
    start_id: Option<NodeId>,
    end_id: Option<NodeId>,
    parser: StreamingFragmentParser,
    utf8_buf: Vec<u8>,
}

struct TemplateFetchMeta {
    for_val: String,
    buffered: bool,
    sanitize: bool,
    integrity: Option<String>,
}

fn decode_utf8_chunk(buf: &mut Vec<u8>, bytes: &[u8], last: bool) -> String {
    if buf.is_empty() && last {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    buf.extend_from_slice(bytes);
    if last {
        let s = String::from_utf8_lossy(buf).into_owned();
        buf.clear();
        return s;
    }
    let mut out = String::new();
    loop {
        match std::str::from_utf8(buf) {
            Ok(s) => {
                out.push_str(s);
                buf.clear();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    out.push_str(std::str::from_utf8(&buf[..valid]).expect("valid utf8 prefix"));
                }
                match e.error_len() {
                    Some(len) => {
                        out.push('\u{FFFD}');
                        buf.drain(..valid + len);
                    }
                    None => {
                        if valid > 0 {
                            buf.drain(..valid);
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

impl Browser {
    pub(crate) fn template_src_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loader = state.main_frame.loader_id.clone();
        let base = state.main_frame.base_url.clone();
        let frame_url = state.main_frame.url.clone();
        let frame_id = state.main_frame.id.0.clone();
        drop(state);

        let (
            connected,
            raw_src,
            for_val,
            buffer_attr,
            sanitize_attr,
            integrity,
            crossorigin,
            referrer_policy,
            resolved_base,
        ) = {
            let dom = bindings.dom.borrow();
            let connected = dom.is_connected(node).unwrap_or(false);
            let attr = |k: &str| dom.get_attribute(node, k).ok().flatten().map(str::to_owned);
            let for_val = attr("for");
            let raw_src = attr("src");
            let buffer_attr = attr("buffer").is_some();
            let sanitize_attr = attr("sanitize");
            let integrity = attr("integrity");
            let crossorigin = attr("crossorigin");
            let referrer_policy = element_referrer_policy(&dom, node);
            let node_base = crate::loader::node_base_url(&dom, node).unwrap_or_else(|| base.clone());
            (
                connected,
                raw_src,
                for_val,
                buffer_attr,
                sanitize_attr,
                integrity,
                crossorigin,
                referrer_policy,
                node_base,
            )
        };

        let (Some(for_val), Some(raw_src)) = (for_val, raw_src) else { return };
        if !connected || raw_src.trim().is_empty() {
            return;
        }
        let sanitize = sanitize_attr
            .as_deref()
            .is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("sanitize"));
        if for_val.is_empty() && !buffer_attr && sanitize_attr.is_none() {
            return;
        }
        if !for_val.is_empty() && bindings.dom.borrow().template_markers(node, &for_val).is_none() {
            return;
        }
        let Some(parsed_url) = url::Url::parse(&resolved_base)
            .ok()
            .and_then(|b| b.join(raw_src.trim()).ok())
            .or_else(|| url::Url::parse(raw_src.trim()).ok())
        else {
            return;
        };
        let url = parsed_url.to_string();

        if self.template_fetches.get(&node).is_some_and(|(l, u)| *l == loader && *u == url) {
            return;
        }
        self.template_fetches.insert(node, (loader.clone(), url.clone()));

        let mut check = pyro_net::csp::CspRequest::new(parsed_url, pyro_net::csp::RequestDest::Script);
        check.initiator = pyro_webapi::csp::element_initiator(&bindings, node, false);
        check.raw_url = Some(raw_src);
        let Ok(csp) = pyro_webapi::csp::check_request(&bindings, check, Some(node)) else {
            return;
        };

        let buffered = buffer_attr || sanitize || integrity.is_some();
        let Some(resource_loader) = self.loader_for(page) else { return };
        let meta = TemplateFetchMeta {
            for_val,
            buffered,
            sanitize,
            integrity: integrity.clone(),
        };
        let request = FetchRequest {
            parser_priority: false,
            render_blocking: false,
            post: None,
            url,
            kind: ResourceKind::Template { stream: !buffered },
            page: page.page,
            referrer: Some(frame_url),
            referrer_policy,
            frame_id: Some(frame_id),
            loader_id: Some(loader.0.clone()),
            crossorigin: Some(crossorigin.unwrap_or_else(|| "anonymous".to_owned())),
            credentials: None,
            initiator: None,
            initiator_url: None,
            module: None,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity,
            csp,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
        };
        let weak = Rc::downgrade(&bindings);
        resource_loader.fetch(self, request, Box::new(move |b: &mut Browser, result| {
            let Some(bindings) = weak.upgrade() else { return };
            b.finish_template_src(page, &loader, &bindings, node, meta, result);
        }));
    }

    fn finish_template_src(
        &mut self,
        page: FrameKey,
        loader: &LoaderId,
        bindings: &Rc<PageDom>,
        node: NodeId,
        meta: TemplateFetchMeta,
        result: Result<Resource, String>,
    ) {
        if !self.doc(page).is_some_and(|p| p.main_frame.loader_id == *loader) {
            return;
        }
        let Ok(res) = result else { return };
        if !(200..300).contains(&res.status) {
            return;
        }
        if let Some(expected) = meta.integrity.as_deref() {
            if !pyro_webapi::sri::matches(expected, &res.body) {
                return;
            }
        }
        if !bindings.dom.borrow().is_connected(node).unwrap_or(false) {
            return;
        }

        if meta.buffered {
            self.apply_buffered_template_src(page, bindings, node, &meta, &res.body);
            return;
        }

        let (target_id, start_id, end_id) = if meta.for_val.is_empty() {
            let Ok(Some(parent)) = bindings.dom.borrow().parent(node) else { return };
            (parent, None, Some(node))
        } else {
            let Some((start, end)) = bindings.dom.borrow().template_markers(node, &meta.for_val) else { return };
            bindings.dom.borrow_mut().remove_between_template_markers(start, end);
            let Ok(Some(parent)) = bindings.dom.borrow().parent(start) else { return };
            (parent, Some(start), end)
        };

        let before = end_id.or(start_id);
        let Ok(mut parser) = StreamingFragmentParser::new(bindings.dom.clone(), target_id, target_id, before, true) else {
            return;
        };
        let mut utf8_buf = Vec::new();
        let sid = self.delivering_stream_id;
        self.feed_template_chunk(page, &mut parser, &mut utf8_buf, &res.body, sid.is_none());
        if let Some(sid) = sid {
            self.streaming_templates.insert(
                sid,
                TemplateStream {
                    page,
                    loader: loader.clone(),
                    bindings: bindings.clone(),
                    template: node,
                    start_id,
                    end_id,
                    parser,
                    utf8_buf,
                },
            );
        } else {
            self.finalize_template_stream(page, bindings, node, start_id, end_id, &mut parser);
        }
    }

    fn apply_buffered_template_src(
        &mut self,
        page: FrameKey,
        bindings: &Rc<PageDom>,
        node: NodeId,
        meta: &TemplateFetchMeta,
        bytes: &[u8],
    ) {
        let Ok(Some(contents)) = bindings.dom.borrow().template_contents(node) else { return };
        let context = if meta.for_val.is_empty() {
            bindings.dom.borrow().parent(node).ok().flatten()
        } else {
            bindings
                .dom
                .borrow()
                .template_markers(node, &meta.for_val)
                .and_then(|(start, _)| bindings.dom.borrow().parent(start).ok().flatten())
        };
        let Some(context) = context else { return };
        let Ok(mut parser) = StreamingFragmentParser::new(bindings.dom.clone(), context, contents, None, false) else {
            return;
        };
        let text = String::from_utf8_lossy(bytes);
        let _ = parser.write(&text);
        let _ = parser.close();

        {
            let mut dom = bindings.dom.borrow_mut();
            if meta.sanitize {
                dom.sanitize_template_contents(contents);
            } else {
                dom.clear_template_script_flags(contents);
            }
            if meta.for_val.is_empty() {
                if let Ok(Some(parent)) = dom.parent(node) {
                    dom.move_children_before(contents, parent, Some(node));
                    let _ = dom.remove_child(parent, node);
                }
            } else if let Some((start, end)) = dom.template_markers(node, &meta.for_val) {
                if let Ok(Some(target)) = dom.parent(start) {
                    dom.remove_between_template_markers(start, end);
                    dom.move_children_before(contents, target, end.or(Some(start)));
                    if let Ok(Some(p)) = dom.parent(start) {
                        let _ = dom.remove_child(p, start);
                    }
                    if let Some(end) = end.filter(|&e| e != start) {
                        if let Ok(Some(p)) = dom.parent(end) {
                            let _ = dom.remove_child(p, end);
                        }
                    }
                }
                if let Ok(Some(p)) = dom.parent(node) {
                    let _ = dom.remove_child(p, node);
                }
            }
        }
        self.drain_dom_resources(page);
    }

    pub(crate) fn stream_template_chunk(&mut self, id: u64, chunk: bytes::Bytes) {
        let Some(mut st) = self.streaming_templates.remove(&id) else { return };
        if !self.doc(st.page).is_some_and(|p| p.main_frame.loader_id == st.loader) {
            return;
        }
        self.feed_template_chunk(st.page, &mut st.parser, &mut st.utf8_buf, &chunk, false);
        self.streaming_templates.insert(id, st);
    }

    pub(crate) fn stream_template_eof(&mut self, id: u64) {
        let Some(mut st) = self.streaming_templates.remove(&id) else { return };
        if !self.doc(st.page).is_some_and(|p| p.main_frame.loader_id == st.loader) {
            return;
        }
        self.feed_template_chunk(st.page, &mut st.parser, &mut st.utf8_buf, &[], true);
        self.finalize_template_stream(st.page, &st.bindings, st.template, st.start_id, st.end_id, &mut st.parser);
    }

    fn feed_template_chunk(
        &mut self,
        page: FrameKey,
        parser: &mut StreamingFragmentParser,
        utf8_buf: &mut Vec<u8>,
        bytes: &[u8],
        last: bool,
    ) {
        let out = decode_utf8_chunk(utf8_buf, bytes, last);
        let mut step = match parser.write(&out) {
            Ok(s) => s,
            Err(_) => return,
        };
        while let ParseStep::Script(script_id) = step {
            self.drain_dom_resources(page);
            self.script_event(page, script_id);
            step = match parser.resume() {
                Ok(s) => s,
                Err(_) => return,
            };
        }
        self.drain_dom_resources(page);
    }

    fn finalize_template_stream(
        &mut self,
        page: FrameKey,
        bindings: &Rc<PageDom>,
        node: NodeId,
        start_id: Option<NodeId>,
        end_id: Option<NodeId>,
        parser: &mut StreamingFragmentParser,
    ) {
        let _ = parser.close();
        {
            let mut dom = bindings.dom.borrow_mut();
            if let Some(start) = start_id {
                if let Ok(Some(p)) = dom.parent(start) {
                    let _ = dom.remove_child(p, start);
                }
            }
            if let Some(end) = end_id.filter(|&e| Some(e) != start_id) {
                if let Ok(Some(p)) = dom.parent(end) {
                    let _ = dom.remove_child(p, end);
                }
            }
            if let Ok(Some(p)) = dom.parent(node) {
                let _ = dom.remove_child(p, node);
            }
        }
        self.drain_dom_resources(page);
    }
}
