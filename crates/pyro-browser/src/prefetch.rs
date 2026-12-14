//! Speculation-rules prefetch (WICG nav-speculation "prefetch"): the driver that turns a
//! document's `prefetch` rules into fetches, the prefetch cache that keeps their responses, and
//! the claim a later navigation makes on one so that it does not touch the network again.
//!
//! # The driver
//! `Browser::speculation_changed` (`speculation_rules`; the document-rules lane calls it too when
//! links or the pointer changed what is active) calls [`Browser::prefetch_rules_changed`] for a
//! TOP-LEVEL document (Chrome ignores the rules of nested documents). Each time it reads both
//! candidate sources again: the `Immediate` candidates of `speculation_candidates` (list rules;
//! the others wait for the pointer) and all of `document_rule_candidates` (document rules, and
//! the list rules' hover / pointerdown candidates once reached). Each candidate without a
//! prefetch yet starts one; a document starts a URL once (a claimed, failed or expired prefetch
//! is not started again unless its candidates went away and came back). The request's
//! `Sec-Speculation-Tags` lists the tags of every candidate that asked for the URL
//! ([`tag_header`]); the net client sends it on the hops to the initiator's site only.
//! A rule set that is removed takes its prefetches with it (unless another rule asks for the
//! URL), and a document that went away or was replaced takes all of its (`sweep_prefetches`, run
//! after every task). A candidate is NOT prefetched when
//! - the initiator or the URL is not potentially trustworthy (https, or localhost): a prefetch
//!   from or to a plain http page is never made;
//! - the URL has credentials, or only differs from the document's URL by a fragment (that is a
//!   same-document navigation; the document's own URL without a fragment is prefetchable: a
//!   navigation to it, but not a reload, uses it);
//! - the rule `requires: ["anonymous-client-ip-when-cross-origin"]` and the URL is cross-origin
//!   (it needs a proxy this browser has not);
//! - the URL is cross-site and the effective referrer policy (the rule's, else the document's) is
//!   not `strict-origin-when-cross-origin` or stricter (`no-referrer`, `same-origin`,
//!   `strict-origin`): a cross-site request must not leak a path;
//! - the URL is cross-site and a service worker would handle a navigation to it (a same-site
//!   one goes through the worker's `fetch` event, see below); or the same document already has
//!   it (prefetched or in flight).
//!
//! # Service workers
//! A same-site prefetch of a URL in a service worker's scope is a navigation-kind request that
//! goes through the worker's `fetch` event (`loader`): `Sec-Purpose` is in the request's headers,
//! `clientId` is the initiating document's client and `resultingClientId` is empty (the prefetch
//! makes no client). The worker sees `redirect: "manual"`, so a redirect response (the network's
//! or a synthetic one) makes the prefetch fail; a redirect of an unrouted prefetch into a worker's
//! scope fails it too (`PrefetchRedirectStop`). A navigation to such a URL claims a same-site
//! prefetch without reaching the worker again.
//!
//! # The request
//! A [`ResourceKind::Document`] navigation request carrying [`Purpose::Prefetch`]: `Sec-Purpose:
//! prefetch` (on every redirect hop), `Sec-Fetch-Dest: document`, `Sec-Fetch-Mode: navigate`, no
//! `Sec-Fetch-User`, the navigation `Accept`, the initiator document's URL as referrer under the
//! rule's `referrer_policy` (else the document's), cookies and client hints as a navigation of
//! the same site has them. A CROSS-SITE prefetch sends no cookies and no non-default client hints,
//! and is not made at all when the jar holds a cookie a navigation to the URL would send (Chrome:
//! its credential-less response must not stand in for a logged-in page); a claim checks again, as
//! cookies may have appeared since, and drops the entry. The cookies its response sets are not
//! stored: the entry keeps them (`pyro_net::DeferredCookies`), a navigation that uses the response
//! applies them to the jar, and a dropped entry takes them with it.
//! It goes through the context's HTTP cache like any navigation (a fresh cached response answers
//! it, and its response is stored) but its result is kept in this cache, not in the HTTP cache's
//! hands: a response that is not 2xx is dropped, never served.
//!
//! # Interception and overrides
//! Nothing is prefetched, and no entry answers a navigation, while the page's context has an
//! interceptor (`Fetch.enable`, routes, mocks), is offline, or the page or context disables the
//! cache or overrides the user agent, language or extra headers
//! ([`Browser::prefetch_bypassed`], checked at both ends so an override set after the prefetch
//! counts): the navigation then goes through the net client, which applies them and reports it.
//! A navigation that does use a prefetch reports `Network.requestWillBeSent`, `responseReceived`
//! (`fromPrefetchCache: true`) and `loadingFinished` itself (`Browser::deliver_prefetched`).
//!
//! # The cache and the claim
//! One cache per [`Browser`], entries tagged with their browsing context; an entry is usable
//! once, by a navigation of the same context started by the document that asked for it, in the
//! page that asked or in a popup its `window.open` made (another tab at the same URL cannot) (matched
//! by the document's URL: the `Referer` source of the navigation), of the top-level frame, with
//! GET, never a reload or a history traversal (Chrome does not serve those from it), to the
//! requested URL (the first one of a redirect chain: a navigation to a URL in the middle of the
//! chain, or redirected to the prefetched URL, does not match), through [`NoVarySearch`]
//! equivalence (the rule's `expects_no_vary_search` hint while the response is pending, the
//! response's own `No-Vary-Search` after). A ready entry answers the navigation as a task; a
//! pending one is joined (the navigation waits for it, then gets its response, or goes to the
//! network when the prefetch fails or is not 2xx). The navigation's timing is rebased on the
//! navigation (`deliveryType` `navigational-prefetch`). An entry expires after five minutes;
//! `Clear-Site-Data` naming `"prefetchCache"` or `"cache"` (`NetClient::prefetch_cache_cleared_since`)
//! drops the origin's entries, in flight ones included. At most [`MAX_ENTRIES`] live, and
//! [`MAX_PER_DOCUMENT`] of one document; a body over [`MAX_BODY_BYTES`] fails the prefetch and
//! a document's ready entries keep at most [`MAX_DOCUMENT_BYTES`] of body together. Entries are
//! swept when a task ends, when their page closes (`dispose_page`) and when a navigation commits
//! (`commit_document`: the document that asked is gone).
//!
//! # Known gap: response headers of a cross-site prefetch
//! Only `Set-Cookie` of a cross-site response waits for the navigation's commit. The other headers
//! that change browser state on arrival (`Accept-CH`, `NEL`, `Use-As-Dictionary`,
//! `Clear-Site-Data`) take effect at prefetch time, as for any fetch; Chrome's isolated context
//! defers them. A page can make another site set those for the user before any navigation;
//! deferring them needs the client to collect them per request, like `DeferredCookies`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pyro_net::http;
use pyro_net::nvs::NoVarySearch;
use pyro_net::{DeferredCookies, ReferrerPolicy};
use url::Url;

