//! Speculation-rules prerender (WICG nav-speculation "prerender", HTML "prerendering browsing
//! contexts"): the driver that turns a document's `prerender` rules into hidden pages, and the
//! activation that makes one of them the tab the initiator's navigation was in.
//!
//! # The driver
//! `Browser::speculation_changed` calls [`Browser::prerender_rules_changed`] for a TOP-LEVEL
//! document next to the prefetch driver. The work is one task per document (coalesced: several
//! rule sets inserted in one task are looked at together), which reads the same candidate sources
//! as prefetch (the `immediate` list candidates and the document rules' active ones) of the
//! `prerender` action and starts one prerender per URL. A candidate is NOT prerendered when
//! - the initiator or the URL is not potentially trustworthy, the URL has credentials, or the URL
//!   only adds a fragment to the document's;
//! - the URL is not SAME-ORIGIN with the initiator (a same-site cross-origin prerender needs the
//!   response header `Supports-Loading-Mode: credentialed-prerender`, which is not implemented, and
//!   a cross-site one would run a page with the user's cookies the initiator may not see);
//! - something that acts on the page's requests is on (interception, offline, overrides:
//!   [`Browser::prefetch_bypassed`], checked at both ends), or the document already has
//!   [`MAX_PER_DOCUMENT`] prerenders (Chrome: 10 for the immediate rules) or made this URL before.
//!
//! # The page
//! A prerender is a [`Page`](crate::Page) of its own (`Page::prerender` is set) in the
//! initiator's context and browsing context group, NEVER announced to the embedder: its events are
//! dropped (the page's reported id is [`SILENT_PAGE`]), so CDP clients, `Target.*` and
//! load watchers do not see it. Its navigation is an ordinary document load whose requests (the
//! document's, its frames' and every subresource's) say `Sec-Purpose: prefetch;prerender` (the
//! first document request also `Sec-Speculation-Tags`), with the initiator document's URL as
//! referrer under the rule's `referrer_policy` (else the document's). Its documents have
//! `document.prerendering` true, are hidden, have no focus and report `activationStart` 0.
//!
//! # Discarded, never activated
//! The prerender is disposed (no `pagehide`: it was never shown) when its response is not a 2xx
//! other than 204/205, is a download or not a document, has another origin than the initiator
//! (a redirect left it), or `Clear-Site-Data` named the cache for its origin since it started; when
//! the initiator document goes away or no rule asks for its URL any more; after five minutes; and
//! when its page is closed (`dispose_page`).
//!
//! # Activation
//! A top-level navigation (a script, a link or a GET form) of the initiator's tab, or of a
//! popup the initiator's `window.open` made (rule `target_hint: "_blank"`), that is not a reload
//! or a traversal, was started by the initiator document (its URL is the navigation's referrer,
//! under the prerender's referrer policy), and is to the prerendered URL (or one its
//! `No-Vary-Search` makes equivalent) finds a prerender whose document has committed
//! ([`Browser::claim_prerender`]) and, instead of fetching, activates it
//! ([`Browser::activate_prerender`]): the tab's old documents unload (`pageswap`, `pagehide`,
//! `unload`), the tab's state (init scripts, bindings, popup ticket, overrides, viewport) and its
//! session history (the entries up to the current one, then one for the
//! activated document at the navigation's URL, a push or a replace) move to the prerendered
//! page, the old page is disposed, and `prerenderingchange` fires at every document of the
//! prerendered tree (`pyro_webapi::lifecycle::activate_prerender`), after which the calls the
//! documents' APIs delayed while prerendering run.
//!
//! # Page ids
//! Every closure and task of the prerendered documents names the id `P` the page was made with,
//! and the embedder knows the tab as `E`. Rewriting those captured ids is out of the question,
//! so `P` keeps its documents and the tab's id becomes an ALIAS of it: `Browser::aliases` maps
//! `E` to `P` (consulted by `page_index` only when `E` is not a page: a browser that never
//! activated a prerender has none), and the events `P` emits reach the embedder as `E`
//! (`reported_page`). A second activation in the same tab moves both names on to the new page.
//! `Browser::canonical_key` turns a frame key naming `E` into `P`'s.
//!
//! # Idle
//! Nothing here runs for a page without prerender rules: the driver reads two candidate lists
//! when rule sets change (as prefetch does) and posts a task only when some candidate asks for
//! `prerender` or a prerender of the document exists; `sweep_prerenders` returns at once when
//! there is no entry; `page_index` looks at the aliases only on a miss when there are some.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pyro_net::nvs::NoVarySearch;
use pyro_net::ReferrerPolicy;
use url::Url;

use crate::frames::FrameKey;
use crate::prefetch::without_fragment;
use crate::speculation_rules::{Action, Candidate, Eagerness, RuleSetId, SpeculationChange, TargetHint};
use crate::speculation_tags::tag_header;
use crate::{Browser, ContextId, HistoryHandling, JsError, LoaderId, NavigateOpts, NavigationReason, PageEvent, PageId, Resource};

/// How long a prerender may wait for its navigation.
const TTL: Duration = Duration::from_secs(300);
/// The most prerenders one document keeps (Chrome: 10 for the `immediate` rules).
pub(crate) const MAX_PER_DOCUMENT: usize = 10;
/// The most prerenders a browser keeps alive at once, whatever documents ask.
const MAX_LIVE: usize = 10;

/// The id of a page the embedder must not hear from: a prerender that has not been activated.
pub(crate) const SILENT_PAGE: PageId = PageId(u32::MAX);

/// What a prerender's page carries while it is one (`Page::prerender`).
pub(crate) struct PrerenderTag {
    /// The cache entry.
    #[allow(dead_code)]
    pub id: u64,
    /// The `Sec-Speculation-Tags` value, which the first document request takes.
    tags: RefCell<Option<String>>,
    /// The initiator's origin: the only one this prerender's documents may navigate to or be
    /// redirected to before activation (a hidden page must not send credentialed requests
    /// anywhere else).
    origin: url::Origin,
    /// The initiator's CSP / Connection-Allowlist guard of the first document request (it checks
    /// the redirect hops too) with the document that reports its violations.
    guard: RefCell<Option<(Rc<pyro_webapi::PageDom>, Arc<pyro_net::csp::RequestCsp>)>>,
    /// Whether this prerender was started with `prerender_until_script` and still pauses JS.
    pub(crate) until_script: std::cell::Cell<bool>,
}

/// What the embedder had set on the tab when the prerender started: a prerender is activated
/// only while the tab still has exactly this (init scripts, bindings, script and CSP switches), as
/// a document that already ran cannot have had what was set after.
#[derive(Clone, PartialEq, Eq)]
struct TabFingerprint {
    init_scripts: Vec<String>,
    bindings: Vec<(String, Option<String>)>,
    script_disabled: bool,
    bypass_csp: bool,
    max_touch_points: u32,
    bypass_service_worker: bool,
}

impl TabFingerprint {
    fn of(page: &crate::Page) -> Self {
        TabFingerprint {
            init_scripts: page.init_scripts.iter().map(|s| format!("{}:{:?}:{}", s.id, s.world, s.source.len())).collect(),
            bindings: page.bindings.iter().map(|b| (b.name.clone(), b.world.clone())).collect(),
            script_disabled: page.script_execution_disabled,
            bypass_csp: page.bypass_csp,
            max_touch_points: page.max_touch_points,
            bypass_service_worker: page.bypass_service_worker,
        }
    }
}

