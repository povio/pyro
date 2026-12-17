//! Speculative preloading (HTML "speculative HTML parsing"): when the
//! parser stops at a parser-blocking script (its fetch, or the stylesheets
//! it waits for), the markup it has not reached is scanned
//! ([`pyro_dom::prescan`]) and the scripts, stylesheets, preload links and
//! images found there are requested at once, so their round trips overlap
//! the script's instead of following it. The responses are kept per
//! document, keyed by what the element's request would be (URL, kind, CORS
//! attributes); when the parser reaches the element, its fetch takes the
//! speculative one — pending (it waits for that response) or complete (the
//! response is delivered as a task) — and nothing is requested twice, with
//! or without an HTTP cache. A request no element made by the end of
//! parsing is cancelled; a navigation cancels them all with the document.
//!
//! What a scripts writes (`document.write`) goes in front of the remaining
//! input and is scanned when the parser next blocks; the scan never undoes
//! a request, so markup a write made unreachable may have been requested in
//! vain (as in other browsers). A `<base href>` in scanned markup resolves
//! the URLs after it when the document has none yet; a `<meta
//! name=referrer>` sets the policy of the requests after it (the elements'
//! own `referrerpolicy` first), a `<meta http-equiv=Content-Security-Policy>`
//! blocks the requests after it that it disallows. Nonces (CSP is not enforced) and `integrity` do not
//! change a request; `crossorigin` (CORS mode and credentials) is part of
//! the key.
//!
//! A speculative request is made when the scan finds the element, so it
//! carries the cookies of that time: a cookie a script before the element
//! sets (`document.cookie`, or a response the script fetches) is not sent
//! with it, nor is a referrer policy a script changes applied. Chrome's
//! preload scanner behaves the same (a script setting a cookie the server
//! reads for the next request of the document sees the difference).
//!
//! Each speculative fetch serves one element. The first element whose
//! request matches takes it; while it is pending, its slot leaves the map,
//! so a second element with the same URL (an image repeated in a list, a
//! stylesheet included twice) makes its own request, as without
//! speculation, and an element that drops its claim (its `src` changed, it
//! was removed) cancels that fetch without leaving anything behind for a
//! later element to wait on.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};

use pyro_dom::prescan::{Prescan, Prescanned};
use pyro_dom::NodeId;
use pyro_js::ModuleType;
use pyro_runtime::TaskSource;

use crate::frames::FrameKey;
use crate::loader::{FetchDone, ResourceCancellation, ResourceLoader};
use crate::loader::{FetchRequest, Resource, ResourceKind};
use crate::{Browser, LoaderId};

/// Unclaimed speculative fetches in flight at most. The per-origin
/// connection limit is the network client's; this bounds how far ahead of
/// the parser the document's requests queue, so a request a script makes
/// waits behind at most this many.
const MAX_IN_FLIGHT: usize = 16;
/// Speculative fetches per document at most.
const MAX_SPECULATED: usize = 1024;

#[derive(Default)]
pub(crate) struct Speculation {
    scanner: Prescan,
    /// Bytes at the back of the parser's input the scan has covered, and
    /// the parser's appended count at that time (what is new since is at
    /// the front, written by a script, or past that count at the back).
    tail_scanned: usize,
    seen_appended: usize,
    /// A scanned `<base href>`, resolved: scanned URLs after it resolve
    /// against it.
    base: Option<String>,
    /// A `<base href>` was scanned (adopted or not): the first one wins, so no later one counts.
    base_scanned: bool,
    /// The policy of the last scanned `<meta name=referrer>`: the document's, once the
    /// parser reaches it, for the requests after it.
    referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// The `content` of the scanned `<meta http-equiv=Content-Security-Policy>`s, in order: the
    /// policies the requests after them are subject to (the document has them once the parser
    /// reaches the element; the scan, like Chrome's preload scanner, applies them at once).
    meta_csp: Vec<String>,
    /// By URL (one speculative request per URL: the first found).
    entries: HashMap<String, Entry>,
    /// Requests not started yet, in document order.
    queue: VecDeque<FetchRequest>,
    /// Pending fetches an element claimed (out of `entries`): kept here so
    /// the document owns them (dropping it cancels their transport) until
    /// they complete; one its element cancelled stays (inert, at most
    /// `MAX_SPECULATED`) until the document goes.
    claimed: Vec<Rc<RefCell<Slot>>>,
    /// Started and not claimed by an element.
    in_flight: usize,
    speculated: usize,
}