use crate::frames::FrameKey;
use crate::loader::{PrefetchRedirectHop, PrefetchedHead, Purpose, ResourceCancellation};
use crate::speculation_tags::tag_header;
use crate::speculation_rules::{Action, Candidate, Eagerness, Requirement, RuleSetId, SpeculationChange};
use crate::{Browser, ContextId, FetchRequest, NavigateOpts, PageId, Resource, ResourceKind};

/// How long a prefetch may wait for its navigation.
const TTL: Duration = Duration::from_secs(300);
/// The most prefetches alive at once; past it the oldest unclaimed one goes.
const MAX_ENTRIES: usize = 64;
/// The most prefetches one document keeps (in flight or ready) at once: a candidate past it is
/// not started until one is used or dropped. Chrome limits speculative prefetches per document
/// too (50 for the eager rules, 2 for the others).
const MAX_PER_DOCUMENT: usize = 50;
/// At most this many new candidates one pass over a document's rules evaluates (the rest wait for
/// the next change), and at most this many URLs are remembered as attempted across documents:
/// a rule's `urls` list has no limit of its own.
const MAX_CONSIDERED_PER_PASS: usize = 2 * MAX_PER_DOCUMENT;
const MAX_ATTEMPTED: usize = 4096;
/// The largest response body a prefetch keeps: a larger one fails the prefetch (the loader's
/// `max_body`), so a navigation fetches it itself.
pub(crate) const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
/// The most body bytes the ready prefetches of one document hold together: a response that does
/// not fit is dropped when it arrives (unless a navigation already waits for it).
const MAX_DOCUMENT_BYTES: usize = 20 * 1024 * 1024;

/// What a navigation that joined a pending prefetch is given: the response (rebased on the
/// navigation), or `None` when the prefetch failed, was not usable for the navigation's URL, or
/// was cleared, and the navigation must fetch.
pub(crate) type Waiter = Box<dyn FnOnce(&mut Browser, Option<Prefetched>)>;

/// A prefetched response: what the navigation commits, and the response head it reports to the
/// Network domain (`Network.responseReceived` with `fromPrefetchCache`).
pub(crate) struct Prefetched {
    pub resource: Resource,
    pub head: pyro_net::ResponseHead,
    /// What happens when a navigation that used the response commits, and not before (a
    /// navigation that is superseded, blocked or fails after claiming the response has no effect).
    pub activation: Activation,
}

/// The effects of using a prefetched response, applied at the commit of the navigation that
/// claimed it ([`Browser::prefetch_committed`]).
pub(crate) struct Activation {
    pub context: ContextId,
    /// The `Set-Cookie` headers of a cross-site response, for the context's jar.
    pub cookies: Vec<pyro_net::DeferredCookie>,
    /// The activation beacon: the `On-Prefetch-Activation` URL (https, resolved against the
    /// response's own URL) and the response's origin.
    pub beacon: Option<(Url, String)>,
}

/// Speculation Rules "activation beacon": the `On-Prefetch-Activation` header of the response
/// `head`, resolved against the URL the response came from (not the URL a navigation later
/// commits under), when it names an https URL without credentials: an https document's prefetch
/// must not make the browser reach an http (mixed or private-network) target.
fn activation_beacon(head: &pyro_net::ResponseHead) -> Option<(Url, String)> {
    let value = head.headers.get("on-prefetch-activation")?.to_str().ok()?;
    let url = head.url.join(value.trim()).ok()?;
    (url.scheme() == "https" && url.username().is_empty() && url.password().is_none()).then(|| (url, head.url.origin().ascii_serialization()))
}

enum State {
    /// In flight. `waiter`: a navigation (to this URL) took it and waits.
    Pending { waiter: Option<(Url, Waiter)>, cancel: Option<ResourceCancellation> },
    Ready(Prefetched),
}

impl State {
    fn claimed(&self) -> bool {
        matches!(self, State::Pending { waiter: Some(_), .. })
    }
}

struct Entry {
    id: u64,
    context: ContextId,
    /// The top-level document that asked: its page and loader id (an entry dies with it) and its
    /// URL without fragment (what a navigation it starts names it by).
    page: PageId,
    initiator_loader: String,
    initiator_doc: Option<u64>,
    initiator: Url,
    /// The URL is of another site than the initiator: the request carried no cookies, so the
    /// response may only stand in for a navigation of a user who has none for it.
    cross_site: bool,
    /// A service worker controlled the URL when the prefetch started, so its response came through
    /// the worker's `fetch` event. A navigation uses it only while the worker still controls the
    /// URL: a prefetch made before the worker was registered never reached it (and one made
    /// through a worker that is gone may hold a response only that worker could make).
    via_worker: bool,
    /// The `Set-Cookie` headers of a cross-site response, kept out of the jar until a navigation
    /// claims the entry (then applied to its context's jar) and dropped with it otherwise.
    cookies: Arc<DeferredCookies>,
    /// Where the loader leaves the response head.
    head: Arc<PrefetchedHead>,
    set: RuleSetId,
    /// The requested URL without fragment: the only one a navigation matches, up to `nvs`.
    url: Url,
    /// The variance responses to `url` are matched under: the rule's hint until the response says.
    nvs: NoVarySearch,
    /// Recorded redirect hops with optional `Cookie-Indices` snapshots.
    hops: Vec<PrefetchRedirectHop>,
    /// `Cookie-Indices` snapshot of the final response, when `Vary: Cookie` + `Cookie-Indices` was sent.
    cookie_indices: Option<Vec<(String, Option<String>)>>,
    started: Instant,
    state: State,
}

/// A ready prefetch whose redirect hop `Cookie-Indices` changed and is re-validating the redirect
/// chain before deciding whether the cached final response can still be served.
struct PendingRevalidation {
    id: u64,
    page: PageId,
    context: ContextId,
    entry_url: Url,
    via_worker: bool,
    hops_tail: Vec<PrefetchRedirectHop>,
    cookie_indices: Option<Vec<(String, Option<String>)>>,
    prefetched: Prefetched,
    referrer: Option<String>,
    referrer_policy: pyro_net::ReferrerPolicy,
    origin: Option<String>,
    target: Option<Url>,
    waiter: Option<Waiter>,
}

/// The prefetched responses of a browser (see the module header).
#[derive(Default)]
pub(crate) struct PrefetchCache {
    entries: Vec<Entry>,
    next_id: u64,
    /// The prefetches each document started, by (page, loader id, URL without fragment), kept
    /// after their entry is gone (claimed, failed, expired): a rule set change must not start
    /// the same fetch again. A URL whose candidates went away is forgotten.
    attempted: HashSet<(PageId, String, String)>,
    /// Claimed responses by the loader id of the navigation that claimed them, until it commits
    /// ([`Browser::prefetch_committed`]); the oldest go when it never does.
    activations: Vec<(String, Activation)>,
    /// Prefetches re-validating stale `Cookie-Indices` redirect hops while a navigation waits.
    revalidations: Vec<PendingRevalidation>,
    /// Preload status updates (`pending`, `ready`, `success`, `failure`) awaiting CDP delivery.
    events: Vec<(PageId, String, &'static str)>,
}

impl PrefetchCache {
    fn push_event(&mut self, page: PageId, url: &Url, status: &'static str) {
        if self.events.len() >= 256 {
            self.events.remove(0);
        }
        self.events.push((page, url.to_string(), status));
    }
}

/// Returns true when the response's `Vary` header includes `cookie` (case-insensitive).
fn vary_includes_cookie(headers: &http::HeaderMap) -> bool {
    headers.get_all(http::header::VARY).iter().any(|v| {
        v.to_str()
            .ok()
            .is_some_and(|s| s.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("cookie")))
    })
}