/// Whether an activation may start the outbound cross-document view transition of the document it
/// leaves (css-view-transitions-2 "navigate" steps): the prerender's redirect chain is proven to
/// have stayed at its origin and in the browsing context group (`chain_proven`:
/// `view_transition_chain_allowed`, which refuses an empty chain, a hop at another origin and a
/// group switch), and the navigation is a document's own (HTML: not "browser UI"): the address bar,
/// an automation client's `Page.navigate` and a history traversal start none. The activated
/// document must also be of the same non-opaque origin and Document-Isolation-Policy
/// (`lends_old_state`, checked where the state is handed over).
fn view_transition_capture_allowed(chain_proven: bool, opts: &NavigateOpts) -> bool {
    chain_proven
        && opts.cdp_request_id.is_none()
        && !matches!(opts.reason, NavigationReason::AddressBar | NavigationReason::History)
}

/// Whether the tab `old` shares its browsing context group with another window: it was opened by
/// one that kept its opener (`window.open`, a link with a target) or has opened one, or a window
/// holds a DOM handle to it. A `noopener` popup (it only has a creator on record, no ticket) has
/// no such relation: nothing holds a WindowProxy into it.
fn has_related_windows(browser: &Browser, old: &crate::Page) -> bool {
    old.frames.popup.borrow().is_some()
        || old.frames.opener.borrow().is_some()
        || old.popup.is_some()
        || old.frames.dom_peers.borrow().iter().any(|w| w.strong_count() > 0)
        // The opener side exactly (what `sever_openees` scans for): a popup that was adopted without
        // being made ahead has no DOM peer link, but its `opener` names this tab's host.
        || browser.pages.iter().any(|other| {
            other.frames.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade).is_some_and(|host| Rc::ptr_eq(&host, &old.frames))
        })
}

/// Whether every cookie of the `Cookie` header `before` (the one a navigation to the URL would send
/// when the prerender's request went out) is still in `after` (when its response arrived): a cookie
/// that went away or changed in between (a logout, `Clear-Site-Data: "cookies"`) means the page was
/// made for a session that is no more. Cookies only added are the response's own `Set-Cookie`s
/// (or another tab's login, which the response header alone cannot tell apart).
fn cookies_survive(before: &Option<String>, after: &Option<String>) -> bool {
    let after: HashSet<&str> = after.as_deref().unwrap_or("").split("; ").collect();
    before.as_deref().unwrap_or("").split("; ").filter(|c| !c.is_empty()).all(|c| after.contains(c))
}

/// Whether navigation `opts` was started by the document `initiator_document` (`PageDom::id`),
/// whose origin is now `initiator_origin`: it names both, and they are that document's. A navigation
/// that names no document or no origin (a frame's `src`, the embedder's, a traversal) was not
/// started by it.
fn names_initiator_document(opts: &NavigateOpts, initiator_document: u64, initiator_origin: Option<&str>) -> bool {
    opts.initiator_origin.is_some()
        && opts.initiator_document == Some(initiator_document)
        && opts.initiator_origin.as_deref() == initiator_origin
}

impl PrerenderTag {
    /// The initiator's origin, serialized.
    pub(crate) fn origin_text(&self) -> String {
        self.origin.ascii_serialization()
    }

    /// The first document request's guard (once).
    pub(crate) fn take_guard(&self) -> Option<(Rc<pyro_webapi::PageDom>, Arc<pyro_net::csp::RequestCsp>)> {
        self.guard.borrow_mut().take()
    }

    /// The tags header of the prerender's first document request (once).
    pub(crate) fn take_tags(&self) -> Option<String> {
        self.tags.borrow_mut().take()
    }

    pub(crate) fn is_until_script(&self) -> bool {
        self.until_script.get()
    }
}

/// A prerender in flight or ready.
struct Entry {
    id: u64,
    context: ContextId,
    /// The initiator's page (as it was named when the prerender started: resolve it with
    /// `Browser::page`), its document's loader and URL without fragment.
    initiator: PageId,
    initiator_loader: String,
    initiator_url: Url,
    /// `PageDom::id` of the initiator's document: the only document whose navigation may claim this
    /// entry (its origin alone is shared by every document of the site's origin at the same URL).
    initiator_document: u64,
    /// The prerender's page.
    page: PageId,
    /// The requested URL without fragment.
    url: Url,
    /// The variance an activating URL is matched under: the rule's hint until the response says.
    nvs: NoVarySearch,
    /// The policy the prerender's request was sent with (an activating navigation may have another:
    /// Chrome activates anyway, and the activated document keeps the referrer it was given).
    #[allow(dead_code)]
    referrer_policy: ReferrerPolicy,
    #[allow(dead_code)]
    target_hint: Option<TargetHint>,
    #[allow(dead_code)]
    set: RuleSetId,
    started: Instant,
    /// The `Cookie` header a navigation to `url` would send, as it was when the response arrived:
    /// a difference at activation (a logout, a login, `Clear-Site-Data: "cookies"`) discards.
    cookies: Option<String>,
    tab: TabFingerprint,
    /// The COOP of each response of the prerender's redirect chain.
    coop: Vec<crate::loader::CoopResponse>,
    /// The prerender's page asked to navigate away (or to another origin) and its discard is queued
    /// (`prerender_discard_later`): the entry may not be claimed in the meantime.
    doomed: bool,
    /// Optional `On-Prefetch-Activation` beacon `(url, origin)` sent on direct prerender activation.
    activation_beacon: Option<(Url, String)>,
    accept_ch: Option<(Url, String)>,
}

/// Counters a test can assert (never wall-clock).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrerenderStats {
    pub started: u64,
    pub activated: u64,
    pub discarded: u64,
}

/// The prerenders of a browser (see the module header).
#[derive(Default)]
pub(crate) struct PrerenderCache {
    entries: Vec<Entry>,
    next_id: u64,
    /// The URLs each document started, by (page, loader id, URL without fragment): a discarded
    /// prerender is not made again by the same document.
    attempted: HashSet<(PageId, String, String)>,
    /// Documents whose rules changed and whose reconcile task is queued.
    queued: HashSet<PageId>,
    stats: PrerenderStats,
}

impl Browser {
    /// The candidates a prerender starts for now: the immediate ones of the list rules and
    /// every candidate the document rules and the pointer made active, of the `prerender` action.
    fn prerender_candidates(&self, page: FrameKey) -> Vec<Candidate> {
        let mut candidates: Vec<Candidate> =
            self.speculation_candidates(page).into_iter().filter(|c| c.eagerness == Eagerness::Immediate).collect();
        candidates.extend(self.document_rule_candidates(page));
        candidates.retain(|c| matches!(c.action, Action::Prerender | Action::PrerenderUntilScript));
        candidates
    }

    /// A rule set was added to or removed from `page`'s document (`Browser::speculation_changed`).
    /// A task looks at the candidates once the script that changed them is done.
    pub(crate) fn prerender_rules_changed(&mut self, page: FrameKey, change: SpeculationChange) {
        // (A prerendering page does not start prerenders: Chrome refuses nested ones.)
        if page.child.is_some() || self.page(page.page).is_some_and(|p| p.prerender.is_some()) {
            return;
        }
        let Some(loader) = self.doc(page).map(|d| d.main_frame.loader_id.0.clone()) else { return };
        let initiator = page.page;
        let has_entries = self.prerenders.entries.iter().any(|e| e.initiator == initiator);
        if !has_entries && self.prerender_candidates(page).is_empty() {
            return;
        }
        // A rule that went away takes its prerender with it at once (HTML: the prerender is
        // cancelled, so a navigation that follows is an ordinary one).
        if has_entries && matches!(change, SpeculationChange::Removed(_)) {
            self.prerender_discard_unwanted(page, &loader);
        }
        if !self.prerenders.queued.insert(initiator) {
            return;
        }
        self.sched.post(pyro_runtime::TaskSource::DomManipulation, move |b| {
            b.prerenders.queued.remove(&initiator);
            b.prerender_reconcile(FrameKey::from(initiator), loader);
        });
    }