/// What, besides the URL, makes two document requests interchangeable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Shape {
    url: String,
    frame: Option<String>,
    loader: Option<String>,
    kind: ResourceKind,
    cors: bool,
    credentials: pyro_net::Credentials,
    pub(crate) referrer_source: Option<url::Url>,
    pub(crate) referer: Option<String>,
    pub(crate) policy: pyro_net::ReferrerPolicy,
    module: Option<ModuleType>,
    /// The `Accept-Signature` the request sends (SRI signatures): another one is another request.
    accept_signature: Option<String>,
    ch_width: Option<u32>,
}

impl Shape {
    /// The request's URL.
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// Whether `other` matches this Early Hints preload's key (URL, destination, CORS mode,
    /// credentials — ignoring referrer/policy which may differ between 103 and the final document).
    pub(crate) fn matches_early_hints(&self, other: &Shape) -> bool {
        self.url == other.url
            && self.kind == other.kind
            && self.cors == other.cors
            && self.credentials == other.credentials
    }

    /// Whether `other` matches this preload's key (ignoring referrer, referrer source, and referrer
    /// policy, which may differ between the preload and the element consuming it).
    pub(crate) fn matches_preload(&self, other: &Shape) -> bool {
        self.url == other.url
            && self.frame == other.frame
            && self.loader == other.loader
            && self.kind == other.kind
            && self.cors == other.cors
            && self.credentials == other.credentials
            && self.module == other.module
            && self.accept_signature == other.accept_signature
            && (self.ch_width.is_none() || self.ch_width == other.ch_width)
    }

    pub(crate) fn of(browser: &Browser, request: &FetchRequest) -> Option<Shape> {
        if request.post.is_some() || request.part.is_some() {
            return None;
        }
        let chain = crate::loader::request_referrer(browser, request);
        let referer = url::Url::parse(&request.url).ok().and_then(|url| chain.header(&url));
        Some(Shape {
            url: request.url.clone(),
            frame: request.frame_id.clone(),
            loader: request.loader_id.clone(),
            kind: request.kind,
            cors: request.kind == ResourceKind::ModuleScript || request.crossorigin.is_some(),
            credentials: request.effective_credentials(),
            referer,
            referrer_source: chain.referrer,
            policy: chain.policy,
            module: request.module,
            accept_signature: request.accept_signature.clone(),
            ch_width: request.ch_width,
        })
    }
}

enum Entry {
    /// In the queue.
    Queued,
    Started(Shape, Rc<RefCell<Slot>>),
}

#[derive(Default)]
struct Slot {
    result: Option<Result<Resource, String>>,
    /// The element's completion, once its request claimed a pending fetch.
    waiter: Option<FetchDone>,
    cancel: Option<ResourceCancellation>,
    /// An element took it while pending: it is in `claimed`, not `entries`,
    /// and not counted in `in_flight`.
    claimed: bool,
}

enum Claim {
    /// Nothing speculated for it.
    Fetch,
    Done(Result<Resource, String>),
    Pending(Rc<RefCell<Slot>>),
}

impl Speculation {
    /// Parsing ended: what no element claimed is dropped (an in-flight
    /// request is cancelled); claimed fetches complete for their elements.
    pub(crate) fn end_of_parsing(&mut self) {
        self.queue.clear();
        self.entries.clear();
        self.in_flight = 0;
    }

    /// An unclaimed fetch completed or was claimed.
    fn release_in_flight(&mut self) {
        debug_assert!(self.in_flight > 0, "speculative in-flight count underflow");
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    fn add(&mut self, request: FetchRequest) {
        if self.speculated >= MAX_SPECULATED || self.entries.contains_key(&request.url) {
            return;
        }
        self.speculated += 1;
        self.entries.insert(request.url.clone(), Entry::Queued);
        self.queue.push_back(request);
    }
}

/// The document fields a speculative request copies from the element's.
struct Requester {
    page: crate::PageId,
    frame_id: String,
    loader_id: String,
    url: String,
    base_url: String,
}

impl Requester {
    fn request(
        &self,
        url: String,
        kind: ResourceKind,
        crossorigin: Option<String>,
        module: Option<ModuleType>,
    ) -> FetchRequest {
        use pyro_webapi::resource_timing::Initiator;
        // Scripts send the document URL as referrer, the others the base
        // URL (as `fetch_script`, `stylesheet_event` and `image_event` do).
        let (referrer, initiator) = match kind {
            ResourceKind::Script | ResourceKind::ModuleScript => (self.url.clone(), Initiator::Script),
            ResourceKind::Image => (self.base_url.clone(), Initiator::Img),
            _ => (self.base_url.clone(), Initiator::Link),
        };
        FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url,
            kind,
            page: self.page,
            referrer: Some(referrer),
            referrer_policy: None,
            frame_id: Some(self.frame_id.clone()),
            loader_id: Some(self.loader_id.clone()),
            crossorigin,
            initiator: Some(initiator),
            module,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: None,
            initiator_url: None,
        }
    }
}