/// Parses a `Cookie-Indices` header (RFC 8941 List of Strings) when `Vary: Cookie` is present.
/// Returns `None` when absent, `Vary: Cookie` is missing, or the syntax is invalid.
pub(crate) fn parse_cookie_indices(headers: &http::HeaderMap) -> Option<Vec<String>> {
    if !vary_includes_cookie(headers) {
        return None;
    }
    let raw_values: Vec<&str> = headers.get_all("cookie-indices").iter().filter_map(|v| v.to_str().ok()).collect();
    if raw_values.is_empty() {
        return None;
    }
    let joined = raw_values.join(", ");
    let mut names = Vec::new();
    let bytes = joined.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            return None;
        }
        i += 1;
        let mut s = String::new();
        let mut closed = false;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => {
                    i += 1;
                    if i >= bytes.len() {
                        return None;
                    }
                    s.push(bytes[i] as char);
                    i += 1;
                }
                b'"' => {
                    closed = true;
                    i += 1;
                    break;
                }
                b => {
                    if !(0x20..=0x7e).contains(&b) {
                        return None;
                    }
                    s.push(b as char);
                    i += 1;
                }
            }
        }
        if !closed {
            return None;
        }
        if !names.contains(&s) {
            names.push(s);
        }
        // Skip optional SFV parameters (up to next comma) and comma.
        while i < bytes.len() && bytes[i] != b',' {
            if bytes[i] == b'"' {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        }
    }
    Some(names)
}

/// Captures cookie values listed by `Cookie-Indices` for a prefetch hop or final response.
pub(crate) fn snapshot_cookie_indices(
    net: &pyro_net::NetClient,
    url: &Url,
    headers: &http::HeaderMap,
    cross_site: bool,
) -> Option<Vec<(String, Option<String>)>> {
    let names = parse_cookie_indices(headers)?;
    if cross_site {
        Some(names.into_iter().map(|n| (n, None)).collect())
    } else {
        Some(net.cookie_indices_values(url, &names))
    }
}

fn cookie_indices_match(net: &pyro_net::NetClient, url: &Url, recorded: &[(String, Option<String>)]) -> bool {
    if recorded.is_empty() {
        return true;
    }
    let names: Vec<String> = recorded.iter().map(|(n, _)| n.clone()).collect();
    net.cookie_indices_values(url, &names) == recorded
}

/// What a navigation got from the cache.
pub(crate) enum Claim {
    /// The response, already rebased on the navigation.
    Ready(Prefetched),
    /// An entry still in flight: join it with [`Browser::prefetch_wait`]. The navigation's start,
    /// which the response's timing is rebased on.
    Pending(u64, Instant),
}

/// The navigation to `nav` is served the response of a prefetch made for `entry_url`: the document
/// commits at the URL the user navigated to (`location.href`, `document.URL`, the navigation
/// entry's name), not at the URL the prefetch fetched, when a `No-Vary-Search` header made them
/// equivalent. A prefetch that was redirected keeps its final URL (the navigation follows the
/// redirect chain). The navigation's own fragment is kept. A response made through a service
/// worker is never a redirect (the worker saw `redirect: "manual"`; a response it made for another
/// URL, `respondWith(fetch(otherUrl))`, does not rename the document either).
fn serve_at(prefetched: &mut Prefetched, entry_url: &Url, nav: &str, via_worker: bool) {
    let (Ok(nav), Ok(fetched)) = (Url::parse(nav), Url::parse(&prefetched.resource.url)) else { return };
    if !via_worker && without_fragment(fetched) != *entry_url {
        return;
    }
    prefetched.resource.url = nav.to_string();
    prefetched.head.url = nav.clone();
    if let Some(report) = prefetched.resource.timing.as_mut() {
        report.url = nav.to_string();
    }
}

/// The candidates a pass over `candidates` looks at, each with the tags of every rule that asked
/// for its URL (the first request carries them all): one per distinct URL (without fragment) that
/// `is_attempted` does not know, at most [`MAX_CONSIDERED_PER_PASS`] of them and none once
/// `attempted` URLs are [`MAX_ATTEMPTED`]. Linear in `candidates`: the tags are grouped once.
fn plan_pass<'a>(
    candidates: &'a [Candidate],
    is_attempted: impl Fn(&Url) -> bool,
    attempted: usize,
) -> Vec<(&'a Candidate, Vec<Option<String>>)> {
    let mut tags: HashMap<Url, Vec<Option<String>>> = HashMap::new();
    for c in candidates {
        let key = without_fragment(c.url.clone());
        tags.entry(key).or_default().extend(c.tags());
    }
    let mut room = MAX_ATTEMPTED.saturating_sub(attempted).min(MAX_CONSIDERED_PER_PASS);
    let mut plan = Vec::new();
    for c in candidates {
        if room == 0 {
            break;
        }
        let key = without_fragment(c.url.clone());
        // Taking the entry out also drops the later candidates of the same URL.
        let Some(tags) = tags.remove(&key) else { continue };
        if is_attempted(&key) {
            continue;
        }
        room -= 1;
        plan.push((c, tags));
    }
    plan
}

/// `url` without its fragment.
pub(crate) fn without_fragment(mut url: Url) -> Url {
    url.set_fragment(None);
    url
}

/// Whether a cross-site prefetch may go out under `policy`: only policies that never put a path
/// in a cross-site `Referer` (the default and stricter ones).
fn cross_site_policy_ok(policy: ReferrerPolicy) -> bool {
    matches!(
        policy,
        ReferrerPolicy::NoReferrer
            | ReferrerPolicy::SameOrigin
            | ReferrerPolicy::StrictOrigin
            | ReferrerPolicy::StrictOriginWhenCrossOrigin
    )
}

/// Whether `resource` may answer a navigation: a 2xx response (a prefetch's 3xx were followed,
/// 4xx and 5xx are never served) from a trustworthy final URL, and not a download.
fn usable(resource: &Resource) -> bool {
    (200..300).contains(&resource.status)
        && Url::parse(&resource.url).is_ok_and(|u| pyro_net::cookies::is_trustworthy(&u))
        && !resource.content_disposition.as_deref().is_some_and(|d| d.trim_start().to_ascii_lowercase().starts_with("attachment"))
}