    /// Makes the document's prerenders what its rules ask for now: the prerenders no rule asks
    /// for any more are discarded, the candidates without one start one.
    fn prerender_reconcile(&mut self, page: FrameKey, loader: String) {
        if !self.doc(page).is_some_and(|d| d.main_frame.loader_id.0 == loader) {
            return;
        }
        self.prerender_discard_unwanted(page, &loader);
        let candidates = self.prerender_candidates(page);
        for candidate in &candidates {
            // The tags of every rule that produced the URL (the request carries them all).
            let tags: Vec<Option<String>> = candidates
                .iter()
                .filter(|c| without_fragment(c.url.clone()) == without_fragment(candidate.url.clone()))
                .flat_map(|c| c.tags())
                .collect();
            self.start_prerender_of(page, candidate, tag_header(&tags));
        }
    }

    /// Discards the document's prerenders that no rule asks for any more.
    fn prerender_discard_unwanted(&mut self, page: FrameKey, loader: &str) {
        let wanted: HashSet<Url> = self.prerender_candidates(page).iter().map(|c| without_fragment(c.url.clone())).collect();
        let initiator = self.page(page.page).map(|p| p.id);
        let removed: Vec<(u64, String)> = self
            .prerenders
            .entries
            .iter()
            .filter(|e| self.page(e.initiator).map(|p| p.id) == initiator)
            .filter(|e| e.initiator_loader == loader && !wanted.contains(&e.url))
            .map(|e| (e.id, e.url.to_string()))
            .collect();
        for (id, url) in removed {
            self.prerenders.attempted.remove(&(page.page, loader.to_owned(), url));
            self.prerender_discard(id);
        }
    }

    /// Starts the prerender `candidate` of `page`'s (top-level) document asks for, unless it is
    /// not eligible (see the module header) or the document made it already.
    fn start_prerender_of(&mut self, page: FrameKey, candidate: &Candidate, tags: Option<String>) {
        let Some(frame) = self.doc(page).map(|d| d.main_frame.clone()) else { return };
        let Some(context) = self.page(page.page).map(|p| p.context) else { return };
        let Some(initiator_document) = frame.page_dom.as_ref().map(|dom| dom.id()) else { return };
        if self.prefetch_bypassed(page.page) {
            return;
        }
        // A sandboxed initiator (a CSP `sandbox`, an opaque origin) or one whose script is switched
        // off must not make credentialed same-origin requests of its URL's origin: the page it would
        // activate into has none of those restrictions.
        if frame.origin == "null" || frame.sandbox.to_bits() != 0 || self.page(page.page).is_some_and(|p| p.script_execution_disabled) {
            return;
        }
        let Ok(document_url) = Url::parse(&self.doc(page).map(|d| d.nav.url()).unwrap_or_default()) else { return };
        let initiator_url = without_fragment(document_url.clone());
        // (Unlike a prefetch a prerender needs no secure context: Chrome prerenders http pages. It
        // stays same-origin, so no credentials go anywhere the initiator is not already.)
        if !matches!(document_url.scheme(), "http" | "https") || !matches!(candidate.url.scheme(), "http" | "https") {
            return;
        }
        let mut url = candidate.url.clone();
        if !url.username().is_empty() || url.password().is_some() {
            return;
        }
        let has_fragment = url.fragment().is_some();
        url.set_fragment(None);
        // A link that only adds a fragment to the document's URL navigates within the document.
        if has_fragment && url == initiator_url {
            return;
        }
        // Same-site only: cross-origin same-site prerenders require the response to opt in via
        // `Supports-Loading-Mode: credentialed-prerender` (checked in `prerender_response`).
        if pyro_net::cookies::partition_key(&url) != pyro_net::cookies::partition_key(&document_url) {
            return;
        }
        let policy = candidate.referrer_policy.or_else(|| frame.page_dom.as_ref().map(|d| d.referrer_policy())).unwrap_or_default();
        self.sweep_prerenders();
        let loader = frame.loader_id.0.clone();
        if candidate.action == Action::Prerender {
            if let Some(upgrade_page) = self
                .prerenders
                .entries
                .iter()
                .find(|e| {
                    e.initiator == page.page
                        && e.initiator_loader == loader
                        && e.url == url
                        && !e.doomed
                        && self.page(e.page).and_then(|p| p.prerender.as_ref()).is_some_and(PrerenderTag::is_until_script)
                })
                .map(|e| e.page)
            {
                if let Some(tag) = self.page(upgrade_page).and_then(|p| p.prerender.as_ref()) {
                    tag.until_script.set(false);
                }
                self.resume_prerender_until_script(upgrade_page);
                return;
            }
        }
        if self.prerenders.entries.len() >= MAX_LIVE
            || self.prerenders.entries.iter().filter(|e| e.initiator == page.page && e.initiator_loader == loader).count() >= MAX_PER_DOCUMENT
        {
            return;
        }
        if !self.prerenders.attempted.insert((page.page, loader.clone(), url.to_string())) {
            return;
        }
        // The initiator's Content Security Policy and Connection-Allowlist govern the prerender
        // navigation as they do a prefetch (destination `prefetch`: `default-src` or a fetch
        // directive allowing it; a violation is reported at the initiator). A blocked candidate is
        // dropped (it stays attempted). Same-site redirect hops are not re-checked.
        // The guard stays with the request: it checks the redirect hops and the final URL too.
        let mut guard = None;
        if let Some(dom) = frame.page_dom.as_ref() {
            if candidate.form_submission && !pyro_webapi::csp::check_form_action(dom, &url) {
                return;
            }
            let check = pyro_net::csp::CspRequest::new(url.clone(), pyro_net::csp::RequestDest::Prefetch);
            match pyro_webapi::csp::check_request(dom, check, None) {
                Ok(g) => guard = g.map(|g| (dom.clone(), g)),
                Err(_) => return,
            }
        }
        let Some(initiator_host) = self.page(page.page).map(|p| p.frames.clone()) else { return };
        let (viewport, native, tab_state) = match self.page(page.page) {
            Some(p) => (p.viewport.clone(), p.native_viewport.clone(), (p.init_scripts.clone(), p.bindings.clone(), TabFingerprint::of(p))),
            None => return,
        };
        let cookies = self.context_net(context).and_then(|net| net.cookie_fingerprint(&url));
        // The page is made silent from its first event: its id is the next the counter gives.
        let predicted = PageId(self.next_id.get() as u32);
        crate::report_as(&self.observer, predicted, SILENT_PAGE);
        let created = self.create_page_in(context);
        let Ok(p) = created else {
            crate::forget_reported_page(&self.observer, predicted);
            return;
        };
        if p != predicted {
            crate::report_as(&self.observer, p, SILENT_PAGE);
        }
        let id = self.prerenders.next_id;
        self.prerenders.next_id += 1;
        self.prerenders.stats.started += 1;
        let session_snapshot = self
            .page(page.page)
            .map(|src| src.session_storage.clone_snapshot())
            .unwrap_or_default();
        if let Some(state) = self.page_mut(p) {
            state.prerender = Some(PrerenderTag {
                id,
                tags: RefCell::new(tags),
                origin: url.origin(),
                guard: RefCell::new(guard),
                until_script: std::cell::Cell::new(candidate.action == Action::PrerenderUntilScript),
            });
            // What the tab had set when the prerender started runs in the prerender's documents too
            // (init scripts, bindings, script and CSP switches); what is set later does not reach a
            // document that already ran, so activation checks the tab still has exactly this.
            state.init_scripts = tab_state.0.clone();
            state.bindings = tab_state.1.clone();
            state.script_execution_disabled = tab_state.2.script_disabled;
            state.bypass_csp = tab_state.2.bypass_csp;
            state.max_touch_points = tab_state.2.max_touch_points;
            state.bypass_service_worker = tab_state.2.bypass_service_worker;
            state.session_storage = session_snapshot.clone();
            {
                let mut settings = state.frames.settings.borrow_mut();
                settings.scripts = state.init_scripts.clone();
                settings.bindings = state.bindings.clone();
                settings.max_touch_points = state.max_touch_points;
                settings.bypass_service_worker = state.bypass_service_worker;
                settings.session = session_snapshot;
            }
            // The initiator made this page: a prefetch it asked for first answers the prerender's
            // navigation (`claim_prefetch` takes a popup's creator for the page that asked).
            state.popup_creator = Some(page.page);
            state.viewport = viewport.clone();
            state.native_viewport = native;
            state.frames.settings.borrow_mut().viewport = viewport;
            // The initiator's browsing context group: the documents are agent-cluster siblings of
            // the tab's, as the activated page will be.
            state.frames.cluster_group.set(initiator_host.cluster_group.get());
            state.frames.share_origin_keying(&initiator_host);
        }
        if candidate.target_hint != Some(TargetHint::Blank) {
            if let (Some(init_nav), Some(pre_nav)) = (
                self.doc(page).map(|d| d.nav.clone()),
                self.page(p).map(|st| st.document.nav.clone()),
            ) {
                pre_nav.seed_prerender_from(&init_nav);
            }
        }
        self.prerenders.entries.push(Entry {
            id,
            context,
            initiator: page.page,
            initiator_loader: loader,
            initiator_url: initiator_url.clone(),
            initiator_document,
            page: p,
            url: url.clone(),
            nvs: candidate.expects_no_vary_search.as_deref().map(NoVarySearch::parse).unwrap_or_default(),
            referrer_policy: policy,
            target_hint: candidate.target_hint,
            set: candidate.set,
            started: Instant::now(),
            cookies,
            tab: tab_state.2.clone(),
            coop: Vec::new(),
            doomed: false,
            activation_beacon: None,
            accept_ch: None,
        });
        let nav_tags: Vec<String> = candidate.tags().into_iter().flatten().collect();
        if let Some(d) = self.doc(page) {
            d.nav.record_navigation(
                "prerender",
                candidate.url.to_string(),
                candidate.declared_eagerness,
                (!nav_tags.is_empty()).then_some(nav_tags),
            );
        }
        let opts = NavigateOpts {
            post: None,
            url: url.to_string(),
            reason: NavigationReason::Script,
            cdp_request_id: None,
            referrer: Some(initiator_url.to_string()),
            referrer_policy: Some(policy),
            initiator_origin: Some(frame.origin.clone()),
            initiator_document: Some(initiator_document),
            // (A prerender's URL is a network one.)
            initiator_csp: None,
            initiator_base_url: None,
            user_activated: None,
        };
        if self.navigate_frame_with_handling(FrameKey::from(p), opts, HistoryHandling::Push).is_err() {
            self.prerender_discard(id);
        }
    }