impl Browser {
    /// The parser stopped at a blocking script: scans the input it has not
    /// reached for the document's next requests and starts them.
    pub(crate) fn speculate_ahead(&mut self, page: FrameKey) {
        let (requests, meta_csp) = {
            let Some(mut load) = self.load_mut(page) else { return };
            let load = &mut *load;
            let spec = &mut load.speculation;
            if spec.scanner.stopped() || spec.speculated >= MAX_SPECULATED {
                return;
            }
            let Some(parser) = load.parser.as_mut() else { return };
            if parser.in_insertion_point() {
                return;
            }
            let appended = parser.appended_input();
            let back_new = appended.saturating_sub(spec.seen_appended);
            // What remains of the input the last scan covered: at most what
            // it was, and at most what was behind each write since (the
            // parser consumes written input before it).
            let mut scanned_left = spec.tail_scanned;
            if let Some(mark) = parser.take_written_low_mark() {
                let behind = (mark + spec.seen_appended as isize).max(0) as usize;
                scanned_left = scanned_left.min(behind);
            }
            let seen = &mut spec.seen_appended;
            let parser = &*parser;
            let texts = parser.unconsumed_input(|total, chunks| {
                *seen = appended;
                // Front to back: [written since][scanned][appended since].
                let old = total.saturating_sub(back_new);
                let front_new = old.saturating_sub(scanned_left);
                (copy_range(chunks, 0, front_new), copy_range(chunks, old, total), total)
            });
            let Some((front, back, total)) = texts else { return };
            spec.tail_scanned = total;
            if front.is_empty() && back.is_empty() {
                return;
            }
            let mut items = Vec::new();
            for text in [front, back] {
                if !text.is_empty() {
                    spec.scanner.scan(&text, |item| items.push(item));
                }
            }
            if items.is_empty() {
                return;
            }
            let (fallback, document_base, document_url) = {
                let dom = load.dom.borrow();
                let doc = parser.document();
                (
                    dom.document_fallback_base_url(doc).unwrap_or_default().to_owned(),
                    dom.document_base_url(doc).unwrap_or_default().to_owned(),
                    dom.document_url_parsed(doc).ok().flatten().cloned(),
                )
            };
            // The base URL, parsed once: the document's (its first <base
            // href>, else the fallback) or the one a scanned <base> set.
            let mut base = url::Url::parse(spec.base.as_deref().unwrap_or(&document_base)).ok();
            let mut resolved = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Prescanned::Base { href } => {
                        // The document's first <base href> wins, whether the base-uri check let it
                        // stand or not (a refused one is in the DOM already and leaves the fallback).
                        let (document_has_base, document_policies) = if spec.base_scanned || document_base != fallback {
                            (true, Vec::new())
                        } else {
                            let dom = load.dom.borrow();
                            let doc = parser.document();
                            (dom.has_base_href(doc), dom.csp_policies(doc).to_vec())
                        };
                        if !spec.base_scanned && !document_has_base && document_base == fallback {
                            spec.base_scanned = true;
                            let judged = judge_scanned_base(
                                document_url.as_ref(),
                                &fallback,
                                &href,
                                &document_policies,
                                &spec.meta_csp,
                            );
                            if let ScannedBase::Adopted(new_base) = judged {
                                spec.base = Some(new_base.to_string());
                                base = Some(new_base);
                            }
                        }
                    }
                    Prescanned::ContentSecurityPolicy(content) => {
                        if spec.meta_csp.len() < 16 {
                            spec.meta_csp.push(content);
                        }
                    }
                    // Chrome's preload scanner honours the Accept-CH / Delegate-CH metas too: the document
                    // has them now, for the requests started below (the parser inserts the element later).
                    Prescanned::ClientHints { delegate, content } => {
                        load.dom.borrow_mut().add_client_hint_meta(parser.document(), delegate, &content);
                    }
                    Prescanned::ReferrerPolicy(content) => {
                        // An invalid value leaves the policy as it was.
                        if let Some(policy) = pyro_net::ReferrerPolicy::from_meta(&content) {
                            spec.referrer_policy = Some(policy);
                        }
                    }
                    item => {
                        let href = match &item {
                            Prescanned::Script { src, .. }
                            | Prescanned::Image { src, .. }
                            | Prescanned::VideoPoster { src } => src.trim(),
                            Prescanned::Stylesheet { href, .. }
                            | Prescanned::Preload { href, .. }
                            | Prescanned::SvgImage { href, .. } => href.trim(),
                            _ => unreachable!("handled above"),
                        };
                        if let Some(url) = base.as_ref().and_then(|b| b.join(href).ok()) {
                            resolved.push((url, item, spec.referrer_policy, spec.meta_csp.len()));
                        }
                    }
                }
            }
            (resolved, spec.meta_csp.clone())
        };
        if requests.is_empty() {
            return;
        }
        let Some(requester) = self.requester(page) else { return };
        let document_url = url::Url::parse(&requester.url).ok();
        let mut csp_list: Option<pyro_net::csp::PolicyList> = None;
        let mut csp_applied = 0usize;
        let requests = requests
            .into_iter()
            .filter_map(|(parsed, item, document_policy, meta_policies)| {
                let mut parsed = Some(parsed);
                let url = if meta_policies > 0 {
                    parsed.as_ref().unwrap().as_str().to_owned()
                } else {
                    String::from(parsed.take().unwrap())
                };
                // The request carries its element's `referrerpolicy`, else the policy a scanned
                // <meta name=referrer> gave the document (the element's own request reads it
                // from the document once the parser has reached the <meta>).
                let with_policy = |mut request: FetchRequest, own: Option<String>| {
                    request.referrer_policy = pyro_net::ReferrerPolicy::from_attribute(own.as_deref()).or(document_policy);
                    Some(request)
                };
                let request = match item {
                    Prescanned::Script { module: true, crossorigin, referrer_policy, .. } => with_policy(
                        requester.request(url, ResourceKind::ModuleScript, crossorigin, Some(ModuleType::JavaScript)),
                        referrer_policy,
                    ),
                    Prescanned::Script { crossorigin, referrer_policy, .. } => {
                        with_policy(requester.request(url, ResourceKind::Script, crossorigin, None), referrer_policy)
                    }
                    Prescanned::Stylesheet { crossorigin, referrer_policy, .. } => {
                        with_policy(requester.request(url, ResourceKind::Stylesheet, crossorigin, None), referrer_policy)
                    }
                    Prescanned::Preload { as_, type_, crossorigin, referrer_policy, .. } => {
                        // As `preload_event` maps `as` and `type`: no destination (or a type it
                        // does not handle) is no fetch.
                        let kind = crate::preload::preload_destination(as_.as_deref())
                            .filter(|&kind| crate::preload::preload_type_supported(kind, type_.as_deref()))?;
                        with_policy(requester.request(url, kind, crossorigin, None), referrer_policy)
                    }
                    Prescanned::Image { .. } if url.starts_with("blob:") => None,
                    Prescanned::Image { referrer_policy, imageset, .. } => {
                        let mut request = requester.request(url, ResourceKind::Image, None, None);
                        if imageset {
                            request.initiator = Some(pyro_webapi::resource_timing::Initiator::Imageset);
                        }
                        with_policy(request, referrer_policy)
                    }
                    // `<video poster>` is fetched by layout after parsing, so speculating it ahead
                    // either duplicates its Resource Timing entry or records `loadTime` before
                    // script measurement.
                    Prescanned::VideoPoster { .. } => None,
                    // As `svg_image_event` fetches it (for its `load` and `error` events): an
                    // object-kind request whose CORS mode is its `crossorigin` attribute's.
                    Prescanned::SvgImage { .. } if url.starts_with("blob:") || url.starts_with("about:") => None,
                    Prescanned::SvgImage { crossorigin, .. } => {
                        let crossorigin = crossorigin.map(|value| {
                            if value.eq_ignore_ascii_case("use-credentials") { value } else { "anonymous".to_owned() }
                        });
                        let mut request = requester.request(url, ResourceKind::SvgImage, crossorigin, None);
                        request.initiator = Some(pyro_webapi::resource_timing::Initiator::Image);
                        with_policy(request, None)
                    }
                    Prescanned::Base { .. }
                    | Prescanned::ReferrerPolicy(_)
                    | Prescanned::ContentSecurityPolicy(_)
                    | Prescanned::ClientHints { .. } => None,
                }?;
                // The <meta> policies scanned before the element: a request they block is the
                // element's (its own check reports the violation once the parser gets there).
                if meta_policies > 0 {
                    let target = meta_policies.min(meta_csp.len());
                    let list = csp_list.get_or_insert_with(|| pyro_net::csp::PolicyList::new(document_url.as_ref()));
                    while csp_applied < target {
                        list.add_meta(&meta_csp[csp_applied]);
                        csp_applied += 1;
                    }
                    let dest = crate::loader::csp_dest(&request)?;
                    let mut csp_req = pyro_net::csp::CspRequest::new(parsed.take().unwrap(), dest);
                    csp_req.initiator = pyro_net::csp::ScriptInitiator::Element {
                        nonce: String::new(),
                        parser_inserted: request.kind != ResourceKind::ModuleScript,
                    };
                    if list.pre_request(&csp_req).blocked {
                        return None;
                    }
                }
                Some(request)
            })
            .collect();
        self.speculate(page, requests);
    }

    /// A parser-blocking external script waits for stylesheets before it
    /// is prepared: its fetch starts now, as the element's will take it.
    pub(crate) fn speculate_script(&mut self, page: FrameKey, node: NodeId) {
        let Some(requester) = self.requester(page) else { return };
        let request = {
            let Some(load) = self.doc(page).and_then(|p| p.filter_map(|p| p.load.as_ref())) else { return };
            let dom = load.dom.borrow();
            let Ok(info) = dom.script_info(node) else { return };
            // As `prepare_script` classifies it: only a classic script that
            // is not `nomodule` is fetched.
            if info.kind != pyro_dom::script::ScriptKind::Classic || info.nomodule || info.already_started {
                return;
            }
            let Some(src) = info.src.as_deref() else { return };
            let base = crate::loader::node_base_url(&dom, node).unwrap_or_else(|| requester.base_url.clone());
            let Some(url) = crate::loader::resolve_url(&base, src) else { return };
            let mut request = requester.request(url, ResourceKind::Script, info.crossorigin.clone(), None);
            request.parser_priority = true;
            // As the element's own request will be sent (it takes this one).
            request.referrer_policy = pyro_net::ReferrerPolicy::from_attribute(info.referrerpolicy.as_deref());
            request
        };
        self.speculate(page, vec![request]);
    }

    fn requester(&self, page: FrameKey) -> Option<Requester> {
        let state = self.doc(page)?;
        let frame = &state.main_frame;
        Some(Requester {
            page: page.page,
            frame_id: frame.id.0.clone(),
            loader_id: frame.loader_id.0.clone(),
            url: frame.url.clone(),
            base_url: frame.base_url.clone(),
        })
    }

    fn speculate(&mut self, page: FrameKey, requests: Vec<FetchRequest>) {
        if requests.is_empty() {
            return;
        }
        // A URL a preload fetched (or fetches) is the element's to take ([`Browser::claim_preload`]):
        // a speculative request of it would be a second one.
        let requests: Vec<FetchRequest> = {
            let Some(doc) = self.doc(page) else { return };
            requests.into_iter().filter(|request| !doc.preloads.holds(&request.url)).collect()
        };
        if requests.is_empty() {
            return;
        }
        // CSP: a request whose destination a policy of the document governs is not speculated.
        // The scanner knows neither the element's nonce nor where a redirect goes, and a
        // speculative result an element claims would skip the element's own check and its
        // violations (or block what the element's nonce allows). Its element fetches it, checked.
        let list = self
            .doc(page)
            .and_then(|p| p.main_frame.page_dom.clone())
            .and_then(|bindings| pyro_webapi::csp::policy_list(&bindings));
        let requests: Vec<FetchRequest> = match list {
            None => requests,
            // A `Connection-Allowlist` governs every request: its element's own check decides.
            Some(list) if list.has_allowlist() => return,
            Some(list) => requests
                .into_iter()
                .filter(|request| {
                    let Some(dest) = crate::loader::csp_dest(request) else { return true };
                    let Some(effective) = pyro_net::csp::effective_directive(dest) else { return true };
                    !list.policies.iter().any(|policy| policy.directive_for(effective).is_some())
                })
                .collect(),
        };
        if requests.is_empty() {
            return;
        }
        {
            let Some(mut load) = self.load_mut(page) else { return };
            for request in requests {
                load.speculation.add(request);
            }
        }
        self.pump_speculation(page);
    }

    /// Whether `page` still loads the document `loader_id` names.
    fn loading(&self, page: FrameKey, loader_id: Option<&LoaderId>) -> bool {
        self.doc(page).is_some_and(|d| d.load.as_ref().map(|l| &l.loader_id) == loader_id)
    }

    /// Starts queued speculative fetches up to the in-flight limit.
    fn pump_speculation(&mut self, page: FrameKey) {
        let Some(loader) = self.loader_for(page) else { return };
        let loader_id = self.current_loader(page);
        loop {
            let request = {
                let Some(mut load) = self.load_mut(page) else { return };
                let spec = &mut load.speculation;
                if spec.in_flight >= MAX_IN_FLIGHT {
                    return;
                }
                let Some(request) = spec.queue.pop_front() else { return };
                request
            };
            let shape = Shape::of(self, &request).expect("no body, no part");
            let slot = {
                let Some(mut load) = self.load_mut(page) else { return };
                let spec = &mut load.speculation;
                match spec.entries.get_mut(&request.url) {
                    Some(entry @ Entry::Queued) => {
                        let slot = Rc::new(RefCell::new(Slot::default()));
                        *entry = Entry::Started(shape, slot.clone());
                        spec.in_flight += 1;
                        slot
                    }
                    // Claimed before it started: the element fetches it.
                    _ => continue,
                }
            };
            let weak = Rc::downgrade(&slot);
            let loader_id = loader_id.clone();
            let url = request.url.clone();
            let cancel = loader.fetch_cancellable(
                self,
                request,
                Box::new(move |b, result| b.speculation_done(page, loader_id, url, weak, result)),
            );
            slot.borrow_mut().cancel = cancel;
        }
    }

    fn speculation_done(
        &mut self,
        page: FrameKey,
        loader_id: Option<LoaderId>,
        url: String,
        slot: Weak<RefCell<Slot>>,
        result: Result<Resource, String>,
    ) {
        // Gone with its document.
        let Some(slot) = slot.upgrade() else { return };
        let (claimed, waiter) = {
            let mut s = slot.borrow_mut();
            if let Some(cancel) = s.cancel.take() {
                cancel.disarm();
            }
            (s.claimed, s.waiter.take())
        };
        if self.loading(page, loader_id.as_ref()) {
            if let Some(mut load) = self.load_mut(page) {
                let spec = &mut load.speculation;
                if claimed {
                    spec.claimed.retain(|s| !Rc::ptr_eq(s, &slot));
                } else if matches!(spec.entries.get(&url), Some(Entry::Started(_, s)) if Rc::ptr_eq(s, &slot)) {
                    // Still unclaimed in the map (parsing has not ended).
                    spec.release_in_flight();
                }
            }
        }
        match (claimed, waiter) {
            (true, Some(waiter)) => waiter(self, result),
            // The claimant cancelled; the response is dropped.
            (true, None) => {}
            (false, _) => slot.borrow_mut().result = Some(result),
        }
        if !claimed {
            self.pump_speculation(page);
        }
    }

    fn claim_speculated(&mut self, page: FrameKey, request: &FetchRequest) -> Claim {
        let shape = Shape::of(self, request);
        let Some(mut load) = self.load_mut(page) else { return Claim::Fetch };
        let spec = &mut load.speculation;
        if spec.entries.is_empty() {
            return Claim::Fetch;
        }
        match spec.entries.get(&request.url) {
            None => Claim::Fetch,
            Some(Entry::Queued) => {
                // Not started: the element's own fetch goes (the queue skips it).
                spec.entries.remove(&request.url);
                Claim::Fetch
            }
            // Another shape of request for the URL: its own fetch.
            Some(Entry::Started(dispatched, _)) if Some(dispatched) != shape.as_ref() => Claim::Fetch,
            Some(Entry::Started(_, slot)) => {
                let slot = slot.clone();
                let result = slot.borrow_mut().result.take();
                match result {
                    Some(result) => {
                        spec.entries.remove(&request.url);
                        Claim::Done(result)
                    }
                    None => {
                        // Out of the map: a later request for the URL
                        // fetches on its own.
                        spec.entries.remove(&request.url);
                        slot.borrow_mut().claimed = true;
                        spec.claimed.push(slot.clone());
                        spec.release_in_flight();
                        Claim::Pending(slot)
                    }
                }
            }
        }
    }

    /// Fetches a resource of `page`'s document through `loader`, as
    /// `loader.fetch_cancellable` would, taking the speculative fetch of the
    /// same request first. `done` runs as a later task either way; dropping
    /// the returned handle cancels transport.
    pub(crate) fn fetch_document_resource(
        &mut self,
        page: FrameKey,
        loader: &Rc<dyn ResourceLoader>,
        request: FetchRequest,
        done: FetchDone,
    ) -> Option<ResourceCancellation> {
        self.fetch_document_resource_with(page, loader, request, done, true)
    }

    /// [`Self::fetch_document_resource`]; `consume`: the request may take a preload's response
    /// ([`Browser::claim_preload`]; a preload's own fetch must not).
    pub(crate) fn fetch_document_resource_with(
        &mut self,
        page: FrameKey,
        loader: &Rc<dyn ResourceLoader>,
        request: FetchRequest,
        done: FetchDone,
        consume: bool,
    ) -> Option<ResourceCancellation> {
        // A prefetch never takes a speculative fetch (the prescanner never starts one).
        if matches!(request.kind, ResourceKind::Prefetch | ResourceKind::Dictionary | ResourceKind::SpeculationRules) {
            return loader.fetch_cancellable(self, request, done);
        }
        // A preload of the same shape answers it first (HTML "consume a preloaded resource").
        let done = if consume {
            match self.claim_preload(page, &request, done) {
                Ok(cancel) => {
                    if request.render_blocking {
                        if let Some(d) = self.doc(page) {
                            if let Some(bindings) = d.main_frame.page_dom.as_ref() {
                                bindings.mark_resource_render_blocking(&request.url);
                            }
                        }
                    }
                    return cancel;
                }
                Err(done) => done,
            }
        } else {
            done
        };
        match self.claim_speculated(page, &request) {
            Claim::Fetch => loader.fetch_cancellable(self, request, done),
            Claim::Done(result) => {
                if request.render_blocking {
                    if let Some(d) = self.doc(page) {
                        if let Some(bindings) = d.main_frame.page_dom.as_ref() {
                            bindings.mark_resource_render_blocking(&request.url);
                        }
                    }
                }
                self.scheduler().post(TaskSource::Networking, move |b| done(b, result));
                None
            }
            Claim::Pending(slot) => {
                if request.render_blocking {
                    if let Some(d) = self.doc(page) {
                        if let Some(bindings) = d.main_frame.page_dom.as_ref() {
                            bindings.mark_resource_render_blocking(&request.url);
                        }
                    }
                }
                slot.borrow_mut().waiter = Some(done);
                self.pump_speculation(page);
                let weak = Rc::downgrade(&slot);
                // Dropping the handle cancels the transport (the slot stays in
                // `claimed`, unreachable by URL, until the document goes).
                Some(ResourceCancellation::new(move || {
                    if let Some(slot) = weak.upgrade() {
                        let cancel = {
                            let mut s = slot.borrow_mut();
                            s.waiter = None;
                            s.cancel.take()
                        };
                        drop(cancel);
                    }
                }))
            }
        }
    }
}