/// Navigation Timing of a prefetched response as the navigation sees it: the fetch is the
/// navigation's, started at `start`, with no connection behind it and each later step no earlier
/// than the navigation (a response that arrived before it has `connectEnd`, `requestStart` and
/// `responseStart` all at `start`; one still to come keeps its own `responseStart`, and a redirect
/// chain's last hop its own start). `deliveryType` says `navigational-prefetch`.
pub(crate) fn rebase_timing(resource: &mut Resource, start: Instant) {
    let Some(report) = resource.timing.as_mut() else { return };
    report.start = start;
    report.end = report.end.max(start);
    let Some(response) = report.response.as_mut() else { return };
    response.prefetched = true;
    let timing = &mut response.timing;
    let not_before = |at: Option<Instant>| Some(at.map_or(start, |at| at.max(start)));
    timing.start = Some(start);
    timing.fetch_start = not_before(timing.fetch_start);
    timing.request_start = not_before(timing.request_start);
    timing.response_start = not_before(timing.response_start);
    timing.connection = None;
}

impl PrefetchCache {
    fn find(&self, id: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    /// The body bytes the ready entries of `entry`'s document hold.
    fn ready_bytes(&self, entry: &Entry) -> usize {
        self.entries
            .iter()
            .filter(|e| e.page == entry.page && e.initiator_loader == entry.initiator_loader)
            .map(|e| match &e.state {
                State::Ready(prefetched) => prefetched.resource.body.len(),
                State::Pending { .. } => 0,
            })
            .sum()
    }

    /// Makes room for one more: the oldest entry no navigation waits on goes.
    fn make_room(&mut self) {
        while self.entries.len() >= MAX_ENTRIES {
            let at = self.entries.iter().position(|e| !e.state.claimed()).unwrap_or(0);
            self.entries.remove(at);
        }
    }
}

impl Browser {
    /// The candidates a prefetch starts for now: the immediate ones of the list rules
    /// (`speculation_candidates`: the others wait for the pointer) and every candidate the
    /// document rules and the pointer made active (`document_rule_candidates`: all of them
    /// eligible now), of the `prefetch` action.
    fn prefetch_candidates(&self, page: FrameKey) -> Vec<Candidate> {
        let mut candidates: Vec<Candidate> =
            self.speculation_candidates(page).into_iter().filter(|c| c.eagerness == Eagerness::Immediate).collect();
        candidates.extend(self.document_rule_candidates(page));
        candidates.retain(|c| c.action == Action::Prefetch);
        candidates
    }

    /// A rule set was added to or removed from `page`'s document (`Browser::speculation_changed`;
    /// document-rule and pointer changes arrive as `Added` too). Whatever the change, both
    /// candidate sources are read again and each candidate that has no prefetch yet starts one.
    pub(crate) fn prefetch_rules_changed(&mut self, page: FrameKey, change: SpeculationChange) {
        // A page still prerendering starts nothing: its rule sets are read at its activation.
        if page.child.is_some() || self.page(page.page).is_some_and(|p| p.prerender.is_some()) {
            return;
        }
        let Some(loader) = self.doc(page).map(|d| d.main_frame.loader_id.0.clone()) else { return };
        let candidates = self.prefetch_candidates(page);
        if let SpeculationChange::Removed(set) = change {
            self.prefetch_rule_set_removed(page, &loader, set, &candidates);
        }
        // Nothing to do for a document at its limit or under an override that keeps prefetches
        // from being made (checked once, before any per-candidate work).
        if self.prefetch_bypassed(page.page) || self.document_prefetches(page.page, &loader) >= MAX_PER_DOCUMENT {
            return;
        }
        let plan = {
            let attempted = &self.prefetches.attempted;
            plan_pass(&candidates, |url| attempted.contains(&(page.page, loader.clone(), url.to_string())), attempted.len())
        };
        for (candidate, tags) in plan {
            if self.document_prefetches(page.page, &loader) >= MAX_PER_DOCUMENT {
                break;
            }
            // Every candidate a pass looks at is looked at once per document, started or not (an
            // ineligible one would be judged again by each rule change otherwise).
            self.prefetches.attempted.insert((page.page, loader.clone(), without_fragment(candidate.url.clone()).to_string()));
            self.start_prefetch_of(page, candidate, tag_header(&tags));
        }
    }

    /// The prefetches of the document `loader` of `page` that are in the cache.
    fn document_prefetches(&self, page: PageId, loader: &str) -> usize {
        self.prefetches.entries.iter().filter(|e| e.page == page && e.initiator_loader == loader).count()
    }

    /// The rule set `removed` left `page`'s document: its prefetches are cancelled and no longer
    /// usable (a navigation already waiting on one keeps it), except those another rule still
    /// asks for, which belong to that rule's set now. (Removing a rule from a set that stays
    /// registered does not come here: the set's script text changing is no removal.)
    fn prefetch_rule_set_removed(&mut self, page: FrameKey, loader: &str, removed: RuleSetId, candidates: &[Candidate]) {
        let still: HashMap<Url, RuleSetId> = candidates.iter().map(|c| (without_fragment(c.url.clone()), c.set)).collect();
        let mut forgotten = Vec::new();
        self.prefetches.entries.retain_mut(|e| {
            if e.initiator_loader != loader || e.set != removed || e.state.claimed() {
                return true;
            }
            match still.get(&e.url) {
                Some(&set) => {
                    e.set = set;
                    true
                }
                None => {
                    forgotten.push(e.url.to_string());
                    false
                }
            }
        });
        for url in forgotten {
            self.prefetches.attempted.remove(&(page.page, loader.to_owned(), url));
        }
    }