    /// The response of the prerender page `page`'s navigation, before it commits: `None` when it
    /// discarded the prerender (see the module header), else the result to go on with.
    pub(crate) fn prerender_response(&mut self, page: PageId, res: Result<Resource, String>) -> Option<Result<Resource, String>> {
        let Some(at) = self.prerenders.entries.iter().position(|e| e.page == page) else { return Some(res) };
        let id = self.prerenders.entries[at].id;
        let verdict = match &res {
            Ok(r) => {
                let entry = &self.prerenders.entries[at];
                let final_url = Url::parse(&r.url).ok();
                let origin_ok = final_url.as_ref().is_some_and(|u| {
                    u.origin() == entry.initiator_url.origin()
                        || (r.credentialed_prerender
                            && pyro_net::cookies::partition_key(u)
                                == pyro_net::cookies::partition_key(&entry.initiator_url))
                });
                (200..300).contains(&r.status)
                    && !matches!(r.status, 204 | 205)
                    && !r.content_disposition.as_deref().is_some_and(|d| d.trim_start().to_ascii_lowercase().starts_with("attachment"))
                    && origin_ok
                    && !self.prefetch_cleared(entry.context, entry.started, &[&entry.initiator_url])
            }
            Err(_) => false,
        };
        if !verdict {
            self.prerender_discard(id);
            return None;
        }
        // The response's `No-Vary-Search` replaces the rule's hint, and its own `Set-Cookie`
        // headers are part of the state activation is compared to.
        if let Ok(r) = &res {
            let (context, url) = (self.prerenders.entries[at].context, self.prerenders.entries[at].url.clone());
            let now = self.context_net(context).and_then(|net| net.cookie_fingerprint(&url));
            let entry = &mut self.prerenders.entries[at];
            entry.nvs = r.no_vary_search.clone().unwrap_or_default();
            entry.coop = r.coop.clone();
            entry.activation_beacon = r.activation_beacon.clone();
            entry.accept_ch = r.accept_ch.clone().and_then(|v| Url::parse(&r.url).ok().map(|u| (u, v)));
            // Only what the response's own `Set-Cookie` added is accepted into the baseline: a
            // cookie that went away between the request and the response (a logout) discards.
            if !cookies_survive(&entry.cookies, &now) {
                self.prerender_discard(id);
                return None;
            }
            self.prerenders.entries[at].cookies = now;
        }
        Some(res)
    }

    /// Drops prerender `id`: its page is disposed (it was never shown, so nothing unloads).
    pub(crate) fn prerender_discard(&mut self, id: u64) {
        let Some(at) = self.prerenders.entries.iter().position(|e| e.id == id) else { return };
        let entry = self.prerenders.entries.remove(at);
        self.prerenders.stats.discarded += 1;
        if self.page(entry.page).is_some_and(|p| p.prerender.is_some()) {
            self.dispose_page(entry.page);
        }
    }

    /// Discards the prerenders that expired, whose initiator document is gone, or whose page
    /// is gone. Called after every task: one `is_empty` test when there are none.
    pub(crate) fn sweep_prerenders(&mut self) {
        if self.prerenders.entries.is_empty() {
            // What a document tried is forgotten with the document.
            if !self.prerenders.attempted.is_empty() {
                let attempted = std::mem::take(&mut self.prerenders.attempted);
                self.prerenders.attempted = attempted
                    .into_iter()
                    .filter(|(page, loader, _)| self.doc(FrameKey::from(*page)).is_some_and(|d| d.main_frame.loader_id.0 == *loader))
                    .collect();
            }
            return;
        }
        let attempted = std::mem::take(&mut self.prerenders.attempted);
        self.prerenders.attempted = attempted
            .into_iter()
            .filter(|(page, loader, _)| self.doc(FrameKey::from(*page)).is_some_and(|d| d.main_frame.loader_id.0 == *loader))
            .collect();
        let now = Instant::now();
        let dead: Vec<u64> = self
            .prerenders
            .entries
            .iter()
            .filter(|e| {
                now.saturating_duration_since(e.started) >= TTL
                    || !self.contexts.iter().any(|c| c.id == e.context)
                    || self.page(e.page).is_none()
                    || !self.doc(FrameKey::from(e.initiator)).is_some_and(|d| d.main_frame.loader_id.0 == e.initiator_loader)
            })
            .map(|e| e.id)
            .collect();
        for id in dead {
            self.prerender_discard(id);
        }
    }

    /// The counters of this browser's prerenders (tests).
    pub fn prerender_stats(&self) -> PrerenderStats {
        self.prerenders.stats
    }

    /// How many page-id aliases exist (a page a prerender was activated in is known by the ids
    /// of the tabs it replaced): 0 for a browser that never activated one.
    pub fn prerender_aliases(&self) -> usize {
        self.aliases.len()
    }

    /// `key` with its page named as the page that shows it now (the id a tab had before a
    /// prerender was activated in it is an alias of the prerendered page's).
    pub(crate) fn canonical_key(&self, key: FrameKey) -> FrameKey {
        if self.aliases.is_empty() {
            return key;
        }
        match self.page_index(key.page) {
            Some(at) => FrameKey { page: self.pages[at].id, child: key.child },
            None => key,
        }
    }

