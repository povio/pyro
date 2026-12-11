//! `<script type="webbundle">` subresource loading (WICG Web Packages).
//!
//! Handles rule parsing, bundle fetching (`Sec-Fetch-Dest: webbundle`, `Accept: application/webbundle;v=b2`,
//! CORS mode, `Content-Type: application/webbundle` + `X-Content-Type-Options: nosniff`),
//! WebBundle v2 CBOR parsing, `load`/`error` event dispatch, and element removal.

use std::rc::Rc;

use pyro_dom::parse::DomRef;
use pyro_dom::NodeId;
use pyro_net::web_bundle::{parse_rule, parse_web_bundle, RuleError};
use url::Url;

use crate::frames::FrameKey;
use crate::loader::ResourceNode;
use crate::{Browser, FetchRequest, Resource, ResourceKind};

fn node_entry_id(node: NodeId) -> u64 {
    (u64::from(node.generation()) << 32) | u64::from(node.index())
}

impl Browser {
    /// Processes a prepared `<script type="webbundle">` element.
    pub(crate) fn add_web_bundle(
        &mut self,
        page: FrameKey,
        dom: &DomRef,
        node: NodeId,
        info: &pyro_dom::script::ScriptInfo,
        base: &str,
    ) {
        if dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let element = Rc::new(ResourceNode { dom: dom.clone(), node });
        if info.src.is_some() {
            self.web_bundle_event_task(page, element, "error");
            return;
        }
        let base_url = Url::parse(base).unwrap_or_else(|_| Url::parse("about:blank").expect("about:blank"));
        let rule = match parse_rule(&info.inline_text, &base_url) {
            Ok(rule) => rule,
            Err(RuleError::Syntax(msg)) => {
                self.web_bundle_rule_error_task(page, element, true, msg);
                return;
            }
            Err(RuleError::Type(msg)) => {
                self.web_bundle_rule_error_task(page, element, false, msg);
                return;
            }
        };
        if !dom.borrow().is_connected(node).unwrap_or(false) {
            return;
        }
        let Some(bindings) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) else {
            return;
        };
        let Some(frame) = self.doc(page).map(|d| d.main_frame.clone()) else {
            return;
        };
        let Some(loader) = self.loader_for(page) else {
            return;
        };

        let store = bindings.web_bundles_or_init();
        let entry_id = node_entry_id(node);
        let source_url = rule.source.clone();
        let credentials = rule.credentials;
        store.register(entry_id, rule);

        let loader_id = frame.loader_id.clone();
        let fallback_url = source_url.clone();
        let finish = move |b: &mut Browser, result: Result<Resource, String>| {
            if !b.doc(page).is_some_and(|d| d.main_frame.loader_id == loader_id) {
                store.finish(entry_id, Err("document navigated".into()));
                return;
            }
            let parsed = match result {
                Err(e) => Err(e),
                Ok(r) if !(200..300).contains(&r.status) => {
                    Err(format!("WebBundle fetch returned HTTP {}", r.status))
                }
                Ok(r) if r.mime != "application/webbundle" => {
                    Err(format!("WebBundle has invalid MIME type \"{}\"", r.mime))
                }
                Ok(r) if !r.nosniff => {
                    Err("WebBundle response missing X-Content-Type-Options: nosniff".into())
                }
                Ok(r) => {
                    let final_url = Url::parse(&r.url).unwrap_or_else(|_| fallback_url.clone());
                    parse_web_bundle(&r.body, &final_url)
                }
            };
            let ok = parsed.is_ok();
            store.finish(entry_id, parsed);
            let Some(bindings) = b.doc(page).and_then(|d| d.main_frame.page_dom.clone()) else {
                return;
            };
            bindings.unblock_rendering(element.node);
            pyro_webapi::input::web_bundle_event(&bindings, element.node, if ok { "load" } else { "error" });
        };

        let request = FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: false,
            render_blocking: false,
            credentials: Some(credentials),
            post: None,
            url: source_url.to_string(),
            kind: ResourceKind::WebBundle,
            page: page.page,
            referrer: frame.navigation_referrer(),
            referrer_policy: None,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin: None,
            initiator: None,
            module: None,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: None,
            initiator_url: None,
        };
        if let Some(cancel) = self.fetch_document_resource(page, &loader, request, Box::new(finish)) {
            cancel.disarm();
        }
    }

    /// Removes a `<script type="webbundle">` rule when its element is disconnected from the DOM.
    pub(crate) fn web_bundle_script_removed(&mut self, page: FrameKey, node: NodeId) {
        let Some(bindings) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) else {
            return;
        };
        if let Some(store) = bindings.web_bundles() {
            store.remove(node_entry_id(node));
        }
    }

    fn web_bundle_rule_error_task(&mut self, page: FrameKey, element: Rc<ResourceNode>, syntax: bool, message: String) {
        let loader_id = self.doc(page).map(|d| d.main_frame.loader_id.clone());
        self.scheduler().post(pyro_runtime::TaskSource::DomManipulation, move |b| {
            if b.doc(page).map(|d| d.main_frame.loader_id.clone()) != loader_id {
                return;
            }
            let Some(bindings) = b.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return };
            bindings.unblock_rendering(element.node);
            pyro_webapi::input::web_bundle_rule_error(&bindings, syntax, message);
        });
    }

    fn web_bundle_event_task(&mut self, page: FrameKey, element: Rc<ResourceNode>, name: &'static str) {
        let loader_id = self.doc(page).map(|d| d.main_frame.loader_id.clone());
        self.scheduler().post(pyro_runtime::TaskSource::DomManipulation, move |b| {
            if b.doc(page).map(|d| d.main_frame.loader_id.clone()) != loader_id {
                return;
            }
            let Some(bindings) = b.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return };
            bindings.unblock_rendering(element.node);
            pyro_webapi::input::web_bundle_event(&bindings, element.node, name);
        });
    }
}