    /// Starts the prefetch `candidate` of `page`'s (top-level) document asks for, unless it is
    /// not eligible (see the module header) or the document made it already. `tags`: the
    /// `Sec-Speculation-Tags` value of the rules that asked for the URL.
    pub(crate) fn start_prefetch_of(&mut self, page: FrameKey, candidate: &Candidate, tags: Option<String>) {
        let Some(frame) = self.doc(page).map(|d| d.main_frame.clone()) else { return };
        let Some(loader) = self.loader_for(page) else { return };
        let Some(context) = self.page(page.page).map(|p| p.context) else { return };
        if self.prefetch_bypassed(page.page) {
            return;
        }
        // The document's URL as it is now (a `pushState` changed it), which a navigation it starts
        // names as its referrer.
        let Some(document_url) = self.document_url_of(page) else { return };
        let initiator = without_fragment(document_url.clone());
        if !pyro_net::cookies::is_trustworthy(&candidate.url) {
            self.prefetches.push_event(page.page, &candidate.url, "failure");
            return;
        }
        let mut url = candidate.url.clone();
        if !url.username().is_empty() || url.password().is_some() {
            self.prefetches.push_event(page.page, &url, "failure");
            return;
        }
        let has_fragment = url.fragment().is_some();
        url.set_fragment(None);
        // A link that only adds a fragment to the document's URL navigates within the document.
        if has_fragment && url == initiator {
            return;
        }
        let cross_origin = url.origin() != document_url.origin();
        if cross_origin && candidate.requires.contains(&Requirement::AnonymousClientIpWhenCrossOrigin) {
            self.prefetches.push_event(page.page, &url, "failure");
            return;
        }
        let cross_site = pyro_net::cookies::partition_key(&url) != pyro_net::cookies::partition_key(&document_url);
        let policy = candidate
            .referrer_policy
            .or_else(|| frame.page_dom.as_ref().map(|d| d.referrer_policy()))
            .unwrap_or_default();
        if cross_site && !cross_site_policy_ok(policy) {
            self.prefetches.push_event(page.page, &url, "failure");
            return;
        }
        // A same-site prefetch of a URL a service worker controls goes through its `fetch` event
        // (`loader`); a cross-site one is not made (Chrome: it would reach the worker without
        // the initiator's credentials context).
        let via_worker = self.navigation_service_worker_controls(page.page, &url);
        if cross_site && via_worker {
            self.prefetches.push_event(page.page, &url, "failure");
            return;
        }
        // Chrome refuses a cross-site prefetch of a URL the user has cookies for: its response,
        // made without them, would be served to a navigation that sends them.
        if cross_site && self.prefetch_has_cookies(context, &[&url]) {
            self.prefetches.push_event(page.page, &url, "failure");
            return;
        }
        self.sweep_prefetches();
        // The initiating document's Content Security Policy and Connection-Allowlist govern the
        // request as they do a `<link rel=prefetch>` (destination `prefetch`: `default-src` or any
        // fetch directive that allows it; a violation is reported at the document), and the guard
        // checks each redirect hop. A blocked candidate is dropped (it stays attempted).
        let csp = match frame.page_dom.as_ref() {
            Some(dom) => {
                let check = pyro_net::csp::CspRequest::new(url.clone(), pyro_net::csp::RequestDest::Prefetch);
                match pyro_webapi::csp::check_request(dom, check, None) {
                    Ok(guard) => guard,
                    Err(_) => {
                        self.prefetches.push_event(page.page, &url, "failure");
                        return;
                    }
                }
            }
            None => None,
        };
        self.prefetches.make_room();
        let cookies = Arc::new(DeferredCookies::default());
        let head = Arc::new(PrefetchedHead::default());
        let id = self.prefetches.next_id;
        self.prefetches.next_id += 1;
        let nvs = candidate.expects_no_vary_search.as_deref().map(NoVarySearch::parse).unwrap_or_default();
        self.prefetches.entries.push(Entry {
            id,
            context,
            page: page.page,
            initiator_loader: frame.loader_id.0.clone(),
            initiator_doc: frame.page_dom.as_ref().map(|d| d.id()),
            initiator,
            cross_site,
            via_worker,
            cookies: cookies.clone(),
            head: head.clone(),
            set: candidate.set,
            url: url.clone(),
            nvs,
            started: Instant::now(),
            hops: Vec::new(),
            cookie_indices: None,
            state: State::Pending { waiter: None, cancel: None },
        });
        let nav_tags: Vec<String> = candidate.tags().into_iter().flatten().collect();
        if let Some(d) = self.doc(page) {
            d.nav.record_navigation(
                "prefetch",
                candidate.url.to_string(),
                candidate.declared_eagerness,
                (!nav_tags.is_empty()).then_some(nav_tags),
            );
        }
        let request = FetchRequest {
            accept_signature: None,
            ch_width: None,
            integrity: None,
            csp,
            required_csp: None,
            required_connection_allowlist: None,
            // The page's document asked for it: a prefetch is never a navigation nobody started.
            initiator_origin: Some(frame.origin.clone()),
            purpose: Some(Purpose::Prefetch { cross_site, initiator_site: pyro_net::cookies::partition_key(&document_url), tags, cookies, head }),
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url: url.to_string(),
            kind: ResourceKind::Document,
            page: page.page,
            referrer: frame.navigation_referrer(),
            referrer_policy: Some(policy),
            frame_id: None,
            loader_id: None,
            crossorigin: None,
            initiator: None,
            module: None,
            part: None,
            initiator_url: None,
        };
        self.prefetches.push_event(page.page, &url, "pending");
        // Redirect hops the guard refused are reported at the document when the fetch ends.
        let reporting = request.csp.clone().zip(frame.page_dom.clone());
        let cancel = loader.fetch_cancellable(
            self,
            request,
            Box::new(move |b, result| {
                if let Some((guard, dom)) = &reporting {
                    pyro_webapi::csp::report_guard(dom, Some(guard), None);
                }
                b.prefetch_finished(id, result)
            }),
        );
        match self.prefetches.find(id).map(|at| &mut self.prefetches.entries[at].state) {
            Some(State::Pending { cancel: slot, .. }) => *slot = cancel,
            // It went away meanwhile (cleared, expired): the transport stops with the handle.
            _ => drop(cancel),
        }
    }

    /// The URL of `page`'s current document (`location.href`).
    fn document_url_of(&self, page: FrameKey) -> Option<Url> {
        Url::parse(&self.doc(page)?.nav.url()).ok()
    }

    /// Drops the entries that expired, whose browsing context is gone, or whose document is no
    /// longer its page's (an entry belongs to the document that asked), but not one a navigation
    /// waits on.
    pub(crate) fn sweep_prefetches(&mut self) {
        if self.prefetches.entries.is_empty() && self.prefetches.attempted.is_empty() {
            return;
        }
        let attempted = std::mem::take(&mut self.prefetches.attempted);
        self.prefetches.attempted = attempted
            .into_iter()
            .filter(|(page, loader, _)| self.doc(FrameKey::from(*page)).is_some_and(|d| d.main_frame.loader_id.0 == *loader))
            .collect();
        let now = Instant::now();
        let keep: Vec<bool> = self
            .prefetches
            .entries
            .iter()
            .map(|e| {
                e.state.claimed()
                    || (now.saturating_duration_since(e.started) < TTL
                        && self.contexts.iter().any(|c| c.id == e.context)
                        && self.doc(FrameKey::from(e.page)).is_some_and(|d| d.main_frame.loader_id.0 == e.initiator_loader))
            })
            .collect();
        let mut keep = keep.into_iter();
        self.prefetches.entries.retain(|_| keep.next().unwrap_or(true));
    }

    /// Whether a service worker would take a navigation to `url` (its fetch event is not given
    /// prefetches here, and a navigation it handles never uses one).
    fn navigation_service_worker_controls(&self, page: PageId, url: &Url) -> bool {
        let probe = pyro_net::Request::get(url.clone(), pyro_net::Destination::Document);
        crate::loader::service_worker_route(self, page, &probe, true).is_some()
    }

    /// Whether `Clear-Site-Data` named the prefetch cache for the origins of `urls` in `context`
    /// since `since`.
    pub(crate) fn prefetch_cleared(&self, context: ContextId, since: Instant, urls: &[&Url]) -> bool {
        let Some(net) = self.context_net(context) else { return false };
        urls.iter().any(|u| net.prefetch_cache_cleared_since(&u.origin().ascii_serialization(), since))
    }

    /// Whether something that acts on this page's requests is on, so a stored response must
    /// neither be made nor stand in for a navigation (it would not see it): request interception
    /// (`Fetch.enable`, routes, mocks), offline, a disabled cache, extra headers, or a user agent or
    /// language override, of the page or of its context. The simplest sound rule: any of them is
    /// on now, at the prefetch and at the claim, so an override set since the prefetch counts.
    pub(crate) fn prefetch_bypassed(&self, page: PageId) -> bool {
        let Some(state) = self.page(page) else { return true };
        let defaults = &state.request_defaults;
        state.cache_disabled
            || !state.extra_http_headers.is_empty()
            || state.user_agent_override.is_some()
            || defaults.cache_disabled
            || !defaults.extra_headers.is_empty()
            || defaults.user_agent.is_some()
            || defaults.accept_language.is_some()
            || defaults.client_hints.is_some()
            || self.context_net(state.context).is_some_and(|net| net.alters_requests())
    }