    /// The page ids that mean `page` (aliases of it), taken out.
    fn take_aliases_to(&mut self, page: PageId) -> Vec<PageId> {
        let mut sources = Vec::new();
        self.aliases.retain(|(from, to)| {
            if *to == page {
                sources.push(*from);
                false
            } else {
                true
            }
        });
        sources
    }

    /// `page` is gone: the ids that meant it and the id it was reported as go too, and so do its
    /// prerender entries.
    pub(crate) fn forget_aliases_of(&mut self, page: PageId) {
        self.aliases.retain(|(from, to)| *from != page && *to != page);
        crate::forget_reported_page(&self.observer, page);
        self.prerenders.entries.retain(|e| e.page != page);
    }

    /// The prerender a navigation of `page` to `opts.url` activates (see the module header), as
    /// an index of the entries; `None`: navigate normally.
    fn claim_prerender(&mut self, page: FrameKey, opts: &NavigateOpts, history: HistoryHandling) -> Option<usize> {
        if page.child.is_some()
            || self.page(page.page).is_some_and(|p| p.prerender.is_some())
            || opts.post.is_some()
            || opts.cdp_request_id.is_some()
            || !matches!(history, HistoryHandling::Push | HistoryHandling::Replace)
            || opts.reason == NavigationReason::History
        {
            return None;
        }
        let context = self.page(page.page)?.context;
        if self.prefetch_bypassed(page.page) {
            return None;
        }
        // The navigation's referrer source is the initiator document's URL (a popup's is its
        // opener's); a navigation without one has no initiator that could have prerendered.
        let source = without_fragment(Url::parse(opts.referrer.as_deref()?).ok()?);
        let target = without_fragment(Url::parse(&opts.url).ok()?);
        if !matches!(target.scheme(), "http" | "https") {
            return None;
        }
        self.sweep_prerenders();
        // Only the initiator's own tab activates (Chrome does not activate in a popup: it would
        // shed the popup's sandbox and opener relations).
        let committed = |b: &Browser, e: &Entry| {
            b.page(e.page).is_some_and(|p| {
                p.prerender.is_some() && p.pending_loader().is_none() && !p.nav.is_initial_blank() && p.main_frame.page_dom.is_some() && p.main_frame.url.starts_with("http")
            })
        };
        // The navigation must come from the initiator's own document: its origin as the navigation
        // names it AND the document itself (`NavigateOpts::initiator_document`). Another same-origin
        // document at the same URL (a second window of the page, a same-origin opener) aiming at the
        // tab by name is not the document the prerender was made for; a navigation that does not name
        // its document (frame loads, the embedder's) claims nothing.
        let from_initiator = |b: &Browser, e: &Entry| {
            names_initiator_document(opts, e.initiator_document, b.doc(FrameKey::from(e.initiator)).map(|d| d.main_frame.origin.clone()).as_deref())
        };
        let creator = self.page(page.page).and_then(|p| p.popup_creator).and_then(|c| self.page(c).map(|p| p.id));
        let is_initial_popup = creator.is_some() && self.page(page.page).is_some_and(|p| p.nav.is_initial_blank());
        let matching = |b: &Browser, e: &Entry| {
            let initiator = b.page(e.initiator).map(|p| p.id);
            let target_matches = if is_initial_popup {
                e.target_hint == Some(TargetHint::Blank) && creator == initiator
            } else {
                e.target_hint != Some(TargetHint::Blank) && initiator == Some(page.page)
            };
            from_initiator(b, e)
                && e.context == context
                && initiator.is_some()
                && target_matches
                && e.initiator_url == source
                && e.nvs.equivalent(&e.url, &target)
                && !e.doomed
                && committed(b, e)
        };
        let at = self
            .prerenders
            .entries
            .iter()
            .position(|e| matching(self, e) && e.url == target)
            .or_else(|| self.prerenders.entries.iter().position(|e| matching(self, e)))?;
        let id = self.prerenders.entries[at].id;
        if self.prerender_refused(&self.prerenders.entries[at], page.page, &opts.url, &target) {
            self.prerender_discard(id);
            return None;
        }
        Some(at)
    }

    /// Whether prerender `entry` can no longer be activated into tab `tab` by a navigation to
    /// `opts_url` (`target`: without its fragment): the checks `claim_prerender` makes, and
    /// `try_activate_prerender` makes again once `pageswap`'s listeners have run (they are page
    /// script of the document being left: they may set a cookie, open a popup or change what the
    /// embedder set on the tab, none of which the prerendered document saw).
    fn prerender_refused(&self, entry: &Entry, tab: PageId, opts_url: &str, target: &Url) -> bool {
        // Something that acts on the tab's requests turned on.
        let mut refuse = self.prefetch_bypassed(tab);
        // Clear-Site-Data named the cache for the initiator's origin since it started.
        refuse = refuse || self.prefetch_cleared(entry.context, entry.started, &[&entry.initiator_url]);
        // Cookies changed since the response (a logout or login elsewhere, `Clear-Site-Data:
        // "cookies"`): the prerendered page is not what a navigation would get now.
        refuse = refuse || self.context_net(entry.context).and_then(|net| net.cookie_fingerprint(&entry.url)) != entry.cookies;
        // What the embedder set on the initiator's tab after the prerender started (init scripts, bindings,
        // script and CSP switches) never ran in its documents.
        refuse = refuse || self.page(entry.initiator).map(TabFingerprint::of).as_ref() != Some(&entry.tab);
        // HTML "check if COOP values require a browsing context group switch": the prerendered
        // page's Cross-Origin-Opener-Policy against the document being left. A switch, or any
        // policy on a tab with an opener or popup relation, would leave the other side holding a
        // WindowProxy into a page that asked to be isolated from it: no activation (Chrome
        // refuses across a group switch), the navigation goes on normally.
        refuse = refuse || self.prerender_coop_conflicts(tab, entry.page, &entry.coop);
        // A window that has auxiliary browsing contexts (an opener, a popup it opened) is never
        // activated into, COOP or not: Chrome cancels the prerender then (`PrerenderFinalStatus::
        // kActivatedWithAuxiliaryBrowsingContexts`) and the navigation loads the page afresh.
        refuse = refuse || self.page(tab).is_some_and(|old| has_related_windows(self, old));
        // A navigation the activating URL's Connection-Allowlist refuses is not activated.
        if !refuse && entry.url != *target {
            if let (Some(dom), Ok(url)) = (self.doc(FrameKey::from(entry.initiator)).and_then(|d| d.main_frame.page_dom.clone()), Url::parse(opts_url)) {
                refuse = pyro_webapi::csp::allowlist_guard(&dom, &url).is_some_and(|g| g.blocks_request());
            }
        }
        refuse
    }

    /// Whether activating page `prerendered` in tab `tab` would be a browsing context group switch
    /// (or give a related window access to an isolated page): see `claim_prerender`.
    fn prerender_coop_conflicts(&self, tab: PageId, prerendered: PageId, chain: &[crate::loader::CoopResponse]) -> bool {
        let (Some(old), Some(new)) = (self.page(tab), self.page(prerendered)) else { return true };
        let entered = new.frames.coop.borrow();
        let any_policy = chain.iter().any(|r| r.enforced.value != crate::loader::CoopValue::UnsafeNone) || entered.value != crate::loader::CoopValue::UnsafeNone;
        let related = has_related_windows(self, old);
        // (The whole redirect chain, each hop against the one before it, as navigation does.)
        let switch = old.frames.coop_requires_switch(chain, old.frames.coop.borrow().initial_blank);
        // The left document's reporting endpoints would see the group change too.
        switch || (related && any_policy) || old.frames.coop.borrow().has_reporting() && any_policy || entered.has_reporting()
    }