/// What the scan makes of a `<base href>` it found.
#[derive(Debug, PartialEq)]
enum ScannedBase {
    /// No URL the document would take (it does not parse, or is `data:` / `javascript:`).
    Ignored,
    /// CSP3 6.3.2 "does a base-uri check pass" failed against the document's policies and the
    /// `<meta>` ones scanned so far: the document ignores this `<base>`, and so does the scan, or
    /// the speculative requests after it would go where `base-uri` forbids (a credentialed GET
    /// with the page's relative URL, secrets included).
    Refused,
    /// The base URL the requests after it resolve against.
    Adopted(url::Url),
}

/// Judges a scanned `<base href=href>` of a document at `document_url` whose fallback base URL is
/// `fallback`, under its `document_policies` (header and inserted `<meta>`) and the `scanned_meta`
/// policies the scan has seen ahead of the parser. A report-only policy never refuses.
fn judge_scanned_base(
    document_url: Option<&url::Url>,
    fallback: &str,
    href: &str,
    document_policies: &[pyro_dom::CspPolicy],
    scanned_meta: &[String],
) -> ScannedBase {
    use pyro_net::csp::{Disposition, PolicySource};
    let Some(new_base) = url::Url::parse(fallback)
        .ok()
        .and_then(|f| f.join(href).ok())
        .filter(|u| !matches!(u.scheme(), "data" | "javascript"))
    else {
        return ScannedBase::Ignored;
    };
    let mut list = pyro_net::csp::PolicyList::new(document_url);
    for policy in document_policies {
        let source = if policy.meta { PolicySource::Meta } else { PolicySource::Header };
        let disposition = if policy.report_only { Disposition::Report } else { Disposition::Enforce };
        list.add(&policy.text, source, disposition);
    }
    for content in scanned_meta {
        list.add_meta(content);
    }
    if list.base_uri_check(&new_base).blocked {
        ScannedBase::Refused
    } else {
        ScannedBase::Adopted(new_base)
    }
}