    /// Whether the cookie jar of `context` holds a cookie a navigation to any of `urls` would
    /// send (see `NetClient::has_cookies_for`).
    fn prefetch_has_cookies(&self, context: ContextId, urls: &[&Url]) -> bool {
        let Some(net) = self.context_net(context) else { return false };
        urls.iter().any(|u| net.has_cookies_for(u))
    }

    /// The navigation `loader` of `page` that claimed a prefetched response is about to be served
    /// it: remembers what its commit applies.
    pub(crate) fn prefetch_claimed(&mut self, loader: &str, activation: Activation) {
        const MAX_UNCOMMITTED: usize = 16;
        if self.prefetches.activations.len() >= MAX_UNCOMMITTED {
            self.prefetches.activations.remove(0);
        }
        self.prefetches.activations.push((loader.to_owned(), activation));
    }

    /// The navigation `loader` of `page` committed the document: the effects of the prefetched
    /// response it used apply now: its cross-site cookies are stored and its activation beacon is
    /// sent (credentials only for a same-origin target, no referrer).
    pub(crate) fn prefetch_committed(&mut self, page: FrameKey, loader: &str) {
        let Some(at) = self.prefetches.activations.iter().position(|(l, _)| l == loader) else { return };
        let (_, activation) = self.prefetches.activations.remove(at);
        if let Some(net) = self.context_net(activation.context) {
            net.apply_deferred_cookies(&activation.cookies);
        }
        let Some((url, origin)) = activation.beacon else { return };
        let Some(state) = self.page(page.page) else { return };
        let Some(net) = self.context_net(state.context) else { return };
        let mut req = pyro_net::Request::get(url, pyro_net::Destination::Beacon);
        req.credentials = pyro_net::Credentials::SameOrigin;
        req.origin = Some(origin);
        req.referrer = None;
        req.defaults = state.request_defaults.clone();
        req.top_level_site = pyro_net::cookies::partition_key(&req.url);
        net.fetch(req, Box::new(|_| {}));
    }

    /// The prefetch `id` got its result.
    fn prefetch_finished(&mut self, id: u64, result: Result<Resource, String>) {
        let Some(at) = self.prefetches.find(id) else { return };
        let mut entry = self.prefetches.entries.remove(at);
        let State::Pending { waiter, cancel } = std::mem::replace(&mut entry.state, State::Pending { waiter: None, cancel: None }) else {
            return;
        };
        if let Some(cancel) = cancel {
            cancel.disarm();
        }
        // The response's `No-Vary-Search` replaces the rule's hint.
        // Only the response of the requested URL itself defines its variance: the final response of
        // a redirect chain is another resource's (possibly another origin's) and says nothing about
        // which queries of the first URL are the same page. After a redirect the match is exact.
        let nvs = result
            .as_ref()
            .ok()
            .filter(|r| Url::parse(&r.url).is_ok_and(|u| without_fragment(u) == entry.url))
            .and_then(|r| r.no_vary_search.clone())
            .unwrap_or_default();
        let head_state = entry.head.take_state();
        let head = head_state.head;
        let hops = head_state.hops;
        let final_cookies = head_state.final_cookies;
        // A response whose head the loader did not keep cannot be reported as the navigation's.
        let resource = result.ok().filter(usable).filter(|r| {
            let final_url = Url::parse(&r.url).ok();
            let mut urls = vec![&entry.url];
            urls.extend(final_url.as_ref());
            // A cross-site response was made without cookies: not for a user who has some now.
            !self.prefetch_cleared(entry.context, entry.started, &urls) && !(entry.cross_site && self.prefetch_has_cookies(entry.context, &urls))
        });
        let beacon = head.as_ref().and_then(activation_beacon);
        let resource = resource
            .zip(head)
            .map(|(resource, head)| Prefetched { resource, head, activation: Activation { context: entry.context, cookies: Vec::new(), beacon } });
        match (waiter, resource) {
            (Some((target, waiter)), resource) => {
                if resource.is_some() {
                    self.prefetches.push_event(entry.page, &entry.url, "ready");
                }
                let cookies_ok = self.context_net(entry.context).is_none_or(|net| {
                    let final_ok = final_cookies.as_ref().is_none_or(|rec| {
                        let url = resource
                            .as_ref()
                            .and_then(|r| Url::parse(&r.resource.url).ok())
                            .unwrap_or_else(|| entry.url.clone());
                        cookie_indices_match(&net, &url, rec)
                    });
                    let hops_ok = hops.iter().all(|h| h.cookies.as_ref().is_none_or(|rec| cookie_indices_match(&net, &h.from, rec)));
                    final_ok && hops_ok
                });
                // The navigation joined under the hint: the response may not allow its URL.
                let resource = resource
                    .filter(|_| cookies_ok && nvs.equivalent(&entry.url, &without_fragment(target.clone())));
                // The cross-site response's cookies go to the jar when the navigation commits.
                let resource = resource.map(|mut r| {
                    serve_at(&mut r, &entry.url, target.as_str(), entry.via_worker);
                    r.activation.cookies = entry.cookies.take();
                    r
                });
                self.prefetches.push_event(
                    entry.page,
                    &entry.url,
                    if resource.is_some() { "success" } else { "failure" },
                );
                waiter(self, resource);
            }
            (None, Some(resource)) if self.prefetches.ready_bytes(&entry) + resource.resource.body.len() <= MAX_DOCUMENT_BYTES => {
                self.prefetches.push_event(entry.page, &entry.url, "ready");
                entry.nvs = nvs;
                entry.hops = hops;
                entry.cookie_indices = final_cookies;
                entry.state = State::Ready(resource);
                self.prefetches.entries.insert(at.min(self.prefetches.entries.len()), entry);
            }
            // Nothing usable, or over the document's budget.
            (None, _) => {
                self.prefetches.push_event(entry.page, &entry.url, "failure");
            }
        }
    }