    /// The navigation `opts` of `page`, a prerender's own (hidden, running with the user's
    /// credentials for the initiator's origin), before it is made: `Some` when it is not to go on.
    /// A top-level navigation to another origin discards the prerender (the request would be sent
    /// and the page thrown away: a credentialed request the user never asked for); a frame's is
    /// held until activation (HTML "delay while prerendering").
    pub(crate) fn prerender_gate(&mut self, page: FrameKey, opts: &NavigateOpts, history: HistoryHandling) -> Option<Result<LoaderId, JsError>> {
        let origin = self.page(page.page)?.prerender.as_ref()?.origin.clone();
        let url = Url::parse(&opts.url).ok().filter(|u| matches!(u.scheme(), "http" | "https"));
        // Same-origin top-level navigation within a prerendering traversable stays prerendering;
        // any cross-origin (or non-HTTP/HTTPS) top-level navigation after initial commit discards.
        if page.child.is_none() {
            if self.page(page.page)?.nav.is_initial_blank() {
                let Some(url) = url else { return None };
                if url.origin() == origin {
                    return None;
                }
            } else if url.as_ref().is_some_and(|u| u.origin() == origin) {
                return None;
            }
            self.prerender_discard_later(page.page);
            return Some(Err(JsError::ContextDestroyed));
        }
        let url = url?;
        let p = self.page(page.page)?;
        let opaque_sandbox = p.frames.frame(page).is_some_and(|f| f.sandbox.opaque);
        let parent_key = p.frames.parent_key(page);
        let same_origin_with_parent = !opaque_sandbox
            && p.frames
                .frame(parent_key)
                .is_some_and(|f| f.origin != "null" && f.origin == url.origin().ascii_serialization());
        let parent_allows_cross_origin = !opaque_sandbox
            && p.frames
                .page_dom(parent_key)
                .is_some_and(|d| d.allows_prerender_cross_origin_frames());
        if same_origin_with_parent || parent_allows_cross_origin {
            return None;
        }
        let root = self.doc(FrameKey::from(page.page))?.main_frame.page_dom.clone()?;
        let (sched, key, held) = (self.sched.clone(), page, opts.clone());
        let work: Box<dyn FnOnce()> = Box::new(move || {
            sched.post(pyro_runtime::TaskSource::Navigation, move |b| {
                b.delayed_prerender_frames.insert(key);
                let _ = b.navigate_frame_with_handling(key, held, history);
            });
        });
        match root.when_activated(work) {
            None => Some(Ok(self.doc(page)?.main_frame.loader_id.clone())),
            // Not prerendering any more: navigate now.
            Some(_) => None,
        }
    }

    /// Discards the prerender whose page is `page` in a task of its own: the navigation that
    /// asks for it may have been made by script of that very page, whose realms must not be
    /// disposed under it.
    ///
    /// The entry is marked at once: until that task runs a claim could still take the page (a
    /// committed document with a navigation of its own on the way, or one that asked for another
    /// origin), and activate a tab onto something that is leaving.
    fn prerender_discard_later(&mut self, page: PageId) {
        if let Some(entry) = self.prerenders.entries.iter_mut().find(|e| e.page == page) {
            entry.doomed = true;
        }
        self.sched.post(pyro_runtime::TaskSource::Navigation, move |b| {
            if let Some(id) = b.prerenders.entries.iter().find(|e| e.page == page).map(|e| e.id) {
                b.prerender_discard(id);
            }
        });
    }

    /// The guard of the first document request of the prerender page `page`.
    pub(crate) fn take_prerender_guard(
        &self,
        page: FrameKey,
    ) -> Option<(Rc<pyro_webapi::PageDom>, Arc<pyro_net::csp::RequestCsp>)> {
        if page.child.is_some() {
            return None;
        }
        self.page(page.page)?.prerender.as_ref()?.take_guard()
    }