/// Bytes `from..to` of the concatenated chunks.
fn copy_range(chunks: &[&str], from: usize, to: usize) -> String {
    let mut out = String::with_capacity(to.saturating_sub(from));
    let mut offset = 0;
    for text in chunks {
        let (start, end) = (offset, offset + text.len());
        offset = end;
        if end <= from {
            continue;
        }
        if start >= to {
            break;
        }
        let lo = from.saturating_sub(start);
        let hi = (to - start).min(text.len());
        if let Some(part) = text.get(lo..hi) {
            out.push_str(part);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyro_dom::CspPolicy;

    fn header(text: &str) -> CspPolicy {
        CspPolicy { text: text.into(), report_only: false, meta: false }
    }

    fn judge(policies: &[CspPolicy], meta: &[&str], href: &str) -> ScannedBase {
        let page = url::Url::parse("https://a.test/dir/page.html").unwrap();
        let meta: Vec<String> = meta.iter().map(|m| (*m).to_owned()).collect();
        judge_scanned_base(Some(&page), "https://a.test/dir/page.html", href, policies, &meta)
    }

    #[test]
    fn a_scanned_base_is_adopted_without_a_base_uri_policy() {
        let adopted = judge(&[header("img-src *")], &[], "//b.test/x/");
        assert_eq!(adopted, ScannedBase::Adopted(url::Url::parse("https://b.test/x/").unwrap()));
        assert_eq!(judge(&[], &[], "sub/"), ScannedBase::Adopted(url::Url::parse("https://a.test/dir/sub/").unwrap()));
    }

    #[test]
    fn a_scanned_base_that_base_uri_refuses_is_not_adopted() {
        // Header policy: the foreign base is refused, a same-origin one stands.
        assert_eq!(judge(&[header("base-uri 'self'")], &[], "//b.test/"), ScannedBase::Refused);
        assert!(matches!(judge(&[header("base-uri 'self'")], &[], "/ok/"), ScannedBase::Adopted(_)));
        // A `<meta>` the scan found ahead of the parser counts, as the document's inserted one.
        assert_eq!(judge(&[], &["base-uri 'none'"], "ok/"), ScannedBase::Refused);
        let inserted = CspPolicy { text: "base-uri 'none'".into(), report_only: false, meta: true };
        assert_eq!(judge(&[inserted], &[], "ok/"), ScannedBase::Refused);
        // Report-only reports (at the element) and lets it stand.
        let report_only = CspPolicy { text: "base-uri 'none'".into(), report_only: true, meta: false };
        assert!(matches!(judge(&[report_only], &[], "ok/"), ScannedBase::Adopted(_)));
    }

    #[test]
    fn a_refused_scanned_base_leaves_later_urls_on_the_document() {
        // What `speculate_ahead` does with the verdict: only an adopted base changes the base
        // URL the scanned `<img src=px?token>` resolves against.
        let mut base = url::Url::parse("https://a.test/dir/page.html").unwrap();
        if let ScannedBase::Adopted(new_base) = judge(&[header("base-uri 'self'")], &[], "//evil.test/") {
            base = new_base;
        }
        assert_eq!(base.join("px?token=SECRET").unwrap().as_str(), "https://a.test/dir/px?token=SECRET");
    }

    #[test]
    fn data_and_unparsable_bases_are_ignored() {
        assert_eq!(judge(&[], &[], "data:text/html,x"), ScannedBase::Ignored);
        assert_eq!(judge(&[], &[], "javascript:void(0)"), ScannedBase::Ignored);
    }
}