    /// The prefetch a navigation of `page` to `opts.url` may use (see the module header), taken
    /// out of the cache: its response, or an entry in flight to join.
    pub(crate) fn claim_prefetch(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        history: crate::HistoryHandling,
    ) -> Option<Claim> {
        if page.child.is_some() || opts.post.is_some() || opts.cdp_request_id.is_some() || self.prefetches.entries.is_empty() {
            return None;
        }
        let context = self.page(page.page)?.context;
        if self.prefetch_bypassed(page.page) {
            return None;
        }
        let started = Instant::now();
        self.sweep_prefetches();
        // The navigation's referrer source is the initiator document's URL (a popup's is its
        // opener's); reloads and history traversals carry the history entry's saved referrer, so
        // they match by `initiator_document` (the document of the `Location` or `History` that
        // started them).
        let is_history_or_reload = matches!(history, crate::HistoryHandling::Reload | crate::HistoryHandling::Traverse);
        let initiator = (!is_history_or_reload)
            .then(|| opts.referrer.as_deref().and_then(|s| Url::parse(s).ok()).map(without_fragment))
            .flatten();
        let initiator_doc = opts.initiator_document;
        if initiator.is_none() && initiator_doc.is_none() {
            return None;
        }
        let target = without_fragment(Url::parse(&opts.url).ok()?);
        if !pyro_net::cookies::is_trustworthy(&target) {
            return None;
        }
        // A service worker that controls the URL answers a navigation for itself, but only a
        // same-site prefetch made through that worker may stand in for that.
        let controlled = self.navigation_service_worker_controls(page.page, &target);
        let site = |u: &Url| pyro_net::cookies::partition_key(u);
        // The page that asked: the navigating page itself, or the page whose `window.open` made it
        // (a popup navigates with its creator's document as the source). Another tab at the
        // initiator's URL is not.
        let creator = self.page(page.page).and_then(|p| p.popup_creator);
        let matching = |e: &Entry| {
            let initiator_matches = match (&initiator, initiator_doc) {
                (Some(url), _) => e.initiator == *url,
                (None, Some(doc)) => e.initiator_doc == Some(doc),
                (None, None) => false,
            };
            e.context == context
                && (e.page == page.page || creator == Some(e.page))
                && initiator_matches
                && !e.state.claimed()
                && e.nvs.equivalent(&e.url, &target)
                && controlled == e.via_worker
                && (!controlled || site(&e.initiator) == site(&e.url))
        };
        // The entry of exactly this URL first, else one the variance makes equivalent.
        let at = self
            .prefetches
            .entries
            .iter()
            .position(|e| matching(e) && e.url == target)
            .or_else(|| self.prefetches.entries.iter().position(|e| matching(e)))?;
        let entry = &self.prefetches.entries[at];
        if self.prefetch_cleared(entry.context, entry.started, &[&entry.url]) {
            let removed = self.prefetches.entries.remove(at);
            self.prefetches.push_event(removed.page, &removed.url, "failure");
            return None;
        }
        // Cookies may have appeared since the prefetch was made without them (cross-site): the
        // entry is dropped and the navigation goes to the network.
        if entry.cross_site {
            let mut urls = vec![&entry.url];
            let final_url = match &entry.state {
                State::Ready(prefetched) => Url::parse(&prefetched.resource.url).ok(),
                State::Pending { .. } => None,
            };
            urls.extend(final_url.as_ref());
            if self.prefetch_has_cookies(entry.context, &urls) {
                let removed = self.prefetches.entries.remove(at);
                self.prefetches.push_event(removed.page, &removed.url, "failure");
                return None;
            }
        }
        if let State::Pending { .. } = entry.state {
            return Some(Claim::Pending(entry.id, started));
        }
        // Check `Cookie-Indices` on the final response and any redirect hops.
        let net = self.context_net(entry.context);
        let mismatched_hop = if let Some(net) = &net {
            let final_url = match &entry.state {
                State::Ready(prefetched) => Url::parse(&prefetched.resource.url).ok().unwrap_or_else(|| entry.url.clone()),
                State::Pending { .. } => entry.url.clone(),
            };
            if entry
                .cookie_indices
                .as_ref()
                .is_some_and(|rec| !cookie_indices_match(net, &final_url, rec))
            {
                let removed = self.prefetches.entries.remove(at);
                self.prefetches.push_event(removed.page, &removed.url, "failure");
                return None;
            }
            entry.hops.iter().position(|h| {
                h.cookies
                    .as_ref()
                    .is_some_and(|rec| !cookie_indices_match(net, &h.from, rec))
            })
        } else {
            None
        };
        let entry = self.prefetches.entries.remove(at);
        let State::Ready(mut prefetched) = entry.state else { return None };
        // The cookies of a cross-site response wait for the commit of the navigation that uses it
        // (an interrupted or blocked navigation must not store a site's cookies).
        prefetched.activation.cookies = entry.cookies.take();
        if let Some(idx) = mismatched_hop {
            let id = entry.id;
            self.prefetches.revalidations.push(PendingRevalidation {
                id,
                page: entry.page,
                context: entry.context,
                entry_url: entry.url,
                via_worker: entry.via_worker,
                hops_tail: entry.hops[idx..].to_vec(),
                cookie_indices: entry.cookie_indices,
                prefetched,
                referrer: opts.referrer.clone(),
                referrer_policy: opts.referrer_policy.unwrap_or_default(),
                origin: opts.initiator_origin.clone(),
                target: None,
                waiter: None,
            });
            return Some(Claim::Pending(id, started));
        }
        self.prefetches.push_event(entry.page, &entry.url, "success");
        rebase_timing(&mut prefetched.resource, started);
        serve_at(&mut prefetched, &entry.url, &opts.url, entry.via_worker);
        Some(Claim::Ready(prefetched))
    }

    /// Gives the navigation to `target` that claimed the pending prefetch `id` its waiter (it
    /// runs when the prefetch finishes, with the response if it may serve `target`).
    pub(crate) fn prefetch_wait(&mut self, id: u64, target: Url, waiter: Waiter) {
        if let Some(pos) = self.prefetches.revalidations.iter().position(|r| r.id == id) {
            self.prefetches.revalidations[pos].target = Some(target);
            self.prefetches.revalidations[pos].waiter = Some(waiter);
            self.revalidate_next_hop(id, 0);
            return;
        }
        if let Some(at) = self.prefetches.find(id) {
            if let State::Pending { waiter: slot, .. } = &mut self.prefetches.entries[at].state {
                *slot = Some((target, waiter));
                return;
            }
        }
        // It finished or went away in between (not within one task): nothing to wait for.
        self.scheduler().post(pyro_runtime::TaskSource::Networking, move |b| waiter(b, None));
    }

    fn complete_revalidation(&mut self, id: u64, outcome: Option<Prefetched>) {
        let Some(pos) = self.prefetches.revalidations.iter().position(|r| r.id == id) else { return };
        let reval = self.prefetches.revalidations.remove(pos);
        self.prefetches.push_event(
            reval.page,
            &reval.entry_url,
            if outcome.is_some() { "success" } else { "failure" },
        );
        if let Some(waiter) = reval.waiter {
            waiter(self, outcome);
        }
    }

    /// Drains pending speculation-rules prefetch status updates for CDP `Preload.prefetchStatusUpdated`.
    pub fn take_prefetch_events(&mut self) -> Vec<(PageId, String, &'static str)> {
        std::mem::take(&mut self.prefetches.events)
    }