    /// Activates the prerender a navigation claims, if any: the loader of the activated page's
    /// document (the navigation's), or `None` when the navigation goes on normally.
    pub(crate) fn try_activate_prerender(&mut self, page: FrameKey, opts: &NavigateOpts, history: HistoryHandling) -> Option<LoaderId> {
        if self.prerenders.entries.is_empty() {
            return None;
        }
        let at = self.claim_prerender(page, opts, history)?;
        // HTML "navigate": `pageswap` fires at the document being left before the navigation goes
        // on; its listeners may take the prerender away (its rule set removed), which makes the
        // navigation an ordinary one.
        let (id, p) = (self.prerenders.entries[at].id, self.prerenders.entries[at].page);
        let origin = self.page(p)?.main_frame.origin.clone();
        // The outbound cross-document view transition of the document being left: the same rules
        // as an ordinary navigation (`Browser::commit_document`). The prerender's own redirect
        // chain must be PROVEN to have stayed at the document's origin (an empty chain proves
        // nothing: it also leaves `pageswap`'s activation null), and a navigation the user agent
        // started (the address bar, a traversal, an automation client) starts none. No browsing
        // context group switch can be pending: `claim_prerender` refused one. The isolation
        // policy of the document being left is taken now, before activation disposes it.
        let chain = &self.prerenders.entries[at].coop;
        let group_switch = self.page(page.page).is_some_and(|old| old.frames.coop_requires_switch(chain, old.frames.coop.borrow().initial_blank));
        let chain_proven = crate::loader::view_transition_chain_allowed(chain, &origin, group_switch);
        let capture = view_transition_capture_allowed(chain_proven, opts);
        // `pageswap`'s activation is null for a chain that is not PROVEN to have stayed at the origin
        // (an empty one included), as `Browser::commit_document` has it.
        let left_origin = !crate::loader::view_transition_chain_allowed(chain, &origin, false);
        let tab_isolation = self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|d| d.document_isolation()));
        let popups_before = self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|d| d.kept_opener_popups()));
        let outbound = self.fire_page_swap(page, &opts.url, history, &origin, left_origin, !capture);
        // (A script a listener removed takes its rule set, and so its prerender, away now.)
        self.drain_dom_resources(page);
        let at = self.prerenders.entries.iter().position(|e| e.id == id);
        let at = match at {
            Some(at) if self.page(page.page).is_some() && self.page(p).is_some() => at,
            _ => {
                // The navigation goes on as an ordinary one: its commit does not fire it again.
                self.pageswap_fired = Some(page);
                return None;
            }
        };
        // The claim's checks held before `pageswap`'s listeners ran; those are script of the document
        // being left (it may set a cookie or open a popup), so the entry is judged again: an opener
        // relation made now must still meet a COOP-isolated prerender with a refusal, and a cookie
        // changed now still discards.
        // (A window the listeners opened with `window.open` is counted by the document itself: its
        // page does not exist yet, the embedder makes it in a task of its own.)
        let opened_popup = self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|d| d.kept_opener_popups())) != popups_before;
        let stale = opened_popup
            || Url::parse(&opts.url).map(without_fragment).map_or(true, |target| {
                self.prerender_refused(&self.prerenders.entries[at], page.page, &opts.url, &target)
            });
        if stale {
            self.prerender_discard(id);
            self.pageswap_fired = Some(page);
            return None;
        }
        let entry = self.prerenders.entries.remove(at);
        let page_id = entry.page;
        match self.activate_prerender(page, entry, opts, history, outbound, tab_isolation) {
            Some(loader) => {
                self.prerenders.stats.activated += 1;
                Some(loader)
            }
            None => {
                // The old tab may be gone already: nothing to fall back to but a normal navigation.
                if self.page(page_id).is_some_and(|p| p.prerender.is_some()) {
                    self.dispose_page(page_id);
                }
                None
            }
        }
    }

    /// HTML "activate" a prerendering navigable: see the module header.
    fn activate_prerender(
        &mut self, page: FrameKey, entry: Entry, opts: &NavigateOpts, history: HistoryHandling,
        outbound: Option<pyro_webapi::lifecycle::Outbound>, tab_isolation: Option<u8>,
    ) -> Option<LoaderId> {
        let tab = page.page;
        let p = entry.page;
        if let Some((url, val)) = entry.accept_ch.clone() {
            if let Some(net) = self.context_net(entry.context) {
                net.apply_accept_ch(&url, &val);
            }
            if let Some(dom) = self.page(p).and_then(|pg| pg.main_frame.page_dom.as_ref()) {
                dom.set_prerender_accept_ch(None);
            }
        }
        if let Some((url, origin)) = entry.activation_beacon.clone() {
            if let (Some(state), Some(net)) = (self.page(tab), self.context_net(entry.context)) {
                let mut req = pyro_net::Request::get(url, pyro_net::Destination::Beacon);
                req.credentials = pyro_net::Credentials::SameOrigin;
                req.origin = Some(origin);
                req.referrer = None;
                req.defaults = state.request_defaults.clone();
                req.top_level_site = pyro_net::cookies::partition_key(&req.url);
                net.fetch(req, Box::new(|_| {}));
            }
        }
        // The documents the tab shows leave: `pagehide`, `visibilitychange`, `unload`.
        let same_origin_dest = self.page(p).is_some_and(|pre| {
            pre.main_frame.origin != "null"
                && self.doc(page).is_some_and(|d| d.main_frame.origin == pre.main_frame.origin)
        });
        if let Some(d) = self.doc(page) {
            d.nav.set_navigation_destination_url(same_origin_dest.then(|| opts.url.clone()));
        }
        self.unload_documents(page);
        // The names the tab has: those that meant it, and what the embedder calls it.
        let sources = self.take_aliases_to(tab);
        let reported = crate::reported_page(&self.observer, tab);
        // The old page goes, its tab state and history to the prerendered page.
        if !self.dispose_page_for(tab, Some((p, history, opts.url.as_str()))) {
            self.aliases.extend(sources.into_iter().map(|s| (s, tab)));
            return None;
        }
        crate::forget_reported_page(&self.observer, tab);
        self.aliases.push((tab, p));
        self.aliases.extend(sources.into_iter().map(|s| (s, p)));
        crate::report_as(&self.observer, p, reported);
        self.sync_root(p);
        let host = self.page(p)?.frames.clone();
        // The old state of the outbound view transition goes to the activated document under the
        // rules of `lends_old_state` (never to an opaque origin, another origin or another
        // Document-Isolation-Policy: its images are script-readable there). It is handed over before
        // the document is told it is no longer prerendering: `resume_frames` below asks for the
        // frame that reveals it (`pagereveal`) only for a document that has one waiting.
        if let Some(outbound) = outbound {
            let state = self.page(p)?;
            let (actual_origin, opaque) = (state.main_frame.origin.clone(), state.main_frame.sandbox.opaque);
            let top = host.page_dom(FrameKey::from(p));
            let lends = top.as_ref().is_some_and(|dom| {
                crate::lends_old_state(&actual_origin, opaque, outbound.origin(), tab_isolation, dom.document_isolation())
            });
            if let (true, Some(dom)) = (lends, top) {
                dom.set_inbound_transition(outbound);
                if let Some(realm) = state.main_frame.main_realm().cloned() {
                    crate::window::expire_inbound_transition(&realm, &dom);
                }
            }
        }
        // Every document of the tree is no longer prerendering: top-level first, as the tree is listed.
        let hidden = self.page(p).is_some_and(|pg| pg.window_hidden);
        for key in host.keys() {
            let Some(dom) = host.page_dom(key) else { continue };
            if hidden {
                dom.set_window_hidden_state(true);
            }
            let start = host.nav(key).map_or(0.0, |n| n.now_ms());
            pyro_webapi::lifecycle::activate_prerender(&dom, start);
            if let Some(realm) = host.frame(key).and_then(|f| f.main_realm().cloned()) {
                crate::window::resume_frames(&realm);
            }
        }
        // Rule sets the document registered while it prerendered start their speculations now.
        if !self.speculation_sets(FrameKey::from(p)).is_empty() {
            self.speculation_changed(FrameKey::from(p), SpeculationChange::Added(RuleSetId(0)));
        }
        self.resume_prerender_until_script(p);
        // The embedder learns the tab shows a new document (the prerender's page was silent).
        let page_state = self.page(p)?;
        let (frame_id, loader_id) = (page_state.main_frame.id.clone(), page_state.main_frame.loader_id.clone());
        let (realms, origin) = (page_state.main_frame.realms.clone(), page_state.main_frame.origin.clone());
        let (dcl, loaded) = (page_state.main_frame.dom_content_loaded, page_state.main_frame.loaded);
        self.emit(p, PageEvent::FrameNavigate {
            frame_id: frame_id.clone(),
            loader_id: loader_id.clone(),
            url: opts.url.clone(),
            reason: opts.reason,
            cdp_request_id: None,
        });
        for r in realms {
            self.emit(p, PageEvent::RealmCreated { frame_id: frame_id.clone(), realm: r.realm.id(), world: r.world.clone(), origin: origin.clone() });
        }
        let timestamp = self.timestamp();
        self.emit(p, PageEvent::FrameNavigated {
            frame_id: frame_id.clone(),
            loader_id: loader_id.clone(),
            url: opts.url.clone(),
            reason: opts.reason,
            cdp_request_id: None,
            timestamp,
            unreachable_url: None,
        });
        if dcl {
            self.emit(p, PageEvent::FrameDomContentLoaded { frame_id: frame_id.clone(), loader_id: loader_id.clone(), timestamp });
        }
        if loaded {
            self.emit(p, PageEvent::FrameLoaded { frame_id, loader_id: loader_id.clone(), timestamp });
        }
        Some(loader_id)
    }

    /// Moves what the tab `old` owns to the prerendered page `into` (see `activate_prerender`):
    /// the state the embedder set on the tab, the popup relation, the session history and the
    /// document's URL (HTML "activate": the activated document's URL is the navigation's).
    pub(crate) fn adopt_tab(&mut self, into: PageId, old: &mut crate::Page, history: HistoryHandling, url: &str) {
        let ticket = old.popup.take().or_else(|| old.frames.popup.borrow_mut().take());
        let opener = old.frames.opener.borrow().clone();
        let opener_frame = old.frames.opener_frame.get();
        let creator_secure = old.frames.creator_secure.get();
        let creator_csp = old.frames.creator_csp.borrow_mut().take();
        let old_session = old.session_storage.clone();
        let old_local = old.frames.settings.borrow().local.clone();
        let old_nav = old.document.nav.clone();
        let viewport = old.viewport.clone();
        let Some(p) = self.page_mut(into) else { return };
        p.session_storage = old_session.clone();
        p.prerender = None;
        p.init_scripts = std::mem::take(&mut old.init_scripts);
        p.bindings = std::mem::take(&mut old.bindings);
        p.popup = ticket.clone();
        p.script_closable = old.script_closable;
        p.opener_origin = old.opener_origin.take();
        p.popup_creator = old.popup_creator;
        p.popup_sandbox = old.popup_sandbox;
        p.user_agent_override = old.user_agent_override.take();
        p.max_touch_points = old.max_touch_points;
        p.window_hidden = old.window_hidden;
        p.script_execution_disabled = old.script_execution_disabled;
        p.bypass_csp = old.bypass_csp;
        p.extra_http_headers = std::mem::take(&mut old.extra_http_headers);
        p.cache_disabled = old.cache_disabled;
        p.bypass_service_worker = old.bypass_service_worker;
        p.request_defaults = std::mem::take(&mut old.request_defaults);
        p.native_viewport = old.native_viewport.clone();
        {
            let mut settings = p.frames.settings.borrow_mut();
            settings.scripts = p.init_scripts.clone();
            settings.bindings = p.bindings.clone();
            settings.window_chrome = old.frames.settings.borrow().window_chrome;
            settings.script_sizable = old.frames.settings.borrow().script_sizable;
            settings.session = old_session.clone();
        }
        for key in p.frames.keys() {
            if let Some(dom) = p.frames.page_dom(key) {
                dom.set_storage_namespaces(old_local.clone(), old_session.clone());
            }
        }
        *p.frames.opener.borrow_mut() = opener;
        p.frames.opener_frame.set(opener_frame);
        *p.frames.popup.borrow_mut() = ticket.clone();
        p.frames.creator_secure.set(creator_secure);
        *p.frames.creator_csp.borrow_mut() = creator_csp;
        // The tab's documents are the activated page's now: its URL (and base, when that was it)
        // and its session history.
        let previous_url = std::mem::replace(&mut p.main_frame.url, url.to_owned());
        let rebase = p.main_frame.base_url == previous_url;
        if rebase {
            p.main_frame.base_url = url.to_owned();
        }
        let nav = p.document.nav.clone();
        nav.adopt_prerender_history(&old_nav, url, history);
        let root_dom = p.main_frame.page_dom.clone();
        if let (Some(ticket), Some(dom)) = (&ticket, &root_dom) {
            ticket.attach_page(dom);
        }
        if let Some(dom) = root_dom.as_ref().filter(|_| rebase) {
            dom.set_base_url(url);
        }
        self.refresh_frame_settings(into);
        let _ = self.set_viewport(into, viewport);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tags_header_goes_with_the_first_request_only() {
        let tag = PrerenderTag {
            id: 1,
            tags: RefCell::new(Some("\"a\"".into())),
            origin: url::Url::parse("https://a.test/").unwrap().origin(),
            guard: RefCell::new(None),
            until_script: std::cell::Cell::new(false),
        };
        assert_eq!(tag.take_tags().as_deref(), Some("\"a\""));
        assert_eq!(tag.take_tags(), None);
    }

    #[test]
    fn a_silent_page_is_reported_as_none_and_an_activated_one_as_its_tab() {
        let cell: crate::ObserverCell = Default::default();
        let (p, tab) = (PageId(7), PageId(3));
        assert_eq!(crate::reported_page(&cell, p), p);
        crate::report_as(&cell, p, SILENT_PAGE);
        assert_eq!(crate::reported_page(&cell, p), SILENT_PAGE);
        // Activation replaces the route.
        crate::report_as(&cell, p, tab);
        assert_eq!(crate::reported_page(&cell, p), tab);
        // Another browser's cell never sees it.
        let other: crate::ObserverCell = Default::default();
        assert_eq!(crate::reported_page(&other, p), p);
        crate::forget_reported_page(&cell, p);
        assert_eq!(crate::reported_page(&cell, p), p);
    }

    fn hop(origin: &str) -> crate::loader::CoopResponse {
        crate::loader::CoopResponse { origin: origin.into(), ..Default::default() }
    }

    fn script_navigation() -> NavigateOpts {
        NavigateOpts {
            post: None,
            url: "http://a.test/next".into(),
            reason: NavigationReason::Script,
            cdp_request_id: None,
            referrer: Some("http://a.test/init".into()),
            referrer_policy: None,
            initiator_origin: Some("http://a.test".into()),
            initiator_document: Some(1),
            initiator_csp: None,
            initiator_base_url: None,
            user_activated: None,
        }
    }

    // The conditions under which an activation does NOT hand the old document's pixels to the
    // prerendered document (SECURITY REVIEW NOTES of the lane), one test each.

    #[test]
    fn a_document_started_script_navigation_over_a_proven_chain_may_transition() {
        let chain = [hop("http://a.test")];
        assert!(view_transition_capture_allowed(crate::loader::view_transition_chain_allowed(&chain, "http://a.test", false), &script_navigation()));
    }

    #[test]
    fn a_redirect_chain_that_left_the_origin_hands_over_nothing() {
        let chain = [hop("http://a.test"), hop("http://b.test"), hop("http://a.test")];
        assert!(!view_transition_capture_allowed(crate::loader::view_transition_chain_allowed(&chain, "http://a.test", false), &script_navigation()));
        // A chain that proves nothing (no hops recorded) counts as crossing.
        assert!(!view_transition_capture_allowed(crate::loader::view_transition_chain_allowed(&[], "http://a.test", false), &script_navigation()));
    }

    #[test]
    fn a_browsing_context_group_switch_hands_over_nothing() {
        let chain = [hop("http://a.test")];
        assert!(!view_transition_capture_allowed(crate::loader::view_transition_chain_allowed(&chain, "http://a.test", true), &script_navigation()));
    }

    #[test]
    fn a_chain_ending_at_another_origin_hands_over_nothing() {
        let chain = [hop("http://b.test")];
        assert!(!view_transition_capture_allowed(crate::loader::view_transition_chain_allowed(&chain, "http://a.test", false), &script_navigation()));
    }

    #[test]
    fn a_navigation_the_user_agent_started_hands_over_nothing() {
        let mut opts = script_navigation();
        opts.reason = NavigationReason::AddressBar;
        assert!(!view_transition_capture_allowed(true, &opts));
        opts.reason = NavigationReason::History;
        assert!(!view_transition_capture_allowed(true, &opts));
        let mut opts = script_navigation();
        opts.cdp_request_id = Some(1);
        assert!(!view_transition_capture_allowed(true, &opts));
        // The ones a document starts all may.
        for reason in [NavigationReason::Anchor, NavigationReason::FormGet, NavigationReason::Script] {
            opts = script_navigation();
            opts.reason = reason;
            assert!(view_transition_capture_allowed(true, &opts));
        }
    }

    #[test]
    fn a_cookie_that_went_away_or_changed_before_the_response_discards() {
        let h = |s: &str| Some(s.to_string());
        assert!(cookies_survive(&None, &None));
        assert!(cookies_survive(&h("a=1; b=2"), &h("a=1; b=2")));
        // The response's own Set-Cookie adds one.
        assert!(cookies_survive(&h("a=1"), &h("a=1; b=2")));
        assert!(cookies_survive(&None, &h("a=1")));
        // A logout, a cleared jar, a changed value.
        assert!(!cookies_survive(&h("a=1"), &None));
        assert!(!cookies_survive(&h("a=1; b=2"), &h("b=2")));
        assert!(!cookies_survive(&h("a=1"), &h("a=2")));
    }

    #[test]
    fn only_the_initiator_document_itself_claims_its_prerender() {
        let opts = script_navigation();
        assert!(names_initiator_document(&opts, 1, Some("http://a.test")));
        // Another document of the same origin (a second window, a same-origin frame).
        assert!(!names_initiator_document(&opts, 2, Some("http://a.test")));
        // Another origin.
        assert!(!names_initiator_document(&opts, 1, Some("http://b.test")));
        assert!(!names_initiator_document(&opts, 1, None));
        // A navigation that names no document, or no origin.
        let mut anonymous = script_navigation();
        anonymous.initiator_document = None;
        assert!(!names_initiator_document(&anonymous, 1, Some("http://a.test")));
        let mut nobody = script_navigation();
        nobody.initiator_origin = None;
        assert!(!names_initiator_document(&nobody, 1, None));
    }

    #[test]
    fn an_opaque_other_origin_or_other_isolation_document_takes_no_old_state() {
        // The activated document's side: `lends_old_state` (a sandboxed response's opaque origin, another
        // origin, another Document-Isolation-Policy).
        assert!(crate::lends_old_state("http://a.test", false, "http://a.test", Some(0), 0));
        assert!(!crate::lends_old_state("null", true, "http://a.test", Some(0), 0));
        assert!(!crate::lends_old_state("http://a.test", true, "http://a.test", Some(0), 0));
        assert!(!crate::lends_old_state("http://b.test", false, "http://a.test", Some(0), 0));
        assert!(!crate::lends_old_state("http://a.test", false, "http://a.test", Some(1), 0));
    }
}