    fn revalidate_next_hop(&mut self, id: u64, idx: usize) {
        let Some(pos) = self.prefetches.revalidations.iter().position(|r| r.id == id) else { return };
        let (context, req_opt, from_url, empty_hops) = {
            let reval = &self.prefetches.revalidations[pos];
            if reval.hops_tail.is_empty() {
                (reval.context, None, None, true)
            } else if let Some(hop) = reval.hops_tail.get(idx) {
                let mut req = pyro_net::Request::get(hop.from.clone(), pyro_net::Destination::Document);
                req.mode = pyro_net::RequestMode::Navigate;
                req.credentials = pyro_net::Credentials::Include;
                req.redirect = pyro_net::RedirectMode::Manual;
                req.origin = reval.origin.clone();
                req.top_level_site = pyro_net::cookies::partition_key(&hop.from);
                req.referrer = reval.referrer.as_deref().and_then(|s| Url::parse(s).ok());
                req.referrer_policy = reval.referrer_policy;
                (reval.context, Some(req), Some(hop.from.clone()), false)
            } else {
                (reval.context, None, None, false)
            }
        };
        if empty_hops {
            self.complete_revalidation(id, None);
            return;
        }
        let Some(net) = self.context_net(context).cloned() else {
            self.complete_revalidation(id, None);
            return;
        };
        let Some((req, from_url)) = req_opt.zip(from_url) else {
            // Reached end of redirect tail: check the final response's `Cookie-Indices`.
            let mut reval = self.prefetches.revalidations.remove(pos);
            let final_ok = reval.cookie_indices.as_ref().is_none_or(|rec| {
                let url = Url::parse(&reval.prefetched.resource.url).unwrap_or_else(|_| reval.entry_url.clone());
                cookie_indices_match(&net, &url, rec)
            });
            let outcome = final_ok.then(|| {
                if let Some(target) = &reval.target {
                    serve_at(&mut reval.prefetched, &reval.entry_url, target.as_str(), reval.via_worker);
                }
                reval.prefetched
            });
            if let Some(waiter) = reval.waiter {
                waiter(self, outcome);
            }
            return;
        };
        let handle = self.loop_handle();
        let head_slot: std::sync::Arc<std::sync::Mutex<Option<pyro_net::ResponseHead>>> = Default::default();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        net.fetch(
            req,
            Box::new(move |ev| match ev {
                pyro_net::ResponseEvent::Response(h) => {
                    *head_slot.lock().unwrap() = Some(h);
                }
                pyro_net::ResponseEvent::Finished { .. } => {
                    if done.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    let redirected_to = head_slot.lock().unwrap().take().and_then(|h| {
                        let status = h.status.as_u16();
                        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                            return None;
                        }
                        let loc = h.headers.get(http::header::LOCATION)?.to_str().ok()?;
                        from_url.join(loc).ok()
                    });
                    let _ = handle.post(move |b: &mut Browser| {
                        b.finish_hop_revalidation(id, idx, redirected_to);
                    });
                }
                pyro_net::ResponseEvent::Failed(_) => {
                    if done.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    let _ = handle.post(move |b: &mut Browser| {
                        b.complete_revalidation(id, None);
                    });
                }
                _ => {}
            }),
        );
    }

    fn finish_hop_revalidation(&mut self, id: u64, idx: usize, redirected_to: Option<Url>) {
        let Some(pos) = self.prefetches.revalidations.iter().position(|r| r.id == id) else { return };
        let expected_to = self.prefetches.revalidations[pos].hops_tail.get(idx).map(|h| &h.to);
        if expected_to.is_some() && redirected_to.as_ref() == expected_to {
            self.revalidate_next_hop(id, idx + 1);
        } else {
            self.complete_revalidation(id, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_site_prefetch_needs_a_policy_that_leaks_no_path() {
        assert!(cross_site_policy_ok(ReferrerPolicy::StrictOriginWhenCrossOrigin));
        assert!(cross_site_policy_ok(ReferrerPolicy::NoReferrer));
        assert!(cross_site_policy_ok(ReferrerPolicy::StrictOrigin));
        assert!(!cross_site_policy_ok(ReferrerPolicy::UnsafeUrl));
        assert!(!cross_site_policy_ok(ReferrerPolicy::OriginWhenCrossOrigin));
        assert!(!cross_site_policy_ok(ReferrerPolicy::NoReferrerWhenDowngrade));
    }

    #[test]
    fn a_huge_rule_list_is_planned_in_bounded_work() {
        let candidates: Vec<Candidate> = (0..100_000)
            .map(|i| Candidate {
                set: RuleSetId(0),
                action: Action::Prefetch,
                url: Url::parse(&format!("https://a.test/{}#f", i % 70_000)).unwrap(),
                eagerness: Eagerness::Immediate,
                declared_eagerness: Eagerness::Immediate,
                referrer_policy: None,
                tag: Some("t".into()),
                set_tag: None,
                requires: Vec::new(),
                expects_no_vary_search: None,
                target_hint: None,
                form_submission: false,
            })
            .collect();
        let calls = std::cell::Cell::new(0usize);
        let plan = plan_pass(&candidates, |_| { calls.set(calls.get() + 1); false }, 0);
        // Work is bounded by the cap, not by the list (counts, not time).
        assert_eq!(plan.len(), MAX_CONSIDERED_PER_PASS);
        assert_eq!(calls.get(), MAX_CONSIDERED_PER_PASS);
        // A document at the attempted bound plans nothing.
        assert!(plan_pass(&candidates, |_| false, MAX_ATTEMPTED).is_empty());
        // Tags of one URL are grouped (the duplicates of /0 are i = 0 and 70000).
        assert_eq!(plan[0].1.len(), 2);
    }

    #[test]
    fn fragments_are_not_part_of_a_prefetch() {
        let url = Url::parse("https://a.test/p?x=1#frag").unwrap();
        assert_eq!(without_fragment(url).as_str(), "https://a.test/p?x=1");
    }

    #[test]
    fn an_entry_expires_and_the_cache_is_bounded() {
        let mut cache = PrefetchCache::default();
        let now = Instant::now();
        for id in 0..(MAX_ENTRIES as u64 + 3) {
            cache.make_room();
            cache.entries.push(Entry {
                id,
                context: ContextId(0),
                page: PageId(1),
                initiator_loader: String::new(),
                initiator_doc: None,
                initiator: Url::parse("https://a.test/").unwrap(),
                cross_site: false,
                via_worker: false,
                cookies: Default::default(),
                head: Default::default(),
                set: RuleSetId(0),
                url: Url::parse("https://a.test/x").unwrap(),
                nvs: NoVarySearch::default(),
                hops: Vec::new(),
                cookie_indices: None,
                started: now,
                state: State::Pending { waiter: None, cancel: None },
            });
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
        // The oldest were evicted.
        assert_eq!(cache.entries[0].id, 3);
        assert!(cache.entries.iter().all(|e| now.saturating_duration_since(e.started) < TTL));
    }

    #[test]
    fn cookie_indices_parses_sfv_list_with_vary_cookie() {
        let mut h = http::HeaderMap::new();
        assert_eq!(parse_cookie_indices(&h), None);
        h.insert("cookie-indices", "\"vary1\", \"vary2\"".parse().unwrap());
        assert_eq!(parse_cookie_indices(&h), None);
        h.insert("vary", "Accept-Encoding, Cookie".parse().unwrap());
        assert_eq!(parse_cookie_indices(&h), Some(vec!["vary1".into(), "vary2".into()]));
    }
}
