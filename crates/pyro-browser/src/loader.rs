//! Document loading: fetch → parse → scripts → DOMContentLoaded → load.
//!
//! Script handling follows HTML "prepare the script element" for
//! parser-inserted scripts (classification by `pyro_dom::Dom::script_info`):
//! * inline classic: runs immediately (parser-blocking);
//! * external classic, no async/defer: parser-blocking fetch;
//! * external classic `defer`, and non-async module scripts: run in document
//!   order after parsing, before `DOMContentLoaded`;
//! * `async` (classic or module): run when ready, before `load`;
//! * import maps: merged into the realm's map when reached;
//! * `nomodule` classic scripts and data blocks: not executed.
//!
//! Scripts the parser did not insert (`appendChild`, `cloneNode`, a `src` set
//! while connected) arrive as `ResourceKind::Script` resource events and go
//! through `Browser::script_event`: inline classic scripts run at the drain,
//! external classic ones join the set of scripts that execute as soon as
//! possible (independently of parsing and of the deferred list), and modules
//! fetch their graph and run when ready. External and module script elements
//! get `load`/`error` events.
//!
//! Deviations: JSC fetches the module graph during evaluation, not before
//! it, so a module counts as run (for the next deferred script,
//! `DOMContentLoaded` and `load`) when its evaluation promise settles or,
//! pending on a top-level await, once the realm has no module fetch in flight
//! after a task (`Browser::execute_module`). A script-inserted script is prepared when the inserting script returns (a
//! parser-run script) or at the end of the inserting task (a handler or a
//! timer), instead of inside the DOM call that inserted it. A module
//! element's `load` fires when it counts as run and its evaluation promise
//! has not rejected by then, `error` when it rejected (also for an
//! evaluation error).
//!
//! DOM lifecycle and currentScript are wired through pyro-webapi. Iframe/image
//! resources are separate loader work; linked stylesheets are handled by
//! `stylesheets`.

use crate::frames::FrameKey;
use crate::{Browser, HistoryHandling, LoaderId, NavigateOpts, PageEvent, PageId};
use pyro_webapi::coep_report::{obtain_embedder, obtain_embedder_policy};
use pyro_dom::parse::{DocumentParser, DomRef, ParseStep};
use pyro_dom::script::ScriptKind;
use pyro_dom::NodeId;
use pyro_js::{JsError, ModuleFetcher, ModuleRequest, ModuleType, Persistent, Realm};
use pyro_runtime::TaskSource;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

/// `PYRO_TRACE_MODULES=1`: one stderr line per step of every ES
/// module fetch (requested, task started, loaded, handed to the engine), to
/// find an `import()` that never settles in a real application.
pub(crate) fn trace_modules() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("PYRO_TRACE_MODULES").is_ok_and(|v| v == "1"))
}

macro_rules! module_trace {
    ($($arg:tt)*) => {
        if trace_modules() {
            eprintln!("pyro: module {:.3} {}", trace_epoch().elapsed().as_secs_f64() * 1e3, format_args!($($arg)*));
        }
    };
}

fn trace_epoch() -> std::time::Instant {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *T0.get_or_init(std::time::Instant::now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Document,
    Script,
    ModuleScript,
    Stylesheet,
    Iframe,
    Image,
    /// A `<link rel=icon>` favicon fetch (`Sec-Fetch-Dest: empty`, `no-cors`, CSP `img-src`).
    Icon,
    /// A web font (a renderer's `@font-face` source).
    Font,
    /// An `<audio>` element's media resource.
    Audio,
    /// A `<video>` element's media resource.
    Video,
    /// An HTML text track resource.
    Track,
    /// A hyperlink download (`<a download>`).
    Download,
    /// An `<object>` element's data (destination "object").
    Object,
    /// An `<embed>` element's `src` (destination "embed").
    Embed,
    /// An SVG `<image>`'s `href`, fetched for its `load`/`error` events (no destination of its own).
    SvgImage,
    /// A `<link rel=preload as=fetch>` (destination "", CORS mode).
    Fetch,
    /// A `<link rel=preconnect>` / Early Hints `preconnect`: warms a TCP+TLS connection to the
    /// target origin without sending an HTTP request.
    Preconnect,
    /// A `<link rel=prefetch>`: destination "" (`Sec-Fetch-Dest: empty`), initiator "prefetch"
    /// (CSP: `default-src`, as Chrome), no-cors unless the link has `crossorigin`. Low
    /// priority, never speculated, and it does not delay the document's load event.
    Prefetch,
    /// A compression dictionary (`<link rel=compression-dictionary>`, a `Link` header): destination
    /// "compression-dictionary" (`Sec-Fetch-Dest: empty`), CORS mode, credentials by the link's
    /// `crossorigin` ("same-origin" without one), CSP `connect-src`. Fetched after the document's
    /// load event, never speculated.
    Dictionary,
    /// A `Speculation-Rules` header's rule set: destination "speculationrules"
    /// (`Sec-Fetch-Dest: speculationrules`), CORS mode, same-origin credentials, never speculated.
    SpeculationRules,
    /// A `<script type="webbundle">` bundle fetch (`Sec-Fetch-Dest: webbundle`, CORS mode).
    WebBundle,
    /// `<template for="..." src="...">` external partial update fragment.
    Template { stream: bool },
}

/// What a request is for beyond its kind: a request that says so in `Sec-Purpose`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Purpose {
    /// A speculation-rules prefetch of a document (nav-speculation "prefetch"): a
    /// [`ResourceKind::Document`] navigation request (`Sec-Fetch-Dest: document`, mode `navigate`)
    /// that says `Sec-Purpose: prefetch` and has no `Sec-Fetch-User`. `cross_site`: its initiator
    /// is another site, so it carries no cookies and no non-default client hints. Its result goes
    /// to the initiator document's prefetch cache (`crate::prefetch`), never to a frame. `tags`:
    /// the `Sec-Speculation-Tags` value (`crate::speculation_tags::tag_header`) the net client
    /// sends on each hop to the initiator's site.
    /// `cookies`: where the `Set-Cookie` headers of a cross-site prefetch's responses go instead
    /// of the jar (`pyro_net::Request::deferred_cookies`): the cache entry applies them when a
    /// navigation uses the response and drops them with the entry.
    /// `head`: where the loader leaves the final response's head, which a navigation that uses
    /// the prefetch reports to the Network domain (`Browser::deliver_prefetched`).
    Prefetch {
        cross_site: bool,
        /// The initiator document's site (`pyro_net::cookies::partition_key`): no redirect hop of
        /// the prefetch may leave it (`pyro_net::PrefetchRedirectStop::site_bound`).
        initiator_site: Option<String>,
        tags: Option<String>,
        cookies: std::sync::Arc<pyro_net::DeferredCookies>,
        head: std::sync::Arc<PrefetchedHead>,
    },
    /// Extra metadata carried by a frame navigation request (`isReloadNavigation`,
    /// `isHistoryNavigation`, or a cross-origin iframe delayed during prerendering).
    Navigation {
        reload: bool,
        self_initiated_reload: bool,
        history: bool,
        prerender: bool,
        user_activated: bool,
        client_id: Option<String>,
    },
    /// A `<link rel=prefetch as=...>` hint whose `as` overrides the `Sec-Fetch-Dest` header.
    PrefetchAs(pyro_net::Destination),
}

/// One redirect hop observed while fetching a speculation-rules prefetch, with its
/// `Cookie-Indices` snapshot when `Vary: Cookie` + `Cookie-Indices` was present.
#[derive(Debug, Clone)]
pub(crate) struct PrefetchRedirectHop {
    pub from: pyro_net::Url,
    pub to: pyro_net::Url,
    pub cookies: Option<Vec<(String, Option<String>)>>,
}

#[derive(Debug, Default)]
pub(crate) struct PrefetchedHeadState {
    pub head: Option<pyro_net::ResponseHead>,
    pub hops: Vec<PrefetchRedirectHop>,
    pub final_cookies: Option<Vec<(String, Option<String>)>>,
}

/// The response head and hop metadata of a speculation-rules prefetch, left by the loader for
/// the prefetch cache. Equal and hashed by identity: it is a shared slot, not a value.
#[derive(Debug, Default)]
pub struct PrefetchedHead(std::sync::Mutex<PrefetchedHeadState>);

impl PrefetchedHead {
    fn push_hop(&self, hop: PrefetchRedirectHop) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).hops.push(hop);
    }

    fn finish(&self, head: pyro_net::ResponseHead, final_cookies: Option<Vec<(String, Option<String>)>>) {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        st.head = Some(head);
        st.final_cookies = final_cookies;
    }

    pub(crate) fn take_state(&self) -> PrefetchedHeadState {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl PartialEq for PrefetchedHead {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for PrefetchedHead {}

impl std::hash::Hash for PrefetchedHead {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(self, state);
    }
}

#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub parser_priority: bool,
    /// Whether this resource is render-blocking for Resource Timing `renderBlockingStatus`.
    pub render_blocking: bool,
    /// Body and content type of a form POST (`None`: GET).
    pub post: Option<(Vec<u8>, String)>,
    pub url: String,
    pub kind: ResourceKind,
    pub page: PageId,
    pub referrer: Option<String>,
    /// The request's own referrer policy (a `referrerpolicy` attribute,
    /// `rel=noreferrer`, a navigation's initiator); `None`: the policy of
    /// the document of `frame_id`.
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    pub frame_id: Option<String>,
    pub loader_id: Option<String>,
    /// HTML crossorigin attribute (absent uses the resource default).
    pub crossorigin: Option<String>,
    /// The request's credentials mode when set by its initiator rather than an attribute (a
    /// worklet's module graph); wins over the one `crossorigin` implies.
    pub credentials: Option<pyro_net::Credentials>,
    /// Resource Timing: the `initiatorType` of the requesting document's
    /// entry for this fetch (`None`: no entry, as for a document's own
    /// navigation or a renderer's fetch). An iframe's navigation reports to
    /// the parent document.
    pub initiator: Option<pyro_webapi::resource_timing::Initiator>,
    /// Resource Timing `initiatorUrl` override (`None` falls back to document URL).
    pub initiator_url: Option<String>,
    /// The module type of a [`ResourceKind::ModuleScript`] fetch, which
    /// picks its destination: a CSS module is fetched as a style, a JSON
    /// one as `json` (`None`: JavaScript).
    pub module: Option<ModuleType>,
    /// Only part of the body is needed (a media element's headers):
    /// `Resource::partial` says when the body was cut.
    pub part: Option<pyro_webapi::BodyPart>,
    /// The `Accept-Signature` value of a request with Ed25519 integrity metadata (Signature-based
    /// SRI, `pyro_webapi::signature_sri::accept_signature_for`), which the network loader sends.
    pub accept_signature: Option<String>,
    /// Resource width hint in physical pixels (`ceil(source_size * dpr)`), for `Sec-CH-Width`/`Width`.
    pub ch_width: Option<u32>,
    /// The request's raw `integrity` attribute / import-map integrity metadata (`Request.integrity`),
    /// forwarded to `pyro_net::Request::integrity` (visible to service worker `FetchEvent.request`).
    pub integrity: Option<String>,
    /// The CSP guard of a request its initiator checked (`pyro_webapi::csp`): the client
    /// checks each redirect against it. `None`: unchecked, or no policy.
    pub csp: Option<std::sync::Arc<pyro_net::csp::RequestCsp>>,
    /// CSP Embedded Enforcement: the policy a child frame's navigation requires, taken once as the
    /// navigation started (`csp_embedded::requirement`), which the network loader sends as
    /// `Sec-Required-CSP` (on every hop of its redirects). The commit checks the response against
    /// the same snapshot.
    pub required_csp: Option<String>,
    /// Connection-Allowlist embedded enforcement: the allowlist a child frame's navigation requires
    /// (`ca_embedded::requirement`, its container's `connectionallowlist` attribute), which the
    /// network loader sends as `Sec-Required-Connection-Allowlist` (on every hop of its redirects).
    pub required_connection_allowlist: Option<String>,
    /// A navigation's initiator: the serialized origin ("null" when opaque) of the document that started
    /// it (`NavigateOpts::initiator_origin`). `None`: nobody's (the address bar, CDP) and every request that
    /// is not a navigation.
    pub initiator_origin: Option<String>,
    /// `Some`: the request says what it is for in `Sec-Purpose` (see [`Purpose`]).
    pub purpose: Option<Purpose>,
}

impl FetchRequest {
    pub(crate) fn effective_credentials(&self) -> pyro_net::Credentials {
        // HTML CORS settings "No CORS": a no-cors request whose credentials mode is "include"
        // (scripts, stylesheets, images, media, objects, prefetch without `crossorigin`).
        if matches!(
            self.kind,
            ResourceKind::Document
                | ResourceKind::Iframe
                | ResourceKind::Stylesheet
                | ResourceKind::Script
                | ResourceKind::Fetch
                | ResourceKind::Prefetch
                | ResourceKind::Image
                | ResourceKind::Icon
                | ResourceKind::Audio
                | ResourceKind::Video
                | ResourceKind::SvgImage
                | ResourceKind::Object
                | ResourceKind::Embed
        ) && self.crossorigin.is_none()
            && self.credentials.is_none()
        {
            return pyro_net::Credentials::Include;
        }
        self.credentials.unwrap_or_else(|| if self.crossorigin.as_deref().is_some_and(|value| value.eq_ignore_ascii_case("use-credentials")) { pyro_net::Credentials::Include } else { pyro_net::Credentials::SameOrigin })
    }
}

/// Where a `BodyPart` fetch cuts `body` (a prefix of the response body of
/// `total` bytes, if known): the length to keep, if any. `checked` is the
/// size `enough` is next asked at; it doubles past `body`'s length.
fn body_cut(part: &pyro_webapi::BodyPart, body: &[u8], total: Option<u64>, checked: &mut usize) -> Option<usize> {
    if body.len() >= part.limit {
        return Some(part.limit);
    }
    if body.len() < *checked {
        return None;
    }
    while *checked <= body.len() {
        *checked = checked.saturating_mul(2);
    }
    (part.enough)(body, total).then_some(body.len())
}

#[derive(Debug, Clone)]
pub struct Resource {
    /// Final URL after redirects.
    pub url: String,
    pub status: u16,
    /// Lowercased MIME essence (e.g. `text/html`).
    pub mime: String,
    pub charset: Option<String>,
    /// `boundary=...` parameter of a `multipart/*` Content-Type, if any.
    pub multipart_boundary: Option<String>,
    pub body: std::sync::Arc<Vec<u8>>,
    pub immutable_local: bool,
    /// The `Content-Disposition` response header, if any.
    pub content_disposition: Option<String>,
    /// The response carried a `Content-Security-Policy` header (the policy
    /// itself is not enforced; a document delivered with one hides nonces).
    /// pyro: the values of its `Content-Security-Policy` headers joined by `,` (each a policy),
    /// a newline, and those of its `Content-Security-Policy-Report-Only` headers. Only the
    /// Trusted Types directives are acted on (`Dom::set_trusted_types_policies`); other
    /// directives are not enforced.
    pub header_csp: Option<String>,
    /// A navigation's `Allow-CSP-From` response header (its values joined by `, `; empty when one
    /// was not ASCII), which lets an embedder's required policy apply (CSP Embedded Enforcement).
    pub allow_csp_from: Option<String>,
    /// A navigation's `Allow-Connection-Allowlist-From` response header (its values joined by `, `;
    /// empty when one was not ASCII): the opt-in to an embedder's required Connection-Allowlist.
    pub allow_connection_allowlist_from: Option<String>,
    /// The `Refresh` response header (HTML declarative refresh), if any.
    pub refresh: Option<String>,
    /// A document's `Content-Language` response header, if any (its
    /// language when no element or pragma gives one).
    pub content_language: Option<String>,
    /// An image response's `Content-DPR` header value (positive finite number, last value wins).
    pub content_dpr: Option<f64>,
    /// A document's `Last-Modified` response header as Unix milliseconds, if valid
    /// (`document.lastModified`).
    pub last_modified: Option<f64>,
    /// A document's `Reporting-Endpoints` response header, if any, with its `Report-To` header
    /// after a newline (`pyro_webapi::csp_report::pack_reporting_headers`; the endpoints its
    /// reports go to, `PageDom::set_reporting_endpoints`).
    pub reporting_endpoints: Option<String>,
    /// A document's `Connection-Allowlist` and `Connection-Allowlist-Report-Only` response
    /// headers, parsed against its response URL (`response-origin`); `None` without a valid one.
    pub connection_allowlist: Option<std::sync::Arc<pyro_net::connection_allowlist::ConnectionPolicy>>,
    /// A document's `Link` header relations that fetch (`preload`, `modulepreload`, `prefetch`),
    /// started when it commits.
    pub link_fetches: Vec<crate::preload::LinkFetch>,
    /// The response's `Unencoded-Digest` / `Signature` headers and what its signatures cover, kept
    /// for the element's integrity check (`pyro_webapi::signature_sri`); `None` for a response with
    /// neither header.
    pub integrity_headers: Option<Box<pyro_webapi::signature_sri::Facts>>,
    /// A document's `Integrity-Policy` and `Integrity-Policy-Report-Only` response headers, parsed
    /// (`pyro_webapi::integrity_policy`); `None` without one that has an effect.
    pub integrity_policy: Option<std::sync::Arc<pyro_webapi::integrity_policy::IntegrityPolicy>>,
    /// A document navigation's `X-Frame-Options` response header lines joined by `, ` (HTML "get,
    /// decode, and split" reads them as one list; empty lines kept); `None`: no such header. Only the
    /// final response's (a redirect hop's is ignored). `Browser::x_frame_options_block` reads it.
    pub x_frame_options: Option<String>,
    /// A document's `Permissions-Policy` response header, with its `Permissions-Policy-Report-Only`
    /// header after a newline (`pyro_webapi::permissions_policy::pack_headers`; its declared
    /// policy, `PageDom::set_permissions_policy_headers`). The legacy `Feature-Policy` is not read.
    pub permissions_policy: Option<String>,
    /// A document's `Link: <url>; rel="compression-dictionary"` headers, resolved: fetched after
    /// its `load` event.
    pub dictionary_links: Vec<String>,
    /// A top-level document's `Speculation-Rules` header values (one per header line), raw;
    /// `speculation_rules::parse_header_urls` reads them.
    pub speculation_rules: Vec<String>,
    /// A document's `No-Vary-Search` response header (`None`: absent), which the prefetch cache
    /// matches a navigation's URL against (`crate::prefetch`).
    pub no_vary_search: Option<pyro_net::nvs::NoVarySearch>,
    /// True when the response carries `Supports-Loading-Mode: credentialed-prerender`.
    pub credentialed_prerender: bool,
    /// True when the response carries `Supports-Loading-Mode: prerender-cross-origin-frames`.
    pub prerender_cross_origin_frames: bool,
    /// True when the response carries `Cache-Control: no-store`.
    pub cache_control_no_store: bool,
    /// Optional `On-Prefetch-Activation` beacon `(url, origin)` for prerender/prefetch activation.
    pub activation_beacon: Option<(url::Url, String)>,
    /// Optional `Accept-CH` header value on document responses (used by prerender per-page CH cache).
    pub accept_ch: Option<String>,
    /// The response's `Referrer-Policy` header (a document's default policy).
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// A document's response asked for an origin-keyed agent cluster
    /// (`Origin-Agent-Cluster: ?1`, HTML § 7.1.4); honoured only in a secure
    /// context, and only by the first document of its origin in the browsing
    /// context group ([`crate::frames::FrameHost::record_origin_keying`]).
    pub origin_agent_cluster: bool,
    /// A document's response carries `Document-Policy: force-load-at-top`: no scroll to the fragment
    /// or text directive on load.
    pub force_load_at_top: bool,
    /// A document's response carries `Document-Policy: js-profiling` (JS Self-Profiling): its scripts may
    /// construct a `Profiler` (`PageDom::set_js_profiling`).
    pub js_profiling: bool,
    /// Document Policy response headers (`Document-Policy`, `Document-Policy-Report-Only`,
    /// `Require-Document-Policy`) on document responses.
    pub doc_policy: DocumentPolicyHeaders,
    /// A document's `Document-Isolation-Policy` (`pyro_webapi::coep_report::obtain_isolation_policy`): 0 none, 1 `isolate-and-require-corp`,
    /// 2 `isolate-and-credentialless`. Two same-origin documents of different policies are in different
    /// agent clusters: each sees the other as cross-origin (`frames::isolation_of`).
    pub isolation_policy: u8,
    /// The navigation that fetched this really carried the ephemeral cookie jar of a credentialless
    /// frame tree (its request's `RequestDefaults::ephemeral_cookies` was set), as opposed to a frame
    /// whose container was marked `credentialless` only after the request went out. Only then does
    /// `embedder_policy_blocks` skip the embedder-policy check.
    pub ephemeral_jar: bool,
    /// A document's `Cross-Origin-Embedder-Policy` (HTML § 7.1.4 "obtain an embedder policy"):
    /// `unsafe-none` for other kinds and for a local-scheme document, which inherits its creator's
    /// ([`pyro_webapi::csp::InheritedCsp::embedder_policy`]).
    pub embedder_policy: pyro_net::EmbedderPolicy,
    /// The reporting parts of the embedder policies (`report-to`, the report-only policy): kept with the
    /// document next to `embedder_policy`; default for other kinds and a local-scheme document.
    pub embedder_reporting: pyro_net::EmbedderReporting,
    /// A document navigation's Cross-Origin-Opener-Policy per response of its redirect chain, in
    /// order, each with the origin of the response's URL; the last is the committed document's.
    /// Empty: the loader does not say (nothing is enforced).
    pub coop: Vec<CoopResponse>,
    /// A navigation's `Referer` as its last hop sent it (`document.referrer`
    /// of the document it commits; empty: none was sent). `None`: the
    /// loader does not say, and it is computed from the navigation.
    pub sent_referrer: Option<String>,
    /// A navigation's fetch as the network saw it (Navigation Timing of the
    /// document it commits); `None` for other kinds and other loaders.
    pub timing: Option<Box<pyro_webapi::resource_timing::FetchReport>>,
    /// `Some`: `body` is a prefix of the response body, cut as the
    /// request's `part` asked (the transfer stopped there).
    pub partial: Option<pyro_webapi::Partial>,
    /// The response said `X-Content-Type-Options: nosniff`: a style sheet must be `text/css`.
    pub nosniff: bool,
    /// pyro: the response's tainting is "opaque" (Fetch): a no-cors request that reached another
    /// origin at any hop of its redirect chain, even one that ended back at its own origin.
    pub opaque: bool,
    /// Fetch: the response passed a CORS check (`ResponseKind::Cors`, e.g. from a service worker
    /// answering a no-cors request with a CORS response), so it is CORS-same-origin / origin-clean.
    pub cors_same_origin: bool,
}

impl Resource {
    /// Body decoded with the response charset (BOM wins), UTF-8 by default.
    pub fn text(&self) -> String {
        pyro_net::decode_text(&self.body, self.charset.as_deref()).into_owned()
    }

    /// The body as a renderer takes it: a style sheet (`text/css`) decoded as
    /// CSS Syntax decodes one (byte order mark, the response's charset,
    /// `@charset`, then `environment`, the importing sheet's or document's
    /// encoding, which the renderer cannot know) and handed over as UTF-8
    /// behind a byte order mark, which its parser takes over all of those;
    /// any other body as it came.
    pub fn render_body(self, environment: &[impl AsRef<str>]) -> Vec<u8> {
        if !self.mime.eq_ignore_ascii_case("text/css") {
            return std::sync::Arc::unwrap_or_clone(self.body);
        }
        let environment: Vec<&str> = environment.iter().map(AsRef::as_ref).collect();
        let (text, _) = pyro_dom::cssom::decode_stylesheet(&self.body, self.charset.as_deref(), &environment);
        pyro_dom::cssom::stylesheet_utf8_bytes(&text)
    }
}

/// Completion of a fetch, run as a task on the browser thread.
pub type FetchDone = Box<dyn FnOnce(&mut Browser, Result<Resource, String>)>;

/// Fetches resources for pages. Implementations must complete `done`
/// asynchronously (as a later task), never re-entrantly from `fetch`.
pub trait ResourceLoader {
    fn fetch(&self, browser: &mut Browser, request: FetchRequest, done: FetchDone);

    /// Optional cancellation for document-owned resources. Dropping the returned
    /// handle cancels transport; a late completion must still be safe to ignore.
    fn fetch_cancellable(
        &self,
        browser: &mut Browser,
        request: FetchRequest,
        done: FetchDone,
    ) -> Option<ResourceCancellation> {
        self.fetch(browser, request, done);
        None
    }

    /// Optional transport+TLS preconnect without issuing an HTTP request.
    fn preconnect(&self, _browser: &mut Browser, _request: FetchRequest) {}
}

/// Browser-thread cancellation of an in-flight resource. Custom loaders may
/// return this from `fetch_cancellable`; ordinary `fetch` remains unchanged.
pub struct ResourceCancellation(Option<Box<dyn FnOnce()>>);
impl ResourceCancellation {
    pub fn new(cancel: impl FnOnce() + 'static) -> Self {
        Self(Some(Box::new(cancel)))
    }
    pub fn disarm(mut self) {
        self.0.take();
    }
}
impl Drop for ResourceCancellation {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            cancel();
        }
    }
}

impl Browser {
    fn report_resource_delivery(
        &self,
        page: PageId,
        loader: Option<&LoaderId>,
        request: pyro_net::RequestId,
        frontier: pyro_net::NetworkDelivery,
    ) {
        let (Some(page), Some(loader)) = (self.page(page), loader) else { return };
        let observer = self.observer.borrow().clone();
        let reported = crate::reported_page(&self.observer, page.id);
        if let Some(observer) = observer.filter(|_| reported != crate::prerender::SILENT_PAGE) {
            observer.on_network_delivery(reported, page.context, loader, request, frontier);
        }
    }

    /// Stores a completion for an asynchronous fetch; see [`Browser::complete_fetch`].
    pub fn register_completion(&mut self, done: FetchDone) -> u64 {
        let id = self.next_completion_id();
        self.completions.insert(id, done);
        if let Some(cb) = self.pending_part_progress.take() {
            self.part_progress.insert(id, cb);
        }
        id
    }

    pub(crate) fn part_progress(&mut self, id: u64) {
        if let Some(cb) = self.part_progress.get(&id).cloned() {
            cb();
        }
    }

    /// Runs (once) the completion registered under `id`.
    pub fn complete_fetch(&mut self, id: u64, result: Result<Resource, String>) {
        self.part_progress.remove(&id);
        if let Some(done) = self.completions.remove(&id) {
            done(self, result);
        }
    }
}

/// Network-backed loader over `pyro_net::NetClient` (hyper on the I/O thread).
/// Bodies are accumulated on the I/O thread and delivered as one task.
pub struct NetLoader {
    client: pyro_net::NetClient,
}

#[derive(Default)]
pub(crate) struct ReadyResponses(std::collections::HashMap<String, std::collections::BTreeMap<(bool, u64), Result<Resource, String>>>);

impl ReadyResponses {
    fn push(&mut self, document: &str, blocking: bool, id: u64, result: Result<Resource, String>) {
        self.0.entry(document.to_owned()).or_default().insert((!blocking, id), result);
    }

    fn take(&mut self, document: &str) -> Option<(u64, Result<Resource, String>)> {
        let queue = self.0.get_mut(document)?;
        let ((_, id), result) = queue.pop_first()?;
        if queue.is_empty() { self.0.remove(document); }
        Some((id, result))
    }
}

#[cfg(test)]
mod ready_tests {
    #[test]
    fn document_responses_deliver_by_priority_then_issue_order() {
        let mut ready = super::ReadyResponses::default();
        for (document, blocking, id) in [("first", false, 5), ("other", true, 9), ("first", true, 3), ("first", true, 2)] {
            ready.push(document, blocking, id, Err(String::new()));
        }
        let ids: Vec<_> = std::iter::from_fn(|| ready.take("first")).map(|entry| entry.0).collect();
        assert_eq!(ids, [2, 3, 5]);
        assert_eq!(ready.take("other").unwrap().0, 9);
        assert!(ready.0.is_empty());
    }
}

impl NetLoader {
    pub fn new(client: pyro_net::NetClient) -> NetLoader {
        NetLoader { client }
    }

    pub fn client(&self) -> &pyro_net::NetClient {
        &self.client
    }
}

fn prepare_net_request(
    browser: &Browser,
    request: &FetchRequest,
    url: url::Url,
    destination: pyro_net::Destination,
    document: Option<&Rc<pyro_webapi::PageDom>>,
) -> pyro_net::Request {
    let mut req = pyro_net::Request::get(url, destination);
    if matches!(request.purpose, Some(Purpose::PrefetchAs(pyro_net::Destination::Fetch))) {
        req.is_prefetch_as_fetch = true;
    }
    req.parser_priority = request.parser_priority;
    req.csp = request.csp.clone();
    if let Some(integrity) = &request.integrity {
        req.integrity.clone_from(integrity);
    }
    // Signature-based SRI: the request asks for a signature by the keys of its integrity metadata.
    if let Some(value) = request.accept_signature.as_deref().and_then(|v| v.parse().ok()) {
        req.headers.insert(http::header::HeaderName::from_static("accept-signature"), value);
    }
    if let Some(page) = browser.page(request.page) {
        req.defaults = page.request_defaults.clone();
        req.defaults.ch_viewport = Some((page.viewport.width, page.viewport.height));
        // Mixed Content / Upgrade Insecure Requests: the requesting document's state (for a
        // nested navigation the embedding document's); a top-level navigation has none.
        if request.kind != ResourceKind::Document {
            if let Some(d) = document {
                req.defaults.insecure = d.insecure_policy();
                // Its cross-origin embedder policy: a no-cors subresource's response check, and
                // for a nested navigation the embedding document's (HTML § 7.1.4).
                if request.kind == ResourceKind::Iframe {
                    d.apply_embedder_navigation_defaults(&mut req.defaults);
                } else {
                    d.apply_embedder_defaults(&mut req.defaults);
                }
                // Its `<meta http-equiv="Accept-CH">` / `"Delegate-CH"` hints, for this request.
                req.defaults.ch_meta = d.client_hints_meta();
                req.defaults.ch_delegation = pyro_webapi::permissions_policy::client_hint_delegation(d);
                let vp = d.device_viewport();
                req.defaults.ch_viewport = Some((vp.width, vp.height));
                req.defaults.ch_width = request.ch_width;
                if request.kind != ResourceKind::WebBundle {
                    req.defaults.web_bundles = d.web_bundles();
                    req.web_bundle_pin = req.defaults.web_bundles.as_ref().and_then(|wb| wb.pin(&req.url));
                }
            }
            // A credentialless document's requests (and its frames' navigations) use the
            // cookie jar of its anonymous partition, never the normal one. Taken from the frame
            // (its container and ancestors) when the requesting document cannot be resolved: such
            // a request must not fall back to the normal jar.
            req.defaults.ephemeral_cookies = anonymous_cookies(browser, request, document);
            // A credentialless frame's navigation response needs no `Cross-Origin-Resource-Policy`
            // of its own under the embedder's `require-corp` (`embedder_policy_blocks`, which
            // checks `Resource::ephemeral_jar`: the navigation really carried the ephemeral jar).
            if request.kind == ResourceKind::Iframe && req.defaults.ephemeral_cookies.is_some() {
                req.defaults.embedder_policy = pyro_net::EmbedderPolicy::UnsafeNone;
            }
            // Storage Access API: the embedding document's third-party cookie decision (none
            // unless its context has a blocking rule), and for a frame's navigation that keeps
            // the frame's storage access its grant. Without a resolvable document the page's top-level
            // document decides, with no grant (never "no decision").
            req.defaults.cookie_blocking = match document {
                Some(d) => d.cookie_blocking().map(|b| {
                    if request.kind != ResourceKind::Iframe {
                        return b;
                    }
                    std::sync::Arc::new(if keeps_storage_access(browser, request, &req.url) { b.granted_for(&req.url) } else { b.without_grant() })
                }),
                None => browser
                    .page(request.page)
                    .and_then(|p| p.frames.page_dom(crate::frames::FrameKey { page: request.page, child: None }))
                    .and_then(|root| root.cookie_blocking())
                    .map(|b| std::sync::Arc::new(b.without_grant())),
            };
        }
        if request.kind == ResourceKind::Document {
            req.top_level_site = pyro_net::cookies::partition_key(&req.url);
            req.pool_partition = req.top_level_site.clone().or_else(|| Some(format!("opaque-page:{}", request.page.0)));
        } else {
            // Nested navigations use their embedding document. Other
            // resources use the initiating document's complete frame chain.
            req.top_level_site = document.and_then(|d| d.cookie_partition_key());
            req.pool_partition = document.map(|d| {
                if d.has_opaque_origin() || d.main_world_realm().is_some_and(|r| r.origin().is_none()) {
                    d.origin_key()
                } else {
                    d.cookie_partition_key().unwrap_or_else(|| format!("opaque:{}", d.storage_top_id()))
                }
            });
            req.cross_site_ancestor = document.is_none_or(|d| d.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite);
        }
    }
    if matches!(request.kind, ResourceKind::ModuleScript | ResourceKind::Dictionary | ResourceKind::SpeculationRules | ResourceKind::WebBundle) || request.crossorigin.is_some() {
        req.mode = pyro_net::RequestMode::Cors;
    } else if request.kind == ResourceKind::Track {
        req.mode = pyro_net::RequestMode::SameOrigin;
    } else if matches!(request.kind, ResourceKind::Fetch | ResourceKind::Prefetch) {
        // `<link rel=preload as=fetch>` or `<link rel=prefetch>` without `crossorigin`: HTML
        // "create a potential-CORS request" makes it no-cors (even when `PrefetchAs` sets a
        // destination such as `fetch` or `document`), so a service worker may answer with an
        // opaque response, as in Chrome.
        req.mode = pyro_net::RequestMode::NoCors;
    } else if matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe) {
        req.mode = pyro_net::RequestMode::Navigate;
    }
    req.credentials = request.effective_credentials();
    req
}

impl Browser {
    fn fetch_ready(&mut self, priority: Option<(String, bool)>, id: u64, result: Result<Resource, String>) {
        let Some((document, blocking)) = priority else { return self.complete_fetch(id, result) };
        if blocking && !self.ready_responses.0.contains_key(&document) {
            return self.complete_fetch(id, result);
        }
        self.ready_responses.push(&document, blocking, id, result);
        self.scheduler().post(TaskSource::Networking, move |browser| {
            if let Some((id, result)) = browser.ready_responses.take(&document) {
                browser.complete_fetch(id, result);
            }
        });
    }
}

impl ResourceLoader for NetLoader {
    fn fetch(&self, browser: &mut Browser, request: FetchRequest, done: FetchDone) {
        if let Some(cancel) = self.fetch_cancellable(browser, request, done) {
            cancel.disarm();
        }
    }

    fn preconnect(&self, browser: &mut Browser, request: FetchRequest) {
        let Some((request, _done)) = csp_precheck(browser, request, Box::new(|_, _| {})) else { return };
        let Ok(url) = url::Url::parse(&request.url) else { return };
        let document = requesting_document(browser, &request);
        let mut req = prepare_net_request(browser, &request, url, pyro_net::Destination::Other, document.as_ref());
        // An Early Hints preconnect on a top-level navigation targets the pending document's own
        // network partition (its referrer holds the hint-carrying document URL), even before it commits.
        if request.initiator == Some(pyro_webapi::resource_timing::Initiator::EarlyHints) {
            if let Some(top) = request
                .referrer
                .as_deref()
                .and_then(|u| url::Url::parse(u).ok())
                .as_ref()
                .and_then(pyro_net::cookies::partition_key)
            {
                req.top_level_site = Some(top.clone());
                req.pool_partition = Some(top);
                req.cross_site_ancestor = false;
            }
        }
        self.client.preconnect(req);
    }

    fn fetch_cancellable(
        &self,
        browser: &mut Browser,
        request: FetchRequest,
        done: FetchDone,
    ) -> Option<ResourceCancellation> {
        let (request, done) = csp_precheck(browser, request, done)?;
        let id = browser.register_completion(done);
        let handle = browser.loop_handle();
        let url = match url::Url::parse(&request.url) {
            Ok(u) => u,
            Err(e) => {
                let msg = format!("net::ERR_INVALID_URL {}: {e}", request.url);
                browser.scheduler().post(TaskSource::Networking, move |b| b.complete_fetch(id, Err(msg)));
                return None;
            }
        };
        let destination = match request.kind {
            ResourceKind::Document => pyro_net::Destination::Document,
            ResourceKind::Script => pyro_net::Destination::Script,
            ResourceKind::ModuleScript => match request.module {
                Some(ModuleType::Css) => pyro_net::Destination::Style,
                Some(ModuleType::Json) => pyro_net::Destination::Json,
                Some(ModuleType::Text) => pyro_net::Destination::Text,
                _ => pyro_net::Destination::Script,
            },
            ResourceKind::Stylesheet => pyro_net::Destination::Style,
            ResourceKind::Iframe => pyro_net::Destination::Iframe,
            ResourceKind::Image => pyro_net::Destination::Image,
            ResourceKind::Font => pyro_net::Destination::Font,
            ResourceKind::Audio => pyro_net::Destination::Audio,
            ResourceKind::Video => pyro_net::Destination::Video,
            ResourceKind::Track => pyro_net::Destination::Track,
            ResourceKind::Object => pyro_net::Destination::Object,
            ResourceKind::Embed => pyro_net::Destination::Embed,
            ResourceKind::Download => pyro_net::Destination::Other,
            // An SVG `<image href>` is an image request (Chrome: `Sec-Fetch-Dest: image`, `no-cors`), so
            // Opaque Response Blocking judges what its decoder would be given.
            ResourceKind::SvgImage => pyro_net::Destination::Image,
            ResourceKind::Fetch => pyro_net::Destination::Fetch,
            ResourceKind::Preconnect => pyro_net::Destination::Other,
            ResourceKind::Icon => pyro_net::Destination::Other,
            ResourceKind::Prefetch => match request.purpose {
                Some(Purpose::PrefetchAs(dest)) => dest,
                _ => pyro_net::Destination::Prefetch,
            },
            ResourceKind::Dictionary => pyro_net::Destination::CompressionDictionary,
            ResourceKind::SpeculationRules => pyro_net::Destination::SpeculationRules,
            ResourceKind::WebBundle => pyro_net::Destination::WebBundle,
            ResourceKind::Template { .. } => pyro_net::Destination::Script,
        };
        // Resource Timing: the document that gets this fetch's entry.
        let document = requesting_document(browser, &request);
        // A document shown by an `<object>` or `<embed>` is requested with that destination.
        let destination = match (destination, request.kind) {
            (pyro_net::Destination::Iframe, ResourceKind::Iframe) => {
                document.as_deref().and_then(|d| embedding_destination(browser, &request, d)).unwrap_or(destination)
            }
            _ => destination,
        };
        if matches!(
            request.kind,
            ResourceKind::Stylesheet | ResourceKind::Image | ResourceKind::Font | ResourceKind::SvgImage
        ) {
            pyro_webapi::prewarm_fonts_async();
        }
        let early_hints_fetch = request.initiator == Some(pyro_webapi::resource_timing::Initiator::EarlyHints);
        let timed = (!early_hints_fetch).then_some(request.initiator).flatten().zip(document.clone());
        let render_blocking = request.render_blocking;
        let priority = request.loader_id.as_ref().filter(|_| request.parser_priority || request.kind == ResourceKind::Image)
            .map(|document| (document.clone(), request.parser_priority));
        let req = prepare_net_request(browser, &request, url.clone(), destination, document.as_ref());
        let mut req = req;
        if req.url.scheme() == "data" {
            if let Some(frame) = request
                .frame_id
                .as_deref()
                .and_then(|id| browser.page(request.page)?.frames.key_of(id))
            {
                if let Some(pos) = browser.pending_data_urls.iter().position(|(k, u, _)| *k == frame && u == req.url.as_str()) {
                    req.raw_data_url = Some(browser.pending_data_urls.remove(pos).2);
                }
            }
        }
        if req.url.scheme() == "blob" {
            // File API "blob URL store" lookup in the context's store (documents and workers
            // share it): a navigation resolves it (a frame's only within its embedding
            // document's top-level site), any other fetch only for a document of the URL's
            // origin and top-level site; else it fails as a revoked URL.
            req.blob = blob_body(browser, &request, req.url.as_str()).or_else(|| {
                let frame = request
                    .frame_id
                    .as_deref()
                    .and_then(|id| browser.page(request.page)?.frames.key_of(id))?;
                if matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe)
                    && matches!(
                        request.purpose,
                        Some(Purpose::Navigation { reload: true, .. } | Purpose::Navigation { history: true, .. })
                    )
                {
                    if let Some((bytes, mime)) = browser.doc(frame)?.nav.blob_body_for_url(req.url.as_str()) {
                        return Some(pyro_net::BlobBody { bytes, mime });
                    }
                }
                let (bytes, mime) = browser.doc(frame)?.preloads.pending_blob(req.url.as_str())?;
                Some(pyro_net::BlobBody { bytes, mime })
            });
        }
        if !matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe) {
            req.origin = Some(
                request
                    .frame_id
                    .as_deref()
                    .and_then(|id| frame_origin(browser, request.page, id))
                    .unwrap_or_else(|| "null".into()),
            );
        }
        // Who started a navigation (it has no `origin` of its own, and a form POST's `origin` below is the
        // navigated frame's document): `NavigateOpts::initiator_origin`, set from the incumbent document by
        // every navigation a document starts, never derived from the referrer (an opaque or referrer-less
        // document has none). A frame's load nobody's document started (a CDP navigation of it, a traversal)
        // is its embedder's; `None` stays only for a top-level navigation nobody started, the browser's own.
        // Device Bound Session Credentials decide on it who may make a session refresh.
        match request.kind {
            ResourceKind::Iframe => {
                req.initiator_origin = Some(
                    request
                        .initiator_origin
                        .clone()
                        .or_else(|| parent_origin(browser, request.page, request.frame_id.as_deref()))
                        .unwrap_or_else(|| "null".into()),
                );
            }
            ResourceKind::Document => req.initiator_origin = request.initiator_origin.clone(),
            _ => {}
        }
        if request.kind == ResourceKind::Stylesheet {
            req.max_body = Some(crate::stylesheets::MAX_SHEET_BYTES.min(self.client.config().max_body));
        }
        let referrer = request_referrer(browser, &request);
        req.referrer = referrer.referrer;
        req.referrer_policy = referrer.policy;
        // All requests of a speculation-rules prerender's documents (its own, its frames' and its
        // subresources', on every hop) carry `Sec-Purpose: prefetch;prerender`; the first document
        // request also names its tags.
        if let Some(tag) = browser
            .page(request.page)
            .and_then(|p| p.prerender.as_ref())
        {
            req.headers.insert(pyro_net::http::HeaderName::from_static("sec-purpose"), pyro_net::http::HeaderValue::from_static("prefetch;prerender"));
            if request.kind == ResourceKind::Document {
                if let Some(value) = tag.take_tags().and_then(|t| pyro_net::http::HeaderValue::from_str(&t).ok()) {
                    req.headers.insert(pyro_net::http::HeaderName::from_static("sec-speculation-tags"), value);
                }
            }
        }
        // A speculation-rules prefetch says so on every hop (the client keeps a request's headers
        // across redirects); it is not a user's navigation, and cross-site it is credential-less.
        if let Some(Purpose::Prefetch { cross_site, tags, cookies, .. }) = &request.purpose {
            req.headers.insert(pyro_net::http::HeaderName::from_static("sec-purpose"), pyro_net::http::HeaderValue::from_static("prefetch"));
            req.cross_site_prefetch = *cross_site;
            // A speculation prefetch is kept in memory until a navigation uses it: a larger
            // response fails it (the navigation fetches it itself).
            req.max_body = Some(crate::prefetch::MAX_BODY_BYTES.min(self.client.config().max_body));
            req.deferred_cookies = cross_site.then(|| cookies.clone());
            if !*cross_site {
                if let Some(value) = tags.as_deref().and_then(|t| pyro_net::http::HeaderValue::from_str(t).ok()) {
                    req.headers.insert(pyro_net::http::HeaderName::from_static("sec-speculation-tags"), value);
                }
            }
        } else if request.kind == ResourceKind::Prefetch {
            req.headers.insert(pyro_net::http::HeaderName::from_static("sec-purpose"), pyro_net::http::HeaderValue::from_static("prefetch"));
        }
        let prefetch_meta = match &request.purpose {
            Some(Purpose::Prefetch { head, initiator_site, .. }) => Some((head.clone(), initiator_site.clone())),
            _ => None,
        };
        if let Some(Purpose::Navigation { reload, history, prerender, user_activated, client_id, .. }) = &request.purpose {
            req.is_reload_navigation = *reload;
            req.is_history_navigation = *history;
            req.client_id = client_id.clone();
            if *reload {
                req.cache = pyro_net::CacheMode::NoCache;
            }
            req.user_activated = *user_activated;
            if *prerender {
                req.headers.insert(
                    pyro_net::http::HeaderName::from_static("sec-purpose"),
                    pyro_net::http::HeaderValue::from_static("prefetch;prerender"),
                );
            }
        }
        req.is_frame_element = request.kind == ResourceKind::Iframe
            && request.initiator == Some(pyro_webapi::resource_timing::Initiator::Frame);
        req.is_prefetch_as_fetch =
            matches!(request.purpose, Some(Purpose::PrefetchAs(pyro_net::Destination::Fetch)));
        req.is_imageset = request.initiator == Some(pyro_webapi::resource_timing::Initiator::Imageset);
        let part = request.part;
        // HTML "sandboxed downloads browsing context flag": a navigation of a frame sandboxed
        // without `allow-downloads` that turns out to be a download (`Content-Disposition:
        // attachment`) is dropped at its response head, the transfer cancelled: the server never
        // sees the body through (WPT the-iframe-element/iframe_sandbox_*_download_block_downloads).
        let ephemeral_jar = req.defaults.ephemeral_cookies.is_some();
        let downloads_blocked = matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe)
            && request
                .frame_id
                .as_deref()
                .and_then(|id| browser.page(request.page)?.frames.key_of(id))
                .and_then(|key| browser.doc(key))
                .is_some_and(|d| {
                    // A popup's top-level frame takes its creator's flags at each commit, so before
                    // its first one they are the page's `popup_sandbox`.
                    d.main_frame.sandbox.downloads_blocked
                        || (d.main_frame.owner.is_none()
                            && browser.page(request.page).and_then(|p| p.popup_sandbox).is_some_and(|f| f.downloads_blocked))
                });
        if let Some(start) = part.map(|p| p.start) {
            if let Ok(value) = pyro_net::http::HeaderValue::from_str(&format!("bytes={start}-")) {
                req.headers.insert(pyro_net::http::header::RANGE, value);
            }
        }
        if let Some((body, content_type)) = request.post {
            req.method = pyro_net::http::Method::POST;
            req.body = Some(body.into());
            if let Ok(value) = pyro_net::http::HeaderValue::from_str(&content_type) {
                req.headers.insert(pyro_net::http::header::CONTENT_TYPE, value);
            }
            req.origin = request.frame_id.as_deref().and_then(|id| frame_origin(browser, request.page, id));
        }
        // CSP Embedded Enforcement: the snapshot of a child frame's required policy. The client
        // keeps a request's headers on every redirect hop (cross-origin ones drop only
        // `Authorization` and `Cookie`), so each hop sends it.
        if let Some(policy) = request.required_csp.as_deref().filter(|_| request.kind == ResourceKind::Iframe) {
            if let Ok(value) = pyro_net::http::HeaderValue::from_str(policy) {
                req.headers.insert(pyro_net::http::HeaderName::from_static("sec-required-csp"), value);
            }
        }
        // Connection-Allowlist embedded enforcement: the same, `Sec-Required-Connection-Allowlist`.
        if let Some(required) = request.required_connection_allowlist.as_deref().filter(|_| request.kind == ResourceKind::Iframe) {
            if let Ok(value) = pyro_net::http::HeaderValue::from_str(required) {
                req.headers.insert(pyro_net::http::HeaderName::from_static("sec-required-connection-allowlist"), value);
            }
        }
        // Document Policy: advertise `Sec-Required-Document-Policy` for child frame navigations.
        if request.kind == ResourceKind::Iframe {
            let required_dp = request.frame_id.as_deref().and_then(|id| {
                let host = browser.page(request.page)?.frames.clone();
                let key = host.key_of(id)?;
                browser.doc(key)?.nav_required_document_policy.clone()
            });
            if let Some(required_dp) = required_dp {
                if let Ok(value) = pyro_net::http::HeaderValue::from_str(&required_dp) {
                    req.headers.insert(pyro_net::http::HeaderName::from_static("sec-required-document-policy"), value);
                }
            }
        }
        if request.kind == ResourceKind::Iframe {
            // The embedder whose policy the navigation's response is checked for (a nested
            // navigation has no `origin`).
            req.defaults.embedder_origin = parent_origin(browser, request.page, request.frame_id.as_deref());
            // Client Hints: a frame's navigation draws on the main frame's persisted hints only (never the
            // target's own: it is keyed by origin and may hold what the target stored as a top-level site).
            req.defaults.ch_top_origin = browser
                .doc(crate::frames::FrameKey { page: request.page, child: None })
                .map(|d| d.main_frame.origin.clone())
                .filter(|o| o != "null");
        }
        // Client Hints: the `Accept-CH` hints go to a frame whose document will have an origin to speak for,
        // not to a sandboxed one (a `sandbox` without `allow-same-origin`: its documents are opaque) nor to
        // one an opaque-origin document (a CSP-sandboxed page) embeds; the default-on UA hints stay. This
        // fails closed: a navigation whose frame cannot be found is treated as sandboxed, and a nested frame's
        // other requests are held to the same rule.
        if let Some(frame_id) = request.frame_id.as_deref() {
            let key = browser.page(request.page).and_then(|p| p.frames.key_of(frame_id));
            let nested = key.map_or(request.kind == ResourceKind::Iframe, |k| k.child.is_some());
            if nested {
                let sandboxed_frame = key
                    .and_then(|k| browser.doc(k).map(|d| d.main_frame.fullscreen_container.sandboxed))
                    .unwrap_or(true);
                if sandboxed_frame || req.defaults.embedder_origin.as_deref() == Some("null") {
                    req.defaults.no_accept_ch = true;
                }
            }
        } else if request.kind == ResourceKind::Iframe {
            req.defaults.no_accept_ch = true;
        }
        // Resource Timing: an iframe navigation's entry goes to the parent,
        // so its TAO check runs against the parent's origin, not `origin`
        // (a POST's: the frame's own document).
        if request.kind == ResourceKind::Iframe && timed.is_some() {
            req.timing_origin = Some(
                parent_origin(browser, request.page, request.frame_id.as_deref()).unwrap_or_else(|| "null".into()),
            );
        }
        req.frame_id = request.frame_id;
        req.loader_id = request.loader_id;
        let document = matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe);
        let stream_template = matches!(request.kind, ResourceKind::Template { stream: true });
        // A service worker's `fetch` event first, in a context with
        // registrations; one emptiness test otherwise.
        let mut service_worker = service_worker_route(browser, request.page, &req, document);
        if matches!(request.purpose, Some(Purpose::Prefetch { .. })) {
            // A speculation-rules prefetch goes through the worker's `fetch` event as a navigation
            // does, with the document that asked as its client; its redirects are not followed (the
            // worker sees `redirect: "manual"`) and none may enter another worker's scope.
            if let Some(route) = service_worker.take() {
                let initiator = browser.doc(crate::frames::FrameKey::from(request.page)).and_then(|d| d.main_frame.page_dom.clone());
                service_worker = Some(match initiator {
                    Some(initiator) => route.for_prefetch(&initiator),
                    None => route,
                });
                req.redirect = pyro_net::RedirectMode::Manual;
            } else {
                // The scopes a hop may not enter, and (always) the site every hop must stay in:
                // the client fails the prefetch before sending a hop that leaves it.
                let mut stop = browser
                    .page(request.page)
                    .and_then(|page| {
                        let settings = page.frames.settings.borrow();
                        (settings.services.may_route_loads() && !page.bypass_service_worker)
                            .then(|| pyro_webapi::prefetch_redirect_stop(&settings.services))
                    })
                    .unwrap_or_default();
                if let Some(Purpose::Prefetch { initiator_site, tags, .. }) = &request.purpose {
                    stop.site_bound = true;
                    stop.initiator_site = initiator_site.clone();
                    stop.speculation_tags = tags.clone();
                }
                req.prefetch_redirect_stop = Some(std::sync::Arc::new(stop));
            }
        }
        // A preloaded static file: answered here, on the browser thread, with
        // no I/O-thread round trip. Observers still get the Network events.
        if let Some(hit) = self.client.static_direct(&req).filter(|_| service_worker.is_none()) {
            if request.kind == ResourceKind::ModuleScript {
                module_trace!("served from the static directory {}", req.url);
            }
            let start = std::time::Instant::now();
            let (network_id, head) = self.client.report_local_with_id(&req, &hit);
            let delivery_loader = req.loader_id.clone().map(LoaderId);
            let delivery_page = request.page;
            let delivery_bytes = hit.file.body.len() as u64;
            // Cached loads emit on this thread. Let observers drain the request
            // announcement now, but keep responses behind their delivery frontier.
            browser.report_resource_delivery(
                delivery_page,
                delivery_loader.as_ref(),
                network_id,
                pyro_net::NetworkDelivery { response: false, data_bytes: 0, terminal: false },
            );
            let report = (timed.is_some() || document).then(|| {
                let mut response = pyro_webapi::resource_timing::ReportedResponse::of(&head);
                response.encoded = hit.file.body.len() as u64;
                response.decoded = response.encoded;
                pyro_webapi::resource_timing::FetchReport {
                    url: req.url.as_str().to_owned(),
                    initiator: timed.as_ref().map_or(pyro_webapi::resource_timing::Initiator::Other, |t| t.0),
                    initiator_url: request
                        .initiator_url
                        .clone()
                        .unwrap_or_else(|| timed.as_ref().map_or_else(String::new, |(_, p)| p.document_url())),
                    start,
                    end: std::time::Instant::now(),
                    response: Some(response),
                    render_blocking,
                }
            });
            if let (Some((_, page)), Some(report)) = (&timed, &report) {
                page.queue_resource_timing(report.clone());
            }
            let resource = Resource {
                url: head.url.to_string(),
                status: 200,
                mime: head.mime,
                charset: head.charset,
                multipart_boundary: head.multipart_boundary,
                content_disposition: None,
                header_csp: None,
                allow_csp_from: None,
                refresh: None,
                content_language: None, content_dpr: None,
                last_modified: None,
                reporting_endpoints: None, permissions_policy: None,
                connection_allowlist: None,
                link_fetches: Vec::new(),
                integrity_headers: None, integrity_policy: None,
                x_frame_options: None,
                allow_connection_allowlist_from: None,
                dictionary_links: Vec::new(),
                speculation_rules: Vec::new(),
                no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
                referrer_policy: None,
                origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
                embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
                embedder_reporting: Default::default(),
                coop: Vec::new(),
                sent_referrer: document.then(|| {
                    pyro_net::referrer::ReferrerChain::new(req.referrer.clone(), req.referrer_policy)
                        .header(&req.url)
                        .unwrap_or_default()
                }),
                body: hit.file.body.to_vec().into(),
                immutable_local: false,
                timing: report.filter(|_| document).map(Box::new),
                partial: None,
                nosniff: false,
                opaque: false,
                cors_same_origin: false,
            };
            browser.scheduler().post(TaskSource::Networking, move |b| {
                b.report_resource_delivery(
                    delivery_page,
                    delivery_loader.as_ref(),
                    network_id,
                    pyro_net::NetworkDelivery { response: true, data_bytes: delivery_bytes, terminal: true },
                );
                b.fetch_ready(priority, id, Ok(resource));
            });
            return None;
        }
        if request.kind == ResourceKind::ModuleScript {
            module_trace!("sent to the network {}", req.url);
        }
        let link_target = (!document
            && !matches!(
                request.kind,
                ResourceKind::Prefetch
                    | ResourceKind::Download
                    | ResourceKind::SpeculationRules
                    | ResourceKind::Dictionary
            ))
        .then(|| (request.page, req.frame_id.clone(), req.loader_id.clone()));
        let mut head: Option<pyro_net::ResponseHead> = None;
        let mut body: Vec<u8> = Vec::new();
        // A navigation's Cross-Origin-Opener-Policy per redirect response (the final one joins at the end).
        let mut coop_responses: Vec<CoopResponse> = Vec::new();
        // Navigation Timing: each redirect response's origin and Timing-Allow-Origin list, checked
        // against the destination origin once the final response is known.
        let mut redirect_tao: Vec<(String, Vec<String>)> = Vec::new();
        let no_referrer_navigation = req.referrer_policy == pyro_net::referrer::ReferrerPolicy::NoReferrer;
        // A navigation's referrer, followed across its redirects as the
        // client sends it: the last hop's is `document.referrer`.
        let mut chain =
            document.then(|| pyro_net::referrer::ReferrerChain::new(req.referrer.clone(), req.referrer_policy));
        // Navigation Timing of the document this fetch commits (or ResourceTiming of an Early Hints preload).
        let start = std::time::Instant::now();
        let navigation_url = (document || early_hints_fetch).then(|| req.url.as_str().to_owned());
        let eh_page = request.page;
        let eh_frame = req.frame_id.clone();
        let eh_loader = req.loader_id.clone();
        let mut early_hints_seen = false;
        let url = req.url.clone();
        let native_id = self.client.next_request_id();
        // A `part` fetch: the length of the whole body, when known; `Content-Range` total for
        // `206 Partial Content`; when `enough` is next asked; whether the body was already delivered.
        let mut total: Option<u64> = None;
        let mut range_total: Option<u64> = None;
        let mut checked = pyro_webapi::BodyPart::FIRST_CHECK;
        let mut cut = false;
        let cut_bytes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let cut_bytes_in = cut_bytes.clone();
        let mut streaming = false;
        // Not the client itself: pyro-net owns the sink until the request ends,
        // and the client stops when its last handle goes.
        let net = self.client.canceller();
        let make_timing = move |h: &pyro_net::ResponseHead,
                                encoded_len: u64,
                                decoded_len: u64,
                                redirect_tao: &[(String, Vec<String>)]| {
            let url = navigation_url.clone()?;
            if early_hints_fetch {
                let mut response = pyro_webapi::resource_timing::ReportedResponse::of(h);
                response.encoded = encoded_len;
                response.decoded = decoded_len;
                return Some(Box::new(pyro_webapi::resource_timing::FetchReport {
                    url,
                    initiator: pyro_webapi::resource_timing::Initiator::EarlyHints,
                    initiator_url: String::new(),
                    start,
                    end: std::time::Instant::now(),
                    response: Some(response),
                    render_blocking: false,
                }));
            }
            let mut response = pyro_webapi::resource_timing::ReportedResponse::for_navigation(h);
            response.encoded = encoded_len;
            response.decoded = decoded_len;
            response.timing.timing_allow_failed = false;
            let destination = h.url.origin().ascii_serialization();
            response.redirects_exposed = !no_referrer_navigation
                && !redirect_tao.is_empty()
                && redirect_tao.iter().all(|(_, tao)| tao.iter().any(|v| v == "*" || *v == destination));
            Some(Box::new(pyro_webapi::resource_timing::FetchReport {
                url,
                initiator: pyro_webapi::resource_timing::Initiator::Other,
                initiator_url: String::new(),
                start,
                end: std::time::Instant::now(),
                response: Some(response),
                render_blocking: false,
            }))
        };
        let join_header_all = |headers: &http::HeaderMap, name: &str, sep: &str| -> Option<String> {
            let mut iter = headers.get_all(name).iter().filter_map(|v| v.to_str().ok());
            let first = iter.next()?;
            let mut out = String::from(first);
            for v in iter {
                out.push_str(sep);
                out.push_str(v);
            }
            Some(out)
        };
        let sink: pyro_net::ResponseSink = Box::new(move |ev| {
            let build_resource = |h: pyro_net::ResponseHead,
                                  data: Vec<u8>,
                                  encoded_len: u64,
                                  decoded_len: u64,
                                  coop_responses: &mut Vec<CoopResponse>,
                                  redirect_tao: &[(String, Vec<String>)],
                                  chain: &Option<pyro_net::referrer::ReferrerChain>| {
                let t = make_timing(&h, encoded_len, decoded_len, redirect_tao);
                let (embedder_policy, embedder_reporting) = if document {
                    obtain_embedder(&h.headers, &h.url)
                } else {
                    (pyro_net::EmbedderPolicy::UnsafeNone, Default::default())
                };
                Resource {
                    allow_csp_from: document.then(|| allow_csp_from_header(&h.headers)).flatten(),
                    allow_connection_allowlist_from: document.then(|| allow_from_header(&h.headers, "allow-connection-allowlist-from")).flatten(),
                    timing: t,
                    partial: None,
                    opaque: h.kind == pyro_net::ResponseKind::Opaque,
                    cors_same_origin: h.kind == pyro_net::ResponseKind::Cors,
                    nosniff: pyro_net::is_nosniff(&h.headers),
                    url: h.url.to_string(),
                    status: h.status.as_u16(),
                    mime: h.mime,
                    charset: h.charset,
                    multipart_boundary: h.multipart_boundary,
                    content_disposition: h
                        .headers
                        .get(http::header::CONTENT_DISPOSITION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned),
                    header_csp: {
                        let has_enforce = h.headers.contains_key(http::header::CONTENT_SECURITY_POLICY);
                        let has_ro = h.headers.contains_key(http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY);
                        if has_enforce || has_ro {
                            let joined = |name: http::header::HeaderName| -> String {
                                let mut out = String::new();
                                for v in h.headers.get_all(name) {
                                    if !out.is_empty() {
                                        out.push(',');
                                    }
                                    out.push_str(&String::from_utf8_lossy(v.as_bytes()));
                                }
                                out
                            };
                            let enforce = if has_enforce { joined(http::header::CONTENT_SECURITY_POLICY) } else { String::new() };
                            let report_only = if has_ro { joined(http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY) } else { String::new() };
                            (!enforce.is_empty() || !report_only.is_empty()).then(|| format!("{enforce}\n{report_only}"))
                        } else {
                            None
                        }
                    },
                    refresh: document
                        .then(|| {
                            h.headers.get(http::header::REFRESH).map(|v| {
                                v.to_str().map(str::to_owned).unwrap_or_else(|_| {
                                    v.as_bytes().iter().map(|&b| char::from(b)).collect::<String>()
                                })
                            })
                        })
                        .flatten(),
                    content_language: document
                        .then(|| h.headers.get(http::header::CONTENT_LANGUAGE)?.to_str().ok().map(str::to_owned))
                        .flatten(),
                    content_dpr: h
                        .headers
                        .get_all("content-dpr")
                        .iter()
                        .filter_map(|v| v.to_str().ok())
                        .flat_map(|v| v.split(','))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .last()
                        .and_then(|s| s.parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v > 0.0),
                    last_modified: document
                        .then(|| h.headers.get(http::header::LAST_MODIFIED)?.to_str().ok())
                        .flatten()
                        .and_then(pyro_net::parse_http_date)
                        .map(|secs| secs * 1000.0),
                    reporting_endpoints: document
                        .then(|| {
                            pyro_webapi::csp_report::pack_reporting_headers(
                                join_header_all(&h.headers, "reporting-endpoints", ","),
                                join_header_all(&h.headers, "report-to", ","),
                            )
                        })
                        .flatten(),
                    connection_allowlist: document
                        .then(|| {
                            let enforce = join_header_all(&h.headers, "connection-allowlist", ", ");
                            let report_only = join_header_all(&h.headers, "connection-allowlist-report-only", ", ");
                            if enforce.is_none() && report_only.is_none() {
                                return None;
                            }
                            pyro_net::connection_allowlist::ConnectionPolicy::from_headers(enforce.as_deref(), report_only.as_deref(), &h.url)
                        })
                        .flatten(),
                    integrity_headers: pyro_webapi::signature_sri::capture(&h.url, h.status.as_u16(), &h.headers),
                    integrity_policy: document
                        .then(|| {
                            pyro_webapi::integrity_policy::IntegrityPolicy::from_headers(
                                join_header_all(&h.headers, "integrity-policy", ", ").as_deref(),
                                join_header_all(&h.headers, "integrity-policy-report-only", ", ").as_deref(),
                            )
                            .map(std::sync::Arc::new)
                        })
                        .flatten(),
                    x_frame_options: if document { x_frame_options_header(&h.headers) } else { None },
                    link_fetches: if !h.headers.contains_key(http::header::LINK) {
                        Vec::new()
                    } else if document {
                        crate::preload::link_header_fetches(
                            h.headers.get_all(http::header::LINK).iter().filter_map(|v| v.to_str().ok()),
                            &h.url,
                        )
                    } else if link_target.is_some() {
                        let mut links = crate::preload::link_header_fetches(
                            h.headers.get_all(http::header::LINK).iter().filter_map(|v| v.to_str().ok()),
                            &h.url,
                        );
                        // Fetch / HTML: Link headers on subresources ignore `referrerpolicy` and use
                        // `no-referrer` (and do not trigger prefetch or document preconnect tracking).
                        links.retain(|l| l.kind != ResourceKind::Prefetch && !l.is_preconnect);
                        for l in &mut links {
                            l.referrer_policy = Some(pyro_net::ReferrerPolicy::NoReferrer);
                        }
                        links
                    } else {
                        Vec::new()
                    },
                    permissions_policy: document
                        .then(|| {
                            pyro_webapi::permissions_policy::pack_headers(
                                join_header_all(&h.headers, "permissions-policy", ","),
                                join_header_all(&h.headers, "permissions-policy-report-only", ","),
                            )
                        })
                        .flatten(),
                    dictionary_links: if document && h.headers.contains_key(http::header::LINK) {
                        crate::preload::compression_dictionary_links(
                            h.headers.get_all(http::header::LINK).iter().filter_map(|v| v.to_str().ok()),
                            &h.url,
                        )
                    } else {
                        Vec::new()
                    },
                    speculation_rules: if document && h.headers.contains_key("speculation-rules") {
                        h.headers.get_all("speculation-rules").iter().filter_map(|v| v.to_str().ok().map(str::to_owned)).collect()
                    } else {
                        Vec::new()
                    },
                    no_vary_search: document
                        .then(|| pyro_net::nvs::NoVarySearch::from_headers(&h.headers))
                        .filter(|nvs| !nvs.is_default()),
                    credentialed_prerender: document && supports_loading_mode_token(&h.headers, "credentialed-prerender"),
                    prerender_cross_origin_frames: document && supports_loading_mode_token(&h.headers, "prerender-cross-origin-frames"),
                    cache_control_no_store: document
                        && h.headers.get_all(http::header::CACHE_CONTROL).iter().any(|v| {
                            v.to_str().is_ok_and(|s| {
                                s.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("no-store"))
                            })
                        }),
                    activation_beacon: if document {
                        h.headers.get("on-prefetch-activation").and_then(|v| v.to_str().ok()).and_then(|raw| {
                            let url = h.url.join(raw.trim()).ok()?;
                            (url.scheme() == "https").then(|| (url, h.url.origin().ascii_serialization()))
                        })
                    } else {
                        None
                    },
                    accept_ch: if document {
                        join_header_all(&h.headers, "accept-ch", ", ")
                    } else {
                        None
                    },
                    referrer_policy: pyro_net::ReferrerPolicy::from_header(
                        h.headers.get_all("referrer-policy").iter().filter_map(|v| v.to_str().ok()),
                    ),
                    origin_agent_cluster: document && origin_agent_cluster_requested(&h.headers),
                    force_load_at_top: document && force_load_at_top_policy(&h.headers),
                    js_profiling: document && js_profiling_policy(&h.headers),
                    doc_policy: if document {
                        DocumentPolicyHeaders {
                            policy: join_header_all(&h.headers, "document-policy", ", "),
                            report_only: join_header_all(&h.headers, "document-policy-report-only", ", "),
                            require: join_header_all(&h.headers, "require-document-policy", ", "),
                        }
                    } else {
                        Default::default()
                    },
                    isolation_policy: if document { pyro_webapi::coep_report::obtain_isolation_policy(&h.headers, &h.url) } else { 0 },
                    ephemeral_jar,
                    embedder_policy,
                    embedder_reporting,
                    coop: if document {
                        let mut responses = std::mem::take(coop_responses);
                        responses.push(coop_response(&h.headers, &h.url, false));
                        responses
                    } else {
                        Vec::new()
                    },
                    sent_referrer: chain.as_ref().map(|c| c.header(&h.url).unwrap_or_default()),
                    body: data.into(),
                    immutable_local: false,
                }
            };
            match ev {
            // A cut body was delivered: the rest (and the cancellation's
            // failure) is dropped.
            _ if cut => {}
            pyro_net::ResponseEvent::EarlyHints { url: eh_url, headers: eh_headers } => {
                if document && !early_hints_seen {
                    early_hints_seen = true;
                    let links = crate::preload::link_header_fetches(
                        eh_headers.get_all(http::header::LINK).iter().filter_map(|v| v.to_str().ok()),
                        &eh_url,
                    );
                    let csp_headers: Vec<String> = eh_headers
                        .get_all("content-security-policy")
                        .iter()
                        .filter_map(|v| v.to_str().ok().map(str::to_owned))
                        .collect();
                    let referrer_policy = pyro_net::ReferrerPolicy::from_header(
                        eh_headers.get_all("referrer-policy").iter().filter_map(|v| v.to_str().ok()),
                    );
                    let eh_allowlist = {
                        let joined = |name: &str| {
                            let values: Vec<&str> =
                                eh_headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).collect();
                            (!values.is_empty()).then(|| values.join(", "))
                        };
                        let (enforce, report_only) =
                            (joined("connection-allowlist"), joined("connection-allowlist-report-only"));
                        if enforce.is_none() && report_only.is_none() {
                            None
                        } else {
                            pyro_net::connection_allowlist::ConnectionPolicy::from_headers(
                                enforce.as_deref(),
                                report_only.as_deref(),
                                &eh_url,
                            )
                        }
                    };
                    let eh_coep = obtain_embedder(&eh_headers, &eh_url).0;
                    if let (Some(fid), Some(lid)) = (eh_frame.clone(), eh_loader.clone()) {
                        let _ = handle.post(move |b: &mut Browser| {
                            b.handle_early_hints(eh_page, fid, lid, eh_url, links, csp_headers, referrer_policy, eh_allowlist, eh_coep);
                        });
                    }
                }
            }
            pyro_net::ResponseEvent::Redirect { from, to, status, headers } => {
                if let Some((slot, init_site)) = &prefetch_meta {
                    let hop_cross = pyro_net::cookies::partition_key(&from) != *init_site;
                    let cookies = net
                        .upgrade()
                        .and_then(|c| crate::prefetch::snapshot_cookie_indices(&c, &from, &headers, hop_cross));
                    slot.push_hop(PrefetchRedirectHop { from: from.clone(), to: to.clone(), cookies });
                }
                if document {
                    if matches!(status.as_u16(), 301..=303) {
                        if let (Some(fid), Some(lid)) = (eh_frame.clone(), eh_loader.clone()) {
                            let _ = handle.post(move |b: &mut Browser| b.drop_pending_post(eh_page, &fid, &lid));
                        }
                    }
                    if from.origin() != to.origin() {
                        early_hints_seen = false;
                        if let (Some(fid), Some(lid)) = (eh_frame.clone(), eh_loader.clone()) {
                            let _ = handle.post(move |b: &mut Browser| {
                                b.discard_early_hints(eh_page, &fid, &lid);
                            });
                        }
                    }
                    coop_responses.push(coop_response(&headers, &from, true));
                    let tao = headers
                        .get_all("timing-allow-origin")
                        .iter()
                        .filter_map(|v| v.to_str().ok())
                        .flat_map(|v| v.split(','))
                        .map(|v| v.trim().to_owned())
                        .collect();
                    redirect_tao.push((from.origin().ascii_serialization(), tao));
                }
                if let Some(chain) = chain.as_mut() {
                    chain.redirect(&from, &headers);
                }
            }
            pyro_net::ResponseEvent::Response(h) => {
                let attachment = (downloads_blocked && h.status.is_success())
                    .then(|| h.headers.get(http::header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()).filter(|v| is_attachment(v)).map(str::to_owned))
                    .flatten();
                if let Some(disposition) = attachment {
                    cut = true;
                    let resource = Resource {
                        embedder_reporting: Default::default(),
                        isolation_policy: 0, ephemeral_jar: false,
                        url: h.url.to_string(),
                        status: h.status.as_u16(),
                        mime: h.mime,
                        charset: h.charset,
                        multipart_boundary: h.multipart_boundary,
                        body: Vec::new().into(),
                        immutable_local: false,
                        content_disposition: Some(disposition),
                        header_csp: None,
                        allow_csp_from: None,
                        refresh: None,
                        content_language: None, content_dpr: None,
                        last_modified: None,
                        reporting_endpoints: None, permissions_policy: None,
                        connection_allowlist: None,
                        link_fetches: Vec::new(),
                        integrity_headers: None, integrity_policy: None,
                        x_frame_options: None,
                        allow_connection_allowlist_from: None,
                        dictionary_links: Vec::new(),
                        speculation_rules: Vec::new(),
                        no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
                        referrer_policy: None,
                        origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(),
                        embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
                        coop: Vec::new(),
                        sent_referrer: None,
                        timing: None,
                        partial: None,
                        nosniff: false,
                        opaque: h.kind == pyro_net::ResponseKind::Opaque,
                        cors_same_origin: h.kind == pyro_net::ResponseKind::Cors,
                    };
                    let priority = priority.clone();
                    let _ = handle.post(move |b: &mut Browser| b.fetch_ready(priority, id, Ok(resource)));
                    net.cancel(native_id);
                    return;
                }
                if !h.headers.contains_key(http::header::CONTENT_ENCODING) {
                    let content_length = h
                        .headers
                        .get(http::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
                    if part.is_some() {
                        total = content_length;
                        if h.status.as_u16() == 206 {
                            range_total = parse_content_range_total(&h.headers);
                        }
                    } else if let Some(len) = content_length.and_then(|n| usize::try_from(n).ok()) {
                        const MAX_PREALLOC: usize = 16 * 1024 * 1024;
                        if len > 0 {
                            body.reserve(len.min(MAX_PREALLOC));
                        }
                    }
                }
                head = Some(h);
                if part.is_some() {
                    let _ = handle.post(move |b: &mut Browser| b.part_progress(id));
                }
            }
            pyro_net::ResponseEvent::Data(chunk) => {
                if streaming {
                    if !chunk.is_empty() {
                        let _ = handle.post(move |b: &mut Browser| b.stream_document_chunk(id, chunk));
                    }
                    return;
                }
                if (document || stream_template)
                    && part.is_none()
                    && prefetch_meta.is_none()
                    && !chunk.is_empty()
                    && head.as_ref().is_some_and(|h| {
                        (!document || h.mime == "text/html")
                            && h.status.is_success()
                            && h.status.as_u16() != 204
                            && h.status.as_u16() != 205
                            && (h.headers.contains_key(http::header::TRANSFER_ENCODING)
                                || h.headers.contains_key(http::header::CONTENT_ENCODING)
                                || h.headers
                                    .get(http::header::CONTENT_LENGTH)
                                    .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                                    .is_none_or(|cl| (chunk.len() as u64) < cl))
                            && !h
                                .headers
                                .get(http::header::CONTENT_DISPOSITION)
                                .and_then(|v| v.to_str().ok())
                                .is_some_and(is_attachment)
                    })
                {
                    if let Some(h) = head.take() {
                        streaming = true;
                        let resource = build_resource(
                            h,
                            chunk.to_vec(),
                            0,
                            0,
                            &mut coop_responses,
                            &redirect_tao,
                            &chain,
                        );
                        let priority = priority.clone();
                        let _ = handle.post(move |b: &mut Browser| {
                            b.delivering_stream_id = Some(id);
                            b.fetch_ready(priority, id, Ok(resource));
                            b.delivering_stream_id = None;
                        });
                        return;
                    }
                }
                body.extend_from_slice(&chunk);
                let Some(part) = part.as_ref() else { return };
                let Some(keep) = body_cut(part, &body, total, &mut checked) else {
                    if !chunk.is_empty() {
                        let _ = handle.post(move |b: &mut Browser| b.part_progress(id));
                    }
                    return;
                };
                let Some(h) = head.take() else { return };
                body.truncate(keep);
                cut = true;
                cut_bytes_in.store(keep.max(1) as u64, std::sync::atomic::Ordering::Relaxed);
                let whole = total == Some(body.len() as u64);
                let resource = Resource {
                    url: h.url.to_string(),
                    status: h.status.as_u16(),
                    mime: h.mime,
                    charset: h.charset,
                    multipart_boundary: h.multipart_boundary,
                    body: std::mem::take(&mut body).into(),
                    immutable_local: false,
                    content_disposition: None,
                    header_csp: None,
                    allow_csp_from: None,
                    refresh: None,
                    content_language: None, content_dpr: None,
                    last_modified: None,
                    reporting_endpoints: None, permissions_policy: None,
                    connection_allowlist: None,
                    link_fetches: Vec::new(),
                    integrity_headers: None, integrity_policy: None,
                    x_frame_options: None,
                    allow_connection_allowlist_from: None,
                    dictionary_links: Vec::new(),
                    speculation_rules: Vec::new(),
                    no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
                    referrer_policy: None,
                    origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
                    embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
                    embedder_reporting: Default::default(),
                    coop: Vec::new(),
                    sent_referrer: None,
                    timing: None,
                    partial: (!whole).then_some(pyro_webapi::Partial { total }),
                    nosniff: false,
                    opaque: h.kind == pyro_net::ResponseKind::Opaque,
                    cors_same_origin: h.kind == pyro_net::ResponseKind::Cors,
                };
                let priority = priority.clone();
                let _ = handle.post(move |b: &mut Browser| b.fetch_ready(priority, id, Ok(resource)));
                // Stop the transfer: a live stream never ends.
                net.cancel(native_id);
            }
            pyro_net::ResponseEvent::Finished { encoded_len, decoded_len } => {
                if streaming {
                    let _ = handle.post(move |b: &mut Browser| {
                        b.stream_document_eof(id, Some((encoded_len, decoded_len)));
                    });
                    return;
                }
                let finished = head.take();
                if let (Some((slot, init_site)), Some(h)) = (&prefetch_meta, &finished) {
                    let final_cross = pyro_net::cookies::partition_key(&h.url) != *init_site;
                    let cookies = net
                        .upgrade()
                        .and_then(|c| crate::prefetch::snapshot_cookie_indices(&c, &h.url, &h.headers, final_cross));
                    slot.finish(h.clone(), cookies);
                }
                let result = match finished {
                    Some(h) => {
                        let status = h.status.as_u16();
                        let received = body.len() as u64;
                        let mut resource = build_resource(
                            h,
                            std::mem::take(&mut body),
                            encoded_len,
                            decoded_len,
                            &mut coop_responses,
                            &redirect_tao,
                            &chain,
                        );
                        if status == 206 {
                            if let (Some(part), Some(total)) = (part.as_ref(), range_total) {
                                if part.start.saturating_add(received) < total {
                                    resource.partial = Some(pyro_webapi::Partial { total: Some(total) });
                                }
                            }
                        }
                        Ok(resource)
                    }
                    None => Err("net::ERR_EMPTY_RESPONSE".to_string()),
                };
                // Err: the browser thread has exited; nothing to deliver.
                let priority = priority.clone();
                let link_target = link_target.clone();
                let _ = handle.post(move |b: &mut Browser| {
                    if let (Some((page_id, frame_id, loader_id)), Ok(ref res)) = (&link_target, &result) {
                        if !res.link_fetches.is_empty() {
                            b.subresource_link_headers(
                                *page_id,
                                frame_id.as_deref(),
                                loader_id.as_deref(),
                                res.link_fetches.clone(),
                            );
                        }
                    }
                    b.fetch_ready(priority, id, result);
                });
            }
            pyro_net::ResponseEvent::Failed(e) => {
                if streaming {
                    let _ = handle.post(move |b: &mut Browser| b.stream_document_eof(id, None));
                    return;
                }
                let msg = e.to_string();
                let priority = priority.clone();
                let _ = handle.post(move |b: &mut Browser| b.fetch_ready(priority, id, Err(msg)));
            }
        }
        });
        let sink = match &timed {
            Some((initiator, page)) => {
                let mut timing_url = url.clone();
                if pyro_net::should_upgrade_insecure(req.defaults.insecure, req.destination, req.is_imageset, &timing_url) {
                    let _ = timing_url.set_scheme("https");
                }
                let mut timed_s = pyro_webapi::resource_timing::timed_sink_initiated(
                    page,
                    *initiator,
                    &timing_url,
                    request.initiator_url.clone(),
                    render_blocking,
                    sink,
                );
                if request.part.is_some() {
                    let cut_bytes = cut_bytes.clone();
                    timed_s = Box::new(move |event| {
                        let event = match event {
                            pyro_net::ResponseEvent::Failed(pyro_net::NetError::Aborted) => {
                                let n = cut_bytes.load(std::sync::atomic::Ordering::Relaxed);
                                if n > 0 {
                                    pyro_net::ResponseEvent::Finished { encoded_len: n, decoded_len: n }
                                } else {
                                    pyro_net::ResponseEvent::Failed(pyro_net::NetError::Aborted)
                                }
                            }
                            other => other,
                        };
                        timed_s(event)
                    });
                }
                if request.kind == ResourceKind::Iframe {
                    if let Some(required) = request.required_csp.clone() {
                        let parent_origin = request.initiator_origin.clone().unwrap_or_else(|| "null".to_owned());
                        timed_s = Box::new(move |mut event| {
                            if let pyro_net::ResponseEvent::Response(ref mut head) = event {
                                if crate::csp_embedded::head_blocked(&required, &parent_origin, head) {
                                    head.timing.timing_allow_failed = true;
                                    head.kind = pyro_net::ResponseKind::Opaque;
                                }
                            }
                            timed_s(event)
                        });
                    }
                }
                timed_s
            }
            None => sink,
        };
        // A navigation a service worker may see the redirects of (HTML "navigate", Fetch "HTTP
        // fetch": a worker handles the request with the manual redirect mode and the browser
        // follows the redirect it answers with, asking the registration of each next URL): the
        // loader follows the hops itself. Without a worker for the first URL, the client follows
        // them until one enters a scope.
        // A prerender's document and frame requests may not follow a redirect to another origin
        // than its initiator's: the hop would carry credentials nobody asked for. The bound is on
        // the request before the hop machinery copies it, so the loader-managed hops (a service
        // worker scope, `advance_hop`) keep it as the client's own redirect following does.
        if matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe) {
            if let Some(origin) = prerender_redirect_origin(browser, request.kind, request.page, req.frame_id.as_deref()) {
                req.prefetch_redirect_stop = Some(std::sync::Arc::new(pyro_net::PrefetchRedirectStop {
                    site_bound: true,
                    initiator_site: url::Url::parse(&origin).ok().and_then(|u| pyro_net::cookies::partition_key(&u)),
                    initiator_origin: Some(origin),
                    ..Default::default()
                }));
            }
        }
        let hop_eligible = document && !matches!(request.purpose, Some(Purpose::Prefetch { .. })) && part.is_none();
        let stop = if hop_eligible && service_worker.is_none() { navigation_redirect_stop(browser, request.page) } else { None };
        let mut hops: Option<std::sync::Arc<NavigationHops>> = None;
        let sink = if hop_eligible && (service_worker.is_some() || stop.is_some()) {
            let state = std::sync::Arc::new(NavigationHops {
                inner: std::sync::Mutex::new(HopInner {
                    client: self.client.clone(),
                    handle: browser.loop_handle(),
                    page: request.page,
                    sink,
                    req: req.clone(),
                    chain: pyro_net::referrer::ReferrerChain::new(req.referrer.clone(), req.referrer_policy),
                    redirects: 0,
                    cross_origin: false,
                    redirect_end: None,
                    last_client: service_worker.as_ref().map(|route| (req.url.origin(), route.resulting_client().to_owned())),
                }),
                current: std::sync::atomic::AtomicU64::new(native_id.0),
                cancelled: std::sync::atomic::AtomicBool::new(false),
            });
            hops = Some(state.clone());
            hop_sink(state)
        } else {
            sink
        };
        let mut stop = stop.or(req.prefetch_redirect_stop.take());
        // A prerender's document and frame requests may not follow a redirect to another origin
        // than its initiator's: the hop would carry credentials nobody asked for (the document is
        // discarded anyway when it ends in another origin, `Browser::prerender_response`).
        if matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe) {
            if let Some(origin) = prerender_redirect_origin(browser, request.kind, request.page, req.frame_id.as_deref()) {
                let mut bound = stop.as_deref().cloned().unwrap_or_default();
                bound.site_bound = true;
                bound.initiator_site = url::Url::parse(&origin).ok().and_then(|u| pyro_net::cookies::partition_key(&u));
                bound.initiator_origin = Some(origin);
                stop = Some(std::sync::Arc::new(bound));
            }
        }
        req.prefetch_redirect_stop = stop;
        match service_worker {
            Some(route) => {
                if hops.is_some() {
                    req.redirect = pyro_net::RedirectMode::Manual;
                }
                route.dispatch(&self.client, native_id, req, sink)
            }
            None => self.client.fetch_with_id(native_id, req, sink),
        }
        let client = self.client.clone();
        match hops {
            Some(hops) => Some(ResourceCancellation::new(move || {
                hops.cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
                client.cancel(pyro_net::RequestId(hops.current.load(std::sync::atomic::Ordering::SeqCst)));
            })),
            None => Some(ResourceCancellation::new(move || client.cancel(native_id))),
        }
    }
}

/// The hops of one navigation that service workers may handle (see `fetch_cancellable`): the
/// state they share, locked briefly (never across a call that may deliver an event).
struct NavigationHops {
    inner: std::sync::Mutex<HopInner>,
    /// The request in flight (the cancellation's target).
    current: std::sync::atomic::AtomicU64,
    cancelled: std::sync::atomic::AtomicBool,
}

struct HopInner {
    client: pyro_net::NetClient,
    handle: pyro_runtime::LoopHandle<Browser>,
    page: PageId,
    /// The loader's own sink: it hears every redirect and the final response.
    sink: pyro_net::ResponseSink,
    /// The request as the last hop sent it.
    req: pyro_net::Request,
    /// The referrer the next hop sends (Referrer Policy: each hop's is the previous one's).
    chain: pyro_net::referrer::ReferrerChain,
    redirects: u16,
    /// Some hop went to another origin (Navigation Timing hides redirects then).
    cross_origin: bool,
    redirect_end: Option<std::time::Instant>,
    /// The origin of the last hop a worker handled and the `resultingClientId` it was given: a
    /// next hop of that origin gets the same one.
    last_client: Option<(url::Origin, String)>,
}

/// Fetch's limit of consecutive redirects.
const MAX_NAVIGATION_HOPS: u16 = 20;

/// The scopes a redirect of a navigation no worker handled yet must hand back to the loader at
/// (`None`: the page bypasses service workers, or no registration has an active worker).
fn navigation_redirect_stop(browser: &Browser, page: PageId) -> Option<std::sync::Arc<pyro_net::PrefetchRedirectStop>> {
    let page = browser.page(page)?;
    if page.bypass_service_worker {
        return None;
    }
    let settings = page.frames.settings.borrow();
    if !settings.services.may_route_loads() {
        return None;
    }
    let stop = pyro_webapi::navigation_redirect_stop(&settings.services);
    (!stop.scopes.is_empty()).then(|| std::sync::Arc::new(stop))
}

/// The sink of one hop: an opaque-redirect response (a manual redirect from the network, or a
/// worker's answer) starts the next hop on the browser thread; everything else is the loader's.
fn hop_sink(hops: std::sync::Arc<NavigationHops>) -> pyro_net::ResponseSink {
    let mut redirect: Option<pyro_net::ResponseHead> = None;
    Box::new(move |event| match event {
        pyro_net::ResponseEvent::Response(mut head) => {
            let is_followable_redirect = matches!(head.status.as_u16(), 301 | 302 | 303 | 307 | 308)
                && head.headers.contains_key(pyro_net::http::header::LOCATION);
            if is_followable_redirect {
                redirect = Some(head);
            } else {
                if head.kind == pyro_net::ResponseKind::OpaqueRedirect {
                    head.kind = pyro_net::ResponseKind::Basic;
                }
                forward_hop_event(&hops, pyro_net::ResponseEvent::Response(head));
            }
        }
        pyro_net::ResponseEvent::Data(_) if redirect.is_some() => {}
        pyro_net::ResponseEvent::Finished { .. } if redirect.is_some() => {
            let Some(head) = redirect.take() else { return };
            let handle = hops.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).handle.clone();
            let next = hops.clone();
            let _ = handle.post(move |b: &mut Browser| run_hop(b, next, head));
        }
        other => {
            redirect = None;
            if let pyro_net::ResponseEvent::Redirect { from, to, status, headers } = &other {
                // A hop the network client followed itself (before one entered a scope): the
                // request the next hop continues from has the method and body that hop left,
                // not the loader's original (a POST a 302 turned into GET stays a GET).
                let mut inner = hops.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                inner.req.record_hop_site();
                carry_redirect(&mut inner.req, *status, from, to);
                inner.chain.redirect(from, headers);
                inner.req.referrer = inner.chain.referrer.clone();
                inner.req.referrer_policy = inner.chain.policy;
                inner.req.url = to.clone();
            }
            forward_hop_event(&hops, other);
        }
    })
}

/// An event of the hop in flight, for the loader: the final response carries the redirects the
/// hops made (Navigation and Resource Timing).
fn forward_hop_event(hops: &NavigationHops, event: pyro_net::ResponseEvent) {
    let mut inner = hops.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let event = match event {
        pyro_net::ResponseEvent::Response(mut head) if inner.redirects > 0 => {
            head.timing.redirect_count = head.timing.redirect_count.saturating_add(inner.redirects);
            head.timing.redirect_end = inner.redirect_end.or(head.timing.redirect_end);
            head.timing.cross_origin_redirect |= inner.cross_origin;
            pyro_net::ResponseEvent::Response(head)
        }
        other => other,
    };
    (inner.sink)(event);
}

/// What a redirect response of a navigation leads to.
enum Hop {
    /// The events to give the loader: the navigation ends here.
    Deliver(Vec<pyro_net::ResponseEvent>),
    /// The next request.
    Next { req: pyro_net::Request, client: pyro_net::NetClient, page: PageId },
}

/// `Location` as Fetch reads it: a header value's bytes, a non-ASCII one percent-encoded.
fn redirect_location(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii() {
            text.push(char::from(b));
        } else {
            text.push_str(&format!("%{b:02X}"));
        }
    }
    text
}

/// Fetch "HTTP-redirect fetch" step 12 and the credential strip: a redirect `status` turns a POST
/// (301/302) or any other non-GET/HEAD method (303) into a body-less GET, and a cross-origin hop
/// drops `Authorization` and `Cookie`. Applied to `req`, the request the hop that got the redirect
/// sent, so the next hop continues from that hop's method and body.
fn carry_redirect(req: &mut pyro_net::Request, status: pyro_net::http::StatusCode, from: &url::Url, to: &url::Url) {
    use pyro_net::http::{header, Method, StatusCode};
    let cross_origin = from.origin() != to.origin();
    let prev_cross = req
        .origin
        .as_deref()
        .or(req.initiator_origin.as_deref())
        .and_then(|o| url::Url::parse(o).ok())
        .or_else(|| req.referrer.clone())
        .is_some_and(|u| pyro_net::referrer::FetchSite::of(Some(&u), from) == pyro_net::referrer::FetchSite::CrossSite);
    if prev_cross || pyro_net::referrer::FetchSite::of(Some(from), to) == pyro_net::referrer::FetchSite::CrossSite {
        req.cross_site_redirect = true;
    }
    if (status == StatusCode::SEE_OTHER && req.method != Method::HEAD && req.method != Method::GET)
        || (matches!(status.as_u16(), 301 | 302) && req.method == Method::POST)
    {
        req.method = Method::GET;
        req.body = None;
        for name in [header::CONTENT_TYPE, header::CONTENT_LENGTH, header::CONTENT_ENCODING, header::CONTENT_LANGUAGE, header::CONTENT_LOCATION] {
            req.headers.remove(name);
        }
    }
    if cross_origin {
        let same_origin_hop = req
            .origin
            .as_deref()
            .and_then(|o| url::Url::parse(o).ok())
            .is_some_and(|o| pyro_net::cors::same_origin(&o, from));
        if !same_origin_hop && (req.mode == pyro_net::RequestMode::Cors || !matches!(req.method, Method::GET | Method::HEAD)) {
            req.origin_tainted = true;
        }
        req.headers.remove(header::AUTHORIZATION);
        req.headers.remove(header::COOKIE);
    }
}

/// Fetch "HTTP-redirect fetch" for the redirect `head` answered the last hop with: the next
/// request, or the end of the navigation.
fn advance_hop(inner: &mut HopInner, head: pyro_net::ResponseHead) -> Hop {
    use pyro_net::http::header;
    let fail = |error: pyro_net::NetError| Hop::Deliver(vec![pyro_net::ResponseEvent::Failed(error)]);
    let status = head.status;
    let location = head.headers.get(header::LOCATION).map(|v| redirect_location(v.as_bytes()));
    let Some(location) = location.filter(|_| matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)) else {
        // No redirect to follow: the response is an ordinary one (as the client delivers a 3xx
        // without `Location`).
        let mut head = head;
        head.kind = pyro_net::ResponseKind::Basic;
        return Hop::Deliver(vec![
            pyro_net::ResponseEvent::Response(head),
            pyro_net::ResponseEvent::Finished { encoded_len: 0, decoded_len: 0 },
        ]);
    };
    let from = head.url.clone();
    let Ok(mut target) = from.join(&location) else { return fail(pyro_net::NetError::InvalidUrl) };
    // A Location without a fragment keeps the current URL's.
    if target.fragment().is_none() {
        target.set_fragment(from.fragment());
    }
    if !matches!(target.scheme(), "http" | "https") {
        return fail(pyro_net::NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
    }
    inner.redirects += 1;
    if inner.redirects > MAX_NAVIGATION_HOPS {
        return fail(pyro_net::NetError::TooManyRedirects);
    }
    if inner.req.csp.as_ref().is_some_and(|csp| !csp.allows_redirect(&target)) {
        return fail(pyro_net::NetError::Blocked(pyro_net::csp::BLOCKED_BY_CSP.into()));
    }
    // A prerender's bound (initiator origin and site) holds on the loader's hops too.
    if inner.req.prefetch_redirect_stop.as_ref().is_some_and(|stop| stop.crosses_site(&from, &target)) {
        return fail(pyro_net::NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
    }
    inner.redirect_end = Some(std::time::Instant::now());
    let cross_origin = from.origin() != target.origin();
    inner.cross_origin |= cross_origin;
    // The loader's bookkeeping of the redirect (opener policies, referrer chain).
    (inner.sink)(pyro_net::ResponseEvent::Redirect { from: from.clone(), to: target.clone(), status, headers: head.headers.clone() });
    let req = &mut inner.req;
    req.record_hop_site();
    carry_redirect(req, status, &from, &target);
    inner.chain.redirect(&from, &head.headers);
    req.referrer = inner.chain.referrer.clone();
    req.referrer_policy = inner.chain.policy;
    req.url = target;
    Hop::Next { req: req.clone(), client: inner.client.clone(), page: inner.page }
}

/// The next hop of a navigation, on the browser thread: the registration of the new URL decides
/// whether a worker sees it.
fn run_hop(browser: &mut Browser, hops: std::sync::Arc<NavigationHops>, head: pyro_net::ResponseHead) {
    if hops.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let step = {
        let mut inner = hops.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        advance_hop(&mut inner, head)
    };
    match step {
        Hop::Deliver(events) => {
            for event in events {
                forward_hop_event(&hops, event);
            }
        }
        Hop::Next { mut req, client, page } => {
            let id = client.next_request_id();
            hops.current.store(id.0, std::sync::atomic::Ordering::SeqCst);
            let sink = hop_sink(hops.clone());
            match service_worker_route(browser, page, &req, true) {
                Some(mut route) => {
                    let origin = req.url.origin();
                    let kept = {
                        let inner = hops.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        inner.last_client.as_ref().filter(|(last, _)| *last == origin).map(|(_, id)| id.clone())
                    };
                    if let (Some(id), Some(page)) = (kept, browser.page(page)) {
                        route.keep_resulting_client(&page.frames.settings.borrow().services, &id, req.frame_id.as_deref(), &origin);
                    }
                    hops.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last_client =
                        Some((origin, route.resulting_client().to_owned()));
                    req.redirect = pyro_net::RedirectMode::Manual;
                    route.dispatch(&client, id, req, sink)
                }
                None => {
                    req.redirect = pyro_net::RedirectMode::Follow;
                    // (A prerender's bound stays with the scopes the client hands back at.)
                    let bound = req.prefetch_redirect_stop.take().filter(|s| s.site_bound || s.initiator_origin.is_some());
                    let mut stop = navigation_redirect_stop(browser, page);
                    if let Some(bound) = bound {
                        let mut merged = stop.as_deref().cloned().unwrap_or_default();
                        merged.site_bound = bound.site_bound;
                        merged.initiator_site = bound.initiator_site.clone();
                        merged.initiator_origin = bound.initiator_origin.clone();
                        stop = Some(std::sync::Arc::new(merged));
                    }
                    req.prefetch_redirect_stop = stop;
                    client.fetch_with_id(id, req, sink)
                }
            }
        }
    }
}

/// URL Fragment Text Directives "remove the fragment directive": `url` without the directive of
/// its fragment (a fragment left empty is dropped), and the directives it held.
fn strip_fragment_directive(url: &str) -> Option<(String, String)> {
    if !url.contains(":~:") {
        return None;
    }
    let mut parsed = pyro_net::Url::parse(url).ok()?;
    let (fragment, directives) = {
        let (fragment, directives) = pyro_webapi::highlights::split_fragment_directive(parsed.fragment()?)?;
        (fragment.to_owned(), directives.to_owned())
    };
    parsed.set_fragment((!fragment.is_empty()).then_some(fragment.as_str()));
    Some((parsed.to_string(), directives))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentPolicyHeaders {
    pub policy: Option<String>,
    pub report_only: Option<String>,
    pub require: Option<String>,
}

/// The `Document-Policy` response header's `force-load-at-top` feature (Document Policy: a
/// structured dictionary of booleans; a bare key is true, `no-` prefixed the negation): the
/// document does not scroll on load, to a fragment (text directive or element) or to a restored
/// position.
fn force_load_at_top_policy(headers: &http::HeaderMap) -> bool {
    let mut forced = false;
    for value in headers.get_all("document-policy").iter().filter_map(|v| v.to_str().ok()) {
        for member in value.split(',') {
            let member = member.split(';').next().unwrap_or("").trim();
            let (key, value) = member.split_once('=').map_or((member, "?1"), |(k, v)| (k.trim(), v.trim()));
            let on = value != "?0";
            match key {
                "force-load-at-top" => forced = on,
                "no-force-load-at-top" => forced = !on,
                _ => {}
            }
        }
    }
    forced
}

/// The members of a structured-field dictionary (RFC 8941 § 3.2): `key[=value][;parameters]`, split at the commas that
/// are not inside a quoted string; the values are not checked here. `None` when it does not parse: an empty member, a
/// key that is not a lowercase key, an unterminated string.
fn dictionary_members(text: &str) -> Option<Vec<(String, Option<String>)>> {
    let mut members = Vec::new();
    let mut parts = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if quoted {
        return None;
    }
    parts.push(&text[start..]);
    if text.trim().is_empty() {
        return Some(members);
    }
    for part in parts {
        let part = part.trim_matches(|c| c == ' ' || c == '\t');
        // The parameters (`;name=value`) are not read; a `;` inside a quoted value is not theirs.
        let mut end = part.len();
        let mut in_string = false;
        let mut skip = false;
        for (i, c) in part.char_indices() {
            match c {
                _ if skip => skip = false,
                '\\' if in_string => skip = true,
                '"' => in_string = !in_string,
                ';' if !in_string => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let member = part[..end].trim_end_matches(|c| c == ' ' || c == '\t');
        let (key, value) = match member.split_once('=') {
            Some((k, v)) => (k, Some(v.to_owned())),
            None => (member, None),
        };
        let mut chars = key.chars();
        let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase() || c == '*');
        if !first_ok || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.' | '*')) {
            return None;
        }
        members.push((key.to_owned(), value));
    }
    Some(members)
}

/// The `Document-Policy` response header's `js-profiling` feature (JS Self-Profiling): a boolean, given as the bare
/// key or `?1` (allowed) or `?0` (not), `no-js-profiling` being the bare negation. Its `js-profiling-mode`
/// configuration point is the token `eager` or `lazy` and allows profiling too. The header is a structured
/// dictionary, several header lines being one (the later member of a key wins); if it does not parse, or a member of
/// the feature has a value of another type (`js-profiling=garbage`, `js-profiling-mode=unknown`), the whole policy is
/// invalid and nothing is allowed. A document without the policy may not construct a `Profiler` (`NotAllowedError`:
/// the default is off).
fn js_profiling_policy(headers: &http::HeaderMap) -> bool {
    let mut text = String::new();
    for value in headers.get_all("document-policy").iter() {
        let Ok(value) = value.to_str() else { return false };
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(value);
    }
    let Some(members) = dictionary_members(&text) else { return false };
    let mut allowed = false;
    for (key, value) in members {
        match (key.as_str(), value.as_deref()) {
            ("js-profiling", None | Some("?1")) => allowed = true,
            ("js-profiling", Some("?0")) | ("no-js-profiling", None) => allowed = false,
            ("js-profiling", Some(_)) | ("no-js-profiling", Some(_)) => return false,
            ("js-profiling-mode", Some("eager" | "lazy")) => allowed = true,
            ("js-profiling-mode", _) => return false,
            _ => {}
        }
    }
    allowed
}

/// The `Origin-Agent-Cluster` response header is the structured-field boolean `?1` (HTML
/// Returns the prerender initiator origin when a redirect to another origin must stop.
fn prerender_redirect_origin(
    browser: &Browser,
    kind: ResourceKind,
    page: PageId,
    frame_id: Option<&str>,
) -> Option<String> {
    let allow_cross_origin = kind == ResourceKind::Iframe
        && browser
            .page(page)
            .and_then(|p| {
                let key = frame_id.and_then(|id| p.frames.key_of(id))?;
                let parent = p.frames.parent_key(key);
                p.frames.page_dom(parent)
            })
            .is_some_and(|dom| dom.allows_prerender_cross_origin_frames());
    (!allow_cross_origin)
        .then(|| browser.page(page).and_then(|p| p.prerender.as_ref()).map(|tag| tag.origin_text()))
        .flatten()
}

fn supports_loading_mode_token(headers: &http::HeaderMap, token: &str) -> bool {
    headers.get_all("supports-loading-mode").iter().any(|v| {
        v.to_str().is_ok_and(|s| s.split(',').any(|tok| tok.trim().eq_ignore_ascii_case(token)))
    })
}

/// "obtain a similar-origin window agent": `requestsOAC`); parameters are ignored, and any other
/// value (`?0`, a malformed one) requests a site-keyed cluster.
fn origin_agent_cluster_requested(headers: &http::HeaderMap) -> bool {
    headers
        .get("origin-agent-cluster")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next().is_some_and(|item| item.trim_matches(|c| c == ' ' || c == '\t') == "?1"))
}

/// A Cross-Origin-Opener-Policy value (HTML § 7.1.3 "cross-origin opener policy value").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoopValue {
    #[default]
    UnsafeNone,
    SameOriginAllowPopups,
    SameOrigin,
    /// `same-origin` of a document that is cross-origin isolated (its COEP is `require-corp` or `credentialless`).
    SameOriginPlusCoep,
    NoopenerAllowPopups,
}

/// The Cross-Origin-Opener-Policy of a top-level browsing context's active document: its value,
/// the origin of the document, and whether it is a popup's initial about:blank document (which has
/// its creator's policy, not one of its own).
#[derive(Clone, Debug, Default)]
pub struct CoopState {
    pub value: CoopValue,
    pub origin: String,
    pub initial_blank: bool,
    /// The `report-to` endpoint name of the enforced policy (HTML "cross-origin opener policy" struct's
    /// reporting endpoint).
    pub report_to: Option<String>,
    /// The document's report-only policy (`Cross-Origin-Opener-Policy-Report-Only`).
    pub report_only: CoopPolicy,
    /// The document that owns the reporters: the committed document, or for a popup's initial
    /// about:blank document its creator's (`crate::coop_report`).
    pub reporter: Option<std::rc::Weak<pyro_webapi::PageDom>>,
    /// The virtual browsing context group (`crate::coop_report`); 0: not yet numbered.
    pub vbcg: u64,
    /// The URL a popup's first navigation requested (`initialPopupURL` of access reports).
    pub initial_popup_url: Option<String>,
    /// Access reports made already: (from the reporter's side, the other page, property).
    pub reported: Vec<(bool, u64, String)>,
}

/// A COOP value with the endpoint its reports go to (HTML § 7.1.3 "cross-origin opener policy":
/// value and reporting endpoint).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoopPolicy {
    pub value: CoopValue,
    pub report_to: Option<String>,
}

/// One response of a navigation's redirect chain with its two cross-origin opener policies
/// (enforced and report-only), the origin and URL it came from and, for a redirect (which never
/// becomes a document), the endpoints its `Reporting-Endpoints` header names.
#[derive(Clone, Debug, Default)]
pub struct CoopResponse {
    pub enforced: CoopPolicy,
    pub report_only: CoopPolicy,
    pub origin: String,
    pub url: String,
    pub endpoints: Vec<(String, pyro_net::Url)>,
}

impl CoopState {
    /// Whether a COOP reporting endpoint is named by this document's policies.
    pub(crate) fn has_reporting(&self) -> bool {
        self.report_to.is_some() || self.report_only.report_to.is_some()
    }
}

/// HTML "obtain a cross-origin opener policy" of a response for `url`: the
/// `Cross-Origin-Opener-Policy` header as a structured-field token (parameters allowed) and its
/// `report-to` parameter when that is a string; `unsafe-none` when absent, malformed, unrecognised
/// (the historical `same-site` and `unsafe-allow-outgoing` included) or sent from a context that is
/// not potentially trustworthy; `same-origin` of a response whose `Cross-Origin-Embedder-Policy` is
/// `require-corp` or `credentialless` is `same-origin-plus-COEP`.
pub(crate) fn obtain_coop(headers: &http::HeaderMap, url: &pyro_net::Url) -> CoopPolicy {
    parse_coop(headers, url, "cross-origin-opener-policy", false)
}

/// The same for `Cross-Origin-Opener-Policy-Report-Only`, whose `same-origin` is
/// `same-origin-plus-COEP` also when the response's `Cross-Origin-Embedder-Policy-Report-Only` is
/// `require-corp` or `credentialless`.
pub(crate) fn obtain_coop_report_only(headers: &http::HeaderMap, url: &pyro_net::Url) -> CoopPolicy {
    parse_coop(headers, url, "cross-origin-opener-policy-report-only", true)
}

fn parse_coop(headers: &http::HeaderMap, url: &pyro_net::Url, name: &str, report_only: bool) -> CoopPolicy {
    let trustworthy = url.scheme() == "https"
        || url.host_str().is_some_and(|h| h == "localhost" || h == "127.0.0.1" || h == "[::1]" || h.ends_with(".localhost"));
    if !trustworthy {
        return CoopPolicy::default();
    }
    // Repeated headers combine with ", ", which no single structured item parses as.
    let field = |name: &str| -> Option<String> {
        let values: Vec<&str> = headers.get_all(name).iter().map(|v| v.to_str().ok()).collect::<Option<_>>()?;
        (!values.is_empty()).then(|| values.join(", "))
    };
    let Some(coop) = field(name) else { return CoopPolicy::default() };
    let value = match pyro_webapi::coep_report::structured_item_token(&coop) {
        Some("same-origin") => {
            let isolated = obtain_embedder_policy(headers, url) != pyro_net::EmbedderPolicy::UnsafeNone
                || (report_only
                    && field("cross-origin-embedder-policy-report-only")
                        .is_some_and(|v| matches!(pyro_webapi::coep_report::structured_item_token(&v), Some("require-corp" | "credentialless"))));
            if isolated {
                CoopValue::SameOriginPlusCoep
            } else {
                CoopValue::SameOrigin
            }
        }
        Some("same-origin-allow-popups") => CoopValue::SameOriginAllowPopups,
        Some("noopener-allow-popups") => CoopValue::NoopenerAllowPopups,
        Some("unsafe-none") => CoopValue::UnsafeNone,
        _ => return CoopPolicy::default(),
    };
    CoopPolicy { value, report_to: pyro_webapi::coep_report::report_to_param(&coop) }
}

/// The COOP policies of one response of a navigation, from `from` (its URL).
pub(crate) fn coop_response(headers: &http::HeaderMap, from: &pyro_net::Url, redirect: bool) -> CoopResponse {
    let endpoints = if redirect {
        // A redirect never becomes a document: the endpoints its own header names are where the
        // reports about it go.
        let values: Vec<&str> = headers.get_all("reporting-endpoints").iter().filter_map(|v| v.to_str().ok()).collect();
        if values.is_empty() || !pyro_net::is_potentially_trustworthy_url(from) {
            Vec::new()
        } else {
            pyro_webapi::csp_report::parse_reporting_endpoints(&values.join(","), from)
        }
    } else {
        Vec::new()
    };
    // A response whose CSP `sandbox` lacks `allow-same-origin` becomes a document of an opaque
    // origin, which matches no other (HTML "match COOP" compares origins; WPT
    // coop-navigate-same-origin-csp-sandbox): the sandboxed document leaves its opener's group.
    let opaque = !redirect && {
        let values: Vec<&str> = headers.get_all(http::header::CONTENT_SECURITY_POLICY).iter().filter_map(|v| v.to_str().ok()).collect();
        !values.is_empty() && crate::frames::Sandbox::from_csp(&values.join(",")).is_some_and(|s| s.opaque)
    };
    CoopResponse {
        enforced: obtain_coop(headers, from),
        report_only: obtain_coop_report_only(headers, from),
        origin: if opaque { "null".to_owned() } else { origin_of(from.as_str()) },
        url: from.to_string(),
        endpoints,
    }
}

/// HTML "check if COOP values require a browsing context group switch": whether a navigation
/// whose response has policy `response` from `response_origin` leaves the group of the active
/// document, which has `current` from `current_origin` (`initial_blank`: it is a popup's initial
/// about:blank document, whose policy is its creator's).
pub(crate) fn coop_of_blank_navigation_in(host: &crate::frames::FrameHost, initiator: FrameKey) -> CoopResponse {
    let origin = host.with_frame(initiator, |f| f.origin.clone()).unwrap_or_else(|| "null".into());
    let mut response = if host.same_origin(initiator, FrameKey::from(initiator.page)) {
        host.coop_inherited("about:blank").pop().unwrap_or_default()
    } else {
        CoopResponse::default()
    };
    response.origin = origin;
    response.url = "about:blank".into();
    response
}

pub(crate) fn coop_requires_switch(
    initial_blank: bool,
    current: CoopValue,
    current_origin: &str,
    response: CoopValue,
    response_origin: &str,
) -> bool {
    use CoopValue::*;
    // Both `unsafe-none`: nothing isolates either side.
    if current == UnsafeNone && response == UnsafeNone {
        return false;
    }
    // A popup of a document that allows popups may stay with its opener on its initial document's
    // way to a document without a policy.
    if initial_blank && matches!(current, SameOriginAllowPopups | NoopenerAllowPopups) && response == UnsafeNone {
        return false;
    }
    if current == UnsafeNone || response == UnsafeNone {
        return true;
    }
    // `noopener-allow-popups` never matches (it is the policy of a document without openers).
    if response == NoopenerAllowPopups {
        return true;
    }
    // The same policy and the same (tuple) origin keep the group.
    !(current == response && current_origin == response_origin && current_origin != "null")
}

/// The service worker route of a loader fetch: a navigation goes to the
/// worker whose registration its URL matches (unless the page bypasses
/// service workers), any other request to the requesting document's
/// controller. `None` at the cost of one emptiness test when the context has
/// no registrations.
pub(crate) fn service_worker_route(
    browser: &Browser,
    page: PageId,
    req: &pyro_net::Request,
    document: bool,
) -> Option<pyro_webapi::LoadRoute> {
    let page = browser.page(page)?;
    if req.destination == pyro_net::Destination::WebBundle
        || req.defaults.web_bundles.as_ref().is_some_and(|wb| wb.matches_any(&req.url))
    {
        return None;
    }
    let settings = page.frames.settings.borrow();
    if !settings.services.may_route_loads() {
        return None;
    }
    if document {
        if page.bypass_service_worker {
            return None;
        }
        // A frame sandboxed into an opaque origin (without `allow-same-origin`) cannot be
        // intercepted by a service worker.
        if let Some(key) = req.frame_id.as_deref().and_then(|id| page.frames.key_of(id)) {
            if page.frames.frame(key).is_some_and(|f| f.sandbox.opaque) {
                return None;
            }
        }
        return pyro_webapi::navigation_route(&settings.services, req);
    }
    let key = page.frames.key_of(req.frame_id.as_deref()?)?;
    pyro_webapi::subresource_route(&*page.frames.page_dom(key)?, req)
}

/// The document whose timeline gets the Resource Timing entry of `request`:
/// the requesting frame's current document, or for an iframe's navigation
/// the document of the frame's parent.
/// The CSP destination of a browser-loader request (`None`: a top-level navigation or a
/// download, which no fetch directive governs).
pub(crate) fn csp_dest(request: &FetchRequest) -> Option<pyro_net::csp::RequestDest> {
    use pyro_net::csp::RequestDest;
    Some(match request.kind {
        ResourceKind::Script => RequestDest::Script,
        ResourceKind::ModuleScript => request.module.map_or(RequestDest::Script, pyro_webapi::csp::module_dest),
        ResourceKind::Stylesheet => RequestDest::Style,
        ResourceKind::Iframe => RequestDest::Frame,
        ResourceKind::Image | ResourceKind::Icon | ResourceKind::SvgImage => RequestDest::Image,
        ResourceKind::Font => RequestDest::Font,
        ResourceKind::Audio | ResourceKind::Video | ResourceKind::Track => RequestDest::Media,
        ResourceKind::Object => RequestDest::Object,
        ResourceKind::Embed => RequestDest::Embed,
        // `<link rel=preload as=fetch>`: the empty destination, connect-src.
        ResourceKind::Fetch | ResourceKind::Preconnect => RequestDest::Empty,
        // `<link rel=prefetch>`: default-src, or any fetch directive that allows it (Chrome).
        ResourceKind::Prefetch => RequestDest::Prefetch,
        // A compression dictionary: connect-src (Fetch's "compression-dictionary" destination).
        ResourceKind::Dictionary => RequestDest::Empty,
        ResourceKind::Document | ResourceKind::Download => return None,
        // A header-supplied rule set is exempt from the document's CSP (WPT's
        // `out-of-document-rule-set` CSPExemption case).
        ResourceKind::SpeculationRules | ResourceKind::WebBundle => return None,
        ResourceKind::Template { .. } => RequestDest::Script,
    })
}

pub(crate) fn csp_request_for(request: &FetchRequest, url: url::Url, dest: pyro_net::csp::RequestDest) -> pyro_net::csp::CspRequest {
    let mut check = pyro_net::csp::CspRequest::new(url, dest);
    check.is_imageset = request.initiator == Some(pyro_webapi::resource_timing::Initiator::Imageset);
    check.is_track = request.kind == ResourceKind::Track;
    check
}

impl Browser {
    /// CSP for `request` made by the element `el` (a `<link>`'s style sheet or preload): the
    /// pre-request check with `el`'s nonce (style sheets and script preloads match
    /// nonce-sources; a link is never parser-inserted for `'strict-dynamic'`), violations at
    /// the document. On `Ok` the request carries the guard (so the loader does not check it
    /// again as unattributed) and `done` reports what the guard's redirect and response checks
    /// found; on `Err` (blocked) `done` gets the network error in a later task.
    pub(crate) fn nonce_csp_check(
        &mut self,
        page: FrameKey,
        request: &mut FetchRequest,
        nonce: &str,
        done: FetchDone,
    ) -> Option<FetchDone> {
        let Some(dest) = csp_dest(request) else { return Some(done) };
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return Some(done) };
        let Ok(url) = url::Url::parse(&request.url) else { return Some(done) };
        let mut check = csp_request_for(request, url, dest);
        check.initiator = pyro_net::csp::ScriptInitiator::Element { nonce: nonce.to_owned(), parser_inserted: false };
        match pyro_webapi::csp::check_request(&bindings, check, None) {
            Ok(None) => Some(done),
            Ok(Some(guard)) => {
                request.csp = Some(guard.clone());
                Some(Box::new(move |b: &mut Browser, result| {
                    pyro_webapi::csp::report_guard(&bindings, Some(&guard), None);
                    done(b, result)
                }))
            }
            Err(_) => {
                let error = format!("{} {}", pyro_net::csp::BLOCKED_BY_CSP, request.url);
                self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                None
            }
        }
    }

    pub(crate) fn element_csp_check(
        &mut self,
        page: FrameKey,
        request: &mut FetchRequest,
        el: NodeId,
        done: FetchDone,
    ) -> Option<FetchDone> {
        let Some(dest) = csp_dest(request) else { return Some(done) };
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return Some(done) };
        let Ok(url) = url::Url::parse(&request.url) else { return Some(done) };
        let mut check = csp_request_for(request, url, dest);
        let parser_inserted = request.kind != ResourceKind::ModuleScript
            && bindings
                .dom
                .borrow()
                .element(el)
                .is_ok_and(|e| e.flags & pyro_dom::node::element_flags::PARSER_INSERTED != 0);
        check.initiator = pyro_webapi::csp::element_initiator(&bindings, el, parser_inserted);
        match pyro_webapi::csp::check_request(&bindings, check, None) {
            Ok(None) => Some(done),
            Ok(Some(guard)) => {
                request.csp = Some(guard.clone());
                Some(Box::new(move |b: &mut Browser, result| {
                    pyro_webapi::csp::report_guard(&bindings, Some(&guard), None);
                    done(b, result)
                }))
            }
            Err(_) => {
                let error = format!("{} {}", pyro_net::csp::BLOCKED_BY_CSP, request.url);
                self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                None
            }
        }
    }
}

/// CSP for a request its initiator did not check (`request.csp` unset): the requesting
/// document's pre-request check (`img-src`, `style-src-elem`, `font-src`, `media-src`,
/// `frame-src` against the parent, `object-src`), its violations at the document, and a guard
/// for the redirects whose findings are reported when the fetch completes. The engine's script
/// requests are checked by their initiators (`script_csp_check`), and speculation skips what a
/// policy governs; a script request that still arrives unchecked is checked unattributed and
/// silently (its element, if any, reports for itself), and blocked when a policy blocks it.
/// `None` when blocked: `done` then gets a network error in a later task.
fn csp_precheck(browser: &mut Browser, mut request: FetchRequest, done: FetchDone) -> Option<(FetchRequest, FetchDone)> {
    if request.kind == ResourceKind::Iframe {
        if let (Some(document), Ok(url)) = (requesting_document(browser, &request), url::Url::parse(&request.url)) {
            if !pyro_webapi::fetch::lna_allowed(&document, &url) {
                let error = format!("net::ERR_BLOCKED_BY_LOCAL_NETWORK_ACCESS {}", request.url);
                browser.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                return None;
            }
        }
    }
    if request.csp.is_some() || request.initiator == Some(pyro_webapi::resource_timing::Initiator::EarlyHints) {
        return Some((request, done));
    }
    let Some(dest) = csp_dest(&request) else { return Some((request, done)) };
    let Some(document) = requesting_document(browser, &request) else { return Some((request, done)) };
    if request.kind == ResourceKind::Image && document.is_image_document_url(&request.url) {
        return Some((request, done));
    }
    let Some(list) = pyro_webapi::csp::policy_list(&document) else { return Some((request, done)) };
    let Ok(url) = url::Url::parse(&request.url) else { return Some((request, done)) };
    let silent = matches!(request.kind, ResourceKind::Script | ResourceKind::ModuleScript);
    let check = csp_request_for(&request, url, dest);
    let outcome = list.pre_request(&check);
    if !silent {
        pyro_webapi::csp::report(&document, outcome.violations, None);
    }
    if outcome.blocked {
        let error = format!("{} {}", pyro_net::csp::BLOCKED_BY_CSP, request.url);
        browser.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
        return None;
    }
    if silent {
        return Some((request, done));
    }
    let guard = pyro_net::csp::RequestCsp::new(list, check);
    request.csp = Some(guard.clone());
    let done: FetchDone = Box::new(move |b, result| {
        pyro_webapi::csp::report_guard(&document, Some(&guard), None);
        done(b, result)
    });
    Some((request, done))
}

fn requesting_document(browser: &Browser, request: &FetchRequest) -> Option<Rc<pyro_webapi::PageDom>> {
    let frames = &browser.page(request.page)?.frames;
    let key = frames.key_of(request.frame_id.as_deref()?)?;
    let key = match request.kind {
        ResourceKind::Iframe => frames.key_of(&browser.doc(key)?.main_frame.parent.clone()?.0)?,
        _ => key,
    };
    frames.page_dom(key)
}

/// The cookie jar of the credentialless partition `request`, made by document `d`, belongs to: `d`'s own
/// when it is credentialless (its tree is), and for the navigation of a child frame of `d` whose
/// container has the `credentialless` attribute the partition of `d`'s top-level document (taken as
/// the navigation began). `None`: the browser context's jar.
fn anonymous_cookies(browser: &Browser, request: &FetchRequest, d: Option<&Rc<pyro_webapi::PageDom>>) -> Option<pyro_net::cookies::EphemeralCookies> {
    if let Some(anonymous) = d.and_then(|d| d.anonymous()) {
        return Some(anonymous.cookies);
    }
    let frames = browser.page(request.page)?.frames.clone();
    let key = request.frame_id.as_deref().and_then(|id| frames.key_of(id));
    let credentialless = match (d, key) {
        // The document is known and is not in the partition: only a navigation's own container decides.
        (Some(_), Some(key)) => request.kind == ResourceKind::Iframe && browser.doc(key)?.main_frame.fullscreen_container.credentialless,
        (Some(_), None) => false,
        // No document: the frame's own container and its ancestors' say (a document of the tree is
        // credentialless iff a container on its path is).
        (None, Some(mut key)) => loop {
            if browser.doc(key).is_some_and(|doc| doc.main_frame.fullscreen_container.credentialless) {
                break true;
            }
            let parent = frames.parent_key(key);
            if parent == key {
                break false;
            }
            key = parent;
        },
        (None, None) => false,
    };
    if !credentialless {
        return None;
    }
    match frames.page_dom(crate::frames::FrameKey { page: request.page, child: None }) {
        Some(root) => Some(root.credentialless_partition().anonymous().cookies),
        // The tree's root document is gone: an empty jar of its own, never the normal one.
        None => Some(Default::default()),
    }
}

/// Storage Access API: whether the navigation of a child frame that `request` is keeps the storage
/// access its current document was granted: to a document of the same origin, started by the frame
/// itself or by a document of the target's site (its container's `src` change included; one from
/// another site, the top-level page's, does not keep it). The loader is noted, so that
/// the document it commits takes the grant (`bindings::create`).
fn keeps_storage_access(browser: &Browser, request: &FetchRequest, url: &pyro_net::Url) -> bool {
    let (Some(frame_id), Some(loader_id)) = (request.frame_id.as_deref(), request.loader_id.as_ref()) else { return false };
    let Some(host) = browser.page(request.page).map(|p| p.frames.clone()) else { return false };
    let Some(key) = host.key_of(frame_id) else { return false };
    if !host.page_dom(key).is_some_and(|d| d.storage_access_granted()) {
        return false;
    }
    let same_origin = frame_origin(browser, request.page, frame_id).is_some_and(|o| o != "null" && o == origin_of(url.as_str()));
    let same_site_reload = matches!(request.purpose, Some(Purpose::Navigation { self_initiated_reload: true, .. }));
    let same_site_initiator = same_site_reload
        || request
            .referrer
            .as_deref()
            .and_then(|r| pyro_net::Url::parse(r).ok())
            .is_some_and(|r| pyro_net::cookies::partition_key(&r).is_some() && pyro_net::cookies::partition_key(&r) == pyro_net::cookies::partition_key(url));
    if !(same_origin && same_site_initiator) {
        return false;
    }
    let mut carry = host.storage_access_carry.borrow_mut();
    if carry.len() >= 64 {
        carry.clear();
    }
    carry.insert(loader_id.clone(), origin_of(url.as_str()));
    true
}

/// `Object` or `Embed` when the child frame `request` navigates is the nested browsing context of
/// an `<object>` or `<embed>` of `parent` (its owner element), else `None` (an `<iframe>`).
fn embedding_destination(browser: &Browser, request: &FetchRequest, parent: &pyro_webapi::PageDom) -> Option<pyro_net::Destination> {
    let frames = &browser.page(request.page)?.frames;
    let key = frames.key_of(request.frame_id.as_deref()?)?;
    let owner = frames.with_frame(key, |f| f.owner)??;
    let dom = parent.dom.borrow();
    if !dom.is_document_object(owner) {
        return None;
    }
    match &*dom.element(owner).ok()?.name.local {
        "object" => Some(pyro_net::Destination::Object),
        "embed" => Some(pyro_net::Destination::Embed),
        _ => None,
    }
}

/// The referrer source and policy `request` is sent with: its own policy,
/// else the policy of the document of its frame (for a navigation without
/// one: the frame's current document, which started it).
pub(crate) fn request_referrer(browser: &Browser, request: &FetchRequest) -> pyro_net::referrer::ReferrerChain {
    let referrer = request.referrer.as_deref().and_then(|r| url::Url::parse(r).ok());
    // The document's policy is read only when a referrer could be sent.
    let policy = match (&referrer, request.referrer_policy) {
        (_, Some(policy)) => policy,
        (None, None) => Default::default(),
        (Some(_), None) => request
            .frame_id
            .as_deref()
            .and_then(|id| browser.page(request.page)?.frames.key_of(id))
            .and_then(|key| browser.page(request.page)?.frames.page_dom(key))
            .map(|page_dom| page_dom.referrer_policy())
            .unwrap_or_default(),
    };
    pyro_net::referrer::ReferrerChain::new(referrer, policy)
}

/// The state of `node`'s `referrerpolicy` attribute: the policy its request
/// is sent with (`None`: its document's).
///
/// HTML defines the attribute on `a`, `area`, `img`, `iframe`, `link` and `script`; on `object`,
/// `embed`, `frame`, `<video src>`, `<audio>`, `<source>` and `<link rel=icon>` it is no referrer
/// policy attribute and the request keeps the document's policy (WPT
/// referrer-policy/generic/unsupported-elements; Chrome ignores it there, measured). Chrome also
/// honours it on `<video poster>` and `<input type=image>`, whose requests the renderer makes
/// (`blitz-dom` `load_image`, not this function); an SVG `<image href>` honours it in Chrome too
/// and does not here yet. Read only when the attribute is present, so the usual element costs one
/// attribute lookup.
pub(crate) fn element_referrer_policy(dom: &pyro_dom::Dom, node: NodeId) -> Option<pyro_net::ReferrerPolicy> {
    let value = dom.get_attribute(node, "referrerpolicy").ok().flatten()?;
    let name = dom.tag_name(node).ok()?;
    let name = name.to_ascii_lowercase();
    // (An image button is requested as an `<img>` is: `images.rs` makes its page-side request.)
    let image_button = name == "input"
        && dom.get_attribute(node, "type").ok().flatten().is_some_and(|t| t.eq_ignore_ascii_case("image"));
    let template_src = name == "template" && dom.get_attribute(node, "for").ok().flatten().is_some();
    (image_button || template_src || matches!(name.as_str(), "a" | "area" | "img" | "iframe" | "link" | "script"))
        .then(|| pyro_net::ReferrerPolicy::from_attribute(Some(value)))
        .flatten()
}

/// The policy a frame's container (`<iframe referrerpolicy>`) navigates it
/// with: its own state, else the policy of its document (`parent`), which
/// is the request's client (not the frame's current document).
pub(crate) fn container_referrer_policy(
    dom: &pyro_dom::Dom,
    owner: NodeId,
    parent: Option<&pyro_webapi::PageDom>,
) -> Option<pyro_net::ReferrerPolicy> {
    element_referrer_policy(dom, owner).or_else(|| parent.map(|p| p.referrer_policy()))
}

/// The referrer policy of the document that holds the frame of `key`: what
/// an `about:srcdoc` document starts with (its policy container is a clone
/// of its container document's), until a `<meta name=referrer>` of its own.
pub(crate) fn parent_referrer_policy(browser: &Browser, key: FrameKey) -> Option<pyro_net::ReferrerPolicy> {
    let parent = browser.doc(key)?.main_frame.parent.clone()?;
    let page = browser.page(key.page)?;
    let parent = page.frames.key_of(&parent.0)?;
    Some(page.frames.page_dom(parent)?.referrer_policy())
}

/// The serialized origin of the parent of frame `frame_id`.
fn parent_origin(browser: &Browser, page: PageId, frame_id: Option<&str>) -> Option<String> {
    let key = browser.page(page)?.frames.key_of(frame_id?)?;
    let parent = browser.doc(key)?.main_frame.parent.clone()?;
    frame_origin(browser, page, &parent.0)
}

/// The serialized origin of frame `id`'s document, read in place (the
/// loader asks for it on every subresource; `Browser::frame` would clone
/// the whole frame, realms included, to answer).
fn frame_origin(browser: &Browser, page: PageId, id: &str) -> Option<String> {
    let key = browser.page(page)?.frames.key_of(id)?;
    Some(browser.doc(key)?.main_frame.origin.clone())
}

/// (MIME, body, response delay) per URL.
type StaticEntry = (String, Vec<u8>, Duration);

/// In-memory loader for tests and `Page.setDocumentContent`-style use.
#[derive(Default)]
pub struct StaticLoader {
    entries: RefCell<std::collections::HashMap<String, StaticEntry>>,
    /// The `Content-Security-Policy` header value served with a URL.
    csp: RefCell<std::collections::HashMap<String, String>>,
    /// The `Allow-CSP-From` header value served with a URL.
    allow_csp_from: RefCell<std::collections::HashMap<String, String>>,
    /// The `Cross-Origin-Opener-Policy` header value served with a URL.
    coop: RefCell<std::collections::HashMap<String, String>>,
    /// The `Integrity-Policy` header value served with a URL.
    integrity_policy: RefCell<std::collections::HashMap<String, String>>,
    /// The `Integrity-Policy-Report-Only` header value served with a URL.
    integrity_policy_report_only: RefCell<std::collections::HashMap<String, String>>,
    /// Each request's URL and the `Sec-Required-CSP` the network loader would send with it.
    pub required_csp: RefCell<Vec<(String, Option<String>)>>,
    pub log: RefCell<Vec<String>>,
    /// The `Referrer-Policy` header value served with a URL.
    referrer_policy: RefCell<std::collections::HashMap<String, String>>,
    /// Each request's URL and the `Referer` the network loader would send
    /// with it (its referrer under its policy), in request order.
    pub referers: RefCell<Vec<(String, Option<String>)>>,
    /// Each navigation request's URL and the initiator origin it carried (`FetchRequest::initiator_origin`),
    /// in request order; only documents and frames are logged.
    pub initiators: RefCell<Vec<(String, Option<String>)>>,
}

impl StaticLoader {
    pub fn insert(&self, url: &str, mime: &str, body: &str, delay: Duration) {
        self.insert_bytes(url, mime, body.as_bytes(), delay);
    }
    pub fn insert_bytes(&self, url: &str, mime: &str, body: &[u8], delay: Duration) {
        self.entries.borrow_mut().insert(url.to_string(), (mime.to_string(), body.to_vec(), delay));
    }
    /// Serves `url` with a `Content-Security-Policy: {policy}` header.
    pub fn set_csp(&self, url: &str, policy: &str) {
        self.csp.borrow_mut().insert(url.to_string(), policy.to_string());
    }
    /// Serves `url` with an `Allow-CSP-From: {value}` header.
    pub fn set_coop(&self, url: &str, value: &str) {
        self.coop.borrow_mut().insert(url.to_owned(), value.to_owned());
    }
    pub fn set_integrity_policy(&self, url: &str, value: &str) {
        self.integrity_policy.borrow_mut().insert(url.to_string(), value.to_string());
    }
    pub fn set_integrity_policy_report_only(&self, url: &str, value: &str) {
        self.integrity_policy_report_only.borrow_mut().insert(url.to_string(), value.to_string());
    }
    pub fn set_allow_csp_from(&self, url: &str, value: &str) {
        self.allow_csp_from.borrow_mut().insert(url.to_string(), value.to_string());
    }
    /// The `Sec-Required-CSP` of the last request for `url`: `None` if it was not requested,
    /// `Some(None)` if it was sent without one.
    pub fn required_csp_of(&self, url: &str) -> Option<Option<String>> {
        self.required_csp.borrow().iter().rev().find(|(u, _)| u == url).map(|(_, p)| p.clone())
    }
    /// Serves `url` with a `Referrer-Policy: {policy}` header.
    pub fn set_referrer_policy(&self, url: &str, policy: &str) {
        self.referrer_policy.borrow_mut().insert(url.to_string(), policy.to_string());
    }
    /// The `Referer` of the last request for `url`: `None` if it was not
    /// requested, `Some(None)` if it was sent without one.
    pub fn referer_of(&self, url: &str) -> Option<Option<String>> {
        self.referers.borrow().iter().rev().find(|(u, _)| u == url).map(|(_, r)| r.clone())
    }
    /// The initiator origin of the last navigation to `url`: `None` if it was not requested,
    /// `Some(None)` if nobody's document started it.
    pub fn initiator_of(&self, url: &str) -> Option<Option<String>> {
        self.initiators.borrow().iter().rev().find(|(u, _)| u == url).map(|(_, o)| o.clone())
    }
}

impl ResourceLoader for StaticLoader {
    fn fetch(&self, browser: &mut Browser, request: FetchRequest, done: FetchDone) {
        let start = request.part.map_or(0, |p| p.start);
        self.log.borrow_mut().push(if start > 0 {
            format!("{} bytes={start}-", request.url)
        } else {
            request.url.clone()
        });
        let sent_referrer =
            url::Url::parse(&request.url).ok().and_then(|u| request_referrer(browser, &request).header(&u));
        self.referers.borrow_mut().push((request.url.clone(), sent_referrer.clone()));
        let sent_required = request.required_csp.clone().filter(|_| request.kind == ResourceKind::Iframe);
        self.required_csp.borrow_mut().push((request.url.clone(), sent_required));
        let document = matches!(request.kind, ResourceKind::Document | ResourceKind::Iframe);
        if document {
            self.initiators.borrow_mut().push((request.url.clone(), request.initiator_origin.clone()));
        }
        let sent_referrer = document.then(|| sent_referrer.unwrap_or_default());
        let referrer_policy = self
            .referrer_policy
            .borrow()
            .get(&request.url)
            .and_then(|v| pyro_net::ReferrerPolicy::from_header([v.as_str()]));
        let entry = self.entries.borrow().get(&request.url).cloned();
        let csp = self.csp.borrow().get(&request.url).cloned();
        let allow_csp_from = self.allow_csp_from.borrow().get(&request.url).cloned().filter(|_| document);
        // The document's COOP response (with the CSP `sandbox` that makes its origin opaque).
        let coop_response = self.coop.borrow().get(&request.url).cloned().filter(|_| document).and_then(|value| {
            let mut headers = http::HeaderMap::new();
            headers.insert("cross-origin-opener-policy", value.parse().ok()?);
            if let Some(csp) = &csp {
                headers.insert(http::header::CONTENT_SECURITY_POLICY, csp.parse().ok()?);
            }
            Some(coop_response(&headers, &pyro_net::Url::parse(&request.url).ok()?, false))
        });
        let integrity_policy = self.integrity_policy.borrow().get(&request.url).cloned().filter(|_| document);
        let integrity_policy_report_only =
            self.integrity_policy_report_only.borrow().get(&request.url).cloned().filter(|_| document);
        let url = request.url;
        let part = request.part;
        let delay = entry.as_ref().map_or(Duration::ZERO, |e| e.2);
        let id = browser.register_completion(done);
        browser.scheduler().set_timer(delay, false, true, move |b| {
            let result = match entry.clone() {
                Some((mime, mut body, _)) => {
                    // A `part` request: the range, cut as the network
                    // loader cuts it (all bytes arrive at once here).
                    let status = if start > 0 && (start as usize) < body.len() {
                        body.drain(..start as usize);
                        206
                    } else {
                        200
                    };
                    let total = body.len() as u64;
                    let mut checked = pyro_webapi::BodyPart::FIRST_CHECK;
                    let mut keep = None;
                    if let Some(part) = &part {
                        while keep.is_none() && checked <= body.len().min(part.limit) {
                            let at = checked;
                            keep = body_cut(part, &body[..at], Some(total), &mut checked);
                        }
                        keep = keep.or_else(|| (body.len() > part.limit).then_some(part.limit));
                    }
                    let partial = keep.filter(|&k| k < body.len()).map(|k| {
                        body.truncate(k);
                        pyro_webapi::Partial { total: Some(total) }
                    });
                    Ok(Resource {
                        url: url.clone(),
                        status,
                        mime,
                        charset: None,
                        multipart_boundary: None,
                        body: body.into(),
                        immutable_local: true,
                        content_disposition: None,
                        header_csp: csp.clone(),
                        allow_csp_from: allow_csp_from.clone(),
                        refresh: None,
                        content_language: None, content_dpr: None,
                        last_modified: None,
                        reporting_endpoints: None, permissions_policy: None,
                        connection_allowlist: None,
                        link_fetches: Vec::new(),
                        integrity_headers: None,
                        integrity_policy: pyro_webapi::integrity_policy::IntegrityPolicy::from_headers(
                            integrity_policy.as_deref(),
                            integrity_policy_report_only.as_deref(),
                        )
                        .map(std::sync::Arc::new),
                        x_frame_options: None,
                        allow_connection_allowlist_from: None,
                        dictionary_links: Vec::new(),
                        speculation_rules: Vec::new(),
                        no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
                        referrer_policy,
                        origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
                        embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
                        embedder_reporting: Default::default(),
                        coop: coop_response.clone().into_iter().collect(),
                        sent_referrer: sent_referrer.clone(),
                        timing: None,
                        partial,
                        nosniff: false,
                        opaque: false,
                        cors_same_origin: false,
                    })
                }
                None => Err(format!("net::ERR_FILE_NOT_FOUND {url}")),
            };
            b.complete_fetch(id, result);
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptType {
    Classic,
    Module,
}

pub(crate) struct ResourceNode {
    pub(crate) dom: DomRef,
    pub(crate) node: NodeId,
}

impl Drop for ResourceNode {
    fn drop(&mut self) {
        self.dom.borrow_mut().release(self.node);
    }
}

pub(crate) struct PendingScript {
    element: Rc<ResourceNode>,
    ty: ScriptType,
    url: String,
    /// `None` until fetched (inline scripts start as `Some`).
    source: Option<Result<String, String>>,
    /// From an external file (a `src`): only such a script gets `load`.
    external: bool,
}

/// HTML "list of scripts that will execute in order as soon as possible" of
/// a frame's document: script-inserted external scripts that are neither
/// `async` nor force async (`script.async = false`). Each runs once it and
/// every script before it are fetched; each delays the document's `load`
/// (`counted`, when the document has a `DocumentLoad`). The list belongs to
/// the document of `loader`: another document's load starts a new one.
#[derive(Default)]
pub(crate) struct InOrderScripts {
    loader: Option<LoaderId>,
    list: VecDeque<(Rc<RefCell<PendingScript>>, bool)>,
}

enum ParsePhase {
    /// Whole body (or next streamed chunk) not yet fed.
    Feed(bytes::Bytes),
    /// Body fed; continue the tokenizer.
    Resume,
    /// Current streamed chunks exhausted; waiting for more data or EOF.
    WaitForData,
    /// Flush the decoder at end of input.
    Finish,
    /// Flushed; continue until no more scripts, then end.
    FinishResume,
    Done,
}

/// Loading state of a frame's document.
pub(crate) struct DocumentLoad {
    pub loader_id: LoaderId,
    url: String,
    pub(crate) dom: DomRef,
    pub(crate) parser: Option<DocumentParser>,
    /// Requests started ahead of the parser (`speculate`).
    pub(crate) speculation: crate::speculate::Speculation,
    phase: ParsePhase,
    /// Fetch completion id when streaming incremental HTML chunks.
    stream_id: Option<u64>,
    /// Chunks received while the parser was blocked or busy.
    pending_chunks: VecDeque<bytes::Bytes>,
    /// Whether the network stream has ended (true immediately for non-streaming loads).
    stream_eof: bool,
    blocked: bool,
    /// A parser-blocking script waiting for blocking stylesheets, with the
    /// child text content an inline one had at its end tag (HTML takes the
    /// source text there; later changes to the element do not count), and
    /// its cryptographic nonce then (CSP's inline check is part of "prepare
    /// the script element", at the end tag).
    stylesheet_blocked_script: Option<(Rc<ResourceNode>, Option<String>, Option<String>)>,
    /// A parser-blocking script paused by `prerender_until_script`.
    prerender_paused_script: Option<(Rc<ResourceNode>, Option<String>, Option<String>)>,
    /// Async scripts whose fetch finished while `prerender_until_script` paused execution.
    prerender_paused_async: Vec<Box<dyn FnOnce(&mut Browser)>>,
    /// The frame's `PageNav::stop_count` when this load began: a different
    /// count means `document.open()` aborted it (HTML "abort" stops "the end",
    /// so no deferred script of it runs and it fires no DOMContentLoaded).
    stops: u64,
    /// The frame's `PageNav::abort_count` when this load began: a different
    /// count means `window.stop()` aborted it ([`Browser::abort_document_load`]).
    aborts: u64,
    deferred: VecDeque<Rc<RefCell<PendingScript>>>,
    /// A deferred module is evaluating; wait for its promise.
    awaiting_module: bool,
    parsing_done: bool,
    dcl_queued: bool,
    dcl_fired: bool,
    load_fired: bool,
    async_pending: usize,
    inline_module_seq: u32,
}

/// The realm's ES module source: fetches through the page's loader.
struct PageModuleFetcher {
    page: FrameKey,
    sched: pyro_runtime::Scheduler<Browser>,
    fetches: Rc<ModuleFetches>,
    /// For a worklet's module graph (`ModuleFetcher::for_worklet_graph`): the graph's credentials
    /// mode, with which every module is fetched, outside the document's module map (`preloads`).
    worklet_credentials: Option<pyro_net::Credentials>,
    /// Referrer-Policy response header of the worklet's entry module script, if any.
    worklet_referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// That worklet's module map, where each module this fetcher loads is recorded.
    worklet_modules: Option<(pyro_js::WorkletModuleMap, u64)>,
    /// Fetches in flight of JSON, CSS and text modules by URL and type, with
    /// the requests that joined each (HTML module map: an entry being fetched
    /// collects callbacks). The engine asks once per load until one settles;
    /// JavaScript modules join in the document's shared module fetches
    /// (`Browser::fetch_imported_module`). Nothing stays once a fetch settles.
    typed_in_flight: TypedModuleFetches,
}

type TypedModuleFetches = Rc<RefCell<std::collections::HashMap<(String, ModuleType), Vec<ModuleRequest>>>>;

/// A worklet module's entry in its worklet's module map while it is fetched. It is marked fetched
/// before its source goes to the engine (which may run the rest of the graph, and script waiting on
/// it, before returning) and unmarked if the engine rejects it; dropped with a fetch that never
/// completed, it takes the module out of the map. "Fetched" says nothing of the module's imports:
/// `addModule()` of it waits for its graph (paint_worklet.rs `await_graph`).
struct WorkletEntry {
    modules: pyro_js::WorkletModuleMap,
    url: String,
    graph: u64,
    loaded: std::cell::Cell<bool>,
}

impl WorkletEntry {
    fn new(modules: pyro_js::WorkletModuleMap, url: &str, graph: u64) -> WorkletEntry {
        modules.borrow_mut().insert(url.to_owned(), pyro_js::WorkletModule { fetched: false, graph });
        WorkletEntry { modules, url: url.to_owned(), graph, loaded: std::cell::Cell::new(false) }
    }

    fn set_loaded(&self, loaded: bool) {
        self.loaded.set(loaded);
        let mut modules = self.modules.borrow_mut();
        if loaded {
            modules.insert(self.url.clone(), pyro_js::WorkletModule { fetched: true, graph: self.graph });
        } else {
            modules.remove(&self.url);
        }
    }
}

impl Drop for WorkletEntry {
    fn drop(&mut self) {
        let mut modules = self.modules.borrow_mut();
        if !self.loaded.get() && modules.get(&self.url).is_some_and(|m| !m.fetched) {
            modules.remove(&self.url);
        }
    }
}

/// The module fetches of a realm in flight, and who waits for there to be
/// none ([`ModuleFetcher::when_idle`]).
#[derive(Default)]
struct ModuleFetches {
    in_flight: std::cell::Cell<usize>,
    failed: std::cell::Cell<u64>,
    idle: RefCell<Vec<Box<dyn FnOnce()>>>,
}

/// One fetch in flight: from the request until its result is handed to the
/// engine, or the request is dropped.
struct InFlight(Rc<ModuleFetches>);

impl InFlight {
    fn new(fetches: &Rc<ModuleFetches>) -> InFlight {
        fetches.in_flight.set(fetches.in_flight.get() + 1);
        InFlight(fetches.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let left = self.0.in_flight.get() - 1;
        self.0.in_flight.set(left);
        if left == 0 {
            let waiters = std::mem::take(&mut *self.0.idle.borrow_mut());
            for then in waiters {
                then();
            }
        }
    }
}

impl ModuleFetcher for PageModuleFetcher {
    fn document_base_url(&self, realm: &Realm) -> Option<String> {
        let page = pyro_webapi::target::page_of(&realm.scope().ok()?).ok()?;
        let dom = page.dom.try_borrow().ok()?;
        dom.document_base_url(page.document()).ok().map(str::to_owned)
    }

    fn when_idle(&self, then: Box<dyn FnOnce()>) {
        if self.fetches.in_flight.get() == 0 {
            then();
        } else {
            self.fetches.idle.borrow_mut().push(then);
        }
    }

    fn busy(&self) -> bool {
        self.fetches.in_flight.get() > 0
    }

    fn failed_fetches(&self) -> u64 {
        self.fetches.failed.get()
    }

    fn for_worklet_graph(
        &self,
        credentials: &str,
        referrer_policy: Option<&str>,
        modules: pyro_js::WorkletModuleMap,
        graph: u64,
    ) -> Option<Rc<dyn ModuleFetcher>> {
        let credentials = match credentials {
            "omit" => pyro_net::Credentials::Omit,
            "include" => pyro_net::Credentials::Include,
            _ => pyro_net::Credentials::SameOrigin,
        };
        let worklet_referrer_policy = referrer_policy.and_then(|v| pyro_net::ReferrerPolicy::from_header([v]));
        Some(Rc::new(PageModuleFetcher {
            page: self.page,
            sched: self.sched.clone(),
            fetches: Rc::default(),
            worklet_credentials: Some(credentials),
            worklet_referrer_policy,
            worklet_modules: Some((modules, graph)),
            typed_in_flight: Rc::default(),
        }))
    }

    fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest) {
        if url.starts_with("https://opaque.invalid/") {
            if let Ok(scope) = realm.scope() {
                if let Err(e) = request.reject(&scope, &JsError::type_error("Failed to resolve module specifier.")) {
                    scope.report_exception(&e);
                }
            }
            return;
        }
        let ty = request.module_type();
        if let Some(e) = pyro_webapi::module_script::disallowed(ty, true) {
            if let Ok(scope) = realm.scope() {
                if let Err(e) = request.reject(&scope, &e) {
                    scope.report_exception(&e);
                }
            }
            return;
        }
        let joined_key =
            (ty != ModuleType::JavaScript && self.worklet_credentials.is_none()).then(|| (url.clone(), ty));
        if let Some(key) = &joined_key {
            let mut typed = self.typed_in_flight.borrow_mut();
            if let Some(joined) = typed.get_mut(key) {
                joined.push(request);
                return;
            }
            typed.insert(key.clone(), Vec::new());
        }
        let typed_in_flight = self.typed_in_flight.clone();
        // The requests that joined this fetch, taken out of the map: one the
        // engine makes from here on starts a fetch of its own.
        let take_joined =
            move || joined_key.as_ref().and_then(|key| typed_in_flight.borrow_mut().remove(key)).unwrap_or_default();
        // A blob: URL names the blob it named when the module was requested
        // (URL parsing takes the blob URL entry): one revoked right after
        // `import()` still loads.
        let blob = if url.starts_with("blob:") {
            realm.scope().ok().and_then(|s| pyro_webapi::target::page_of(&s).ok()).and_then(|page| page.blob_url(&url))
        } else {
            None
        };
        // Called from inside JS: defer the network request to a task, where
        // `&mut Browser` is available.
        // HTML "fetch the descendants of a module script" and HostLoadImportedModule: the request's
        // referrer is the referring script's base URL, its options the referring script's.
        let referrer_key = request.referrer_key().map(str::to_owned);
        let referrer = request.referrer_url();
        let realm = realm.downgrade();
        let page = self.page;
        let worklet_credentials = self.worklet_credentials;
        let worklet_referrer_policy = self.worklet_referrer_policy;
        // Recorded in the worklet's module map as being fetched from now on.
        let is_worklet = self.worklet_modules.is_some();
        let worklet_entry = self.worklet_modules.clone().map(|(modules, graph)| WorkletEntry::new(modules, &url, graph));
        module_trace!("requested {url} (referrer {referrer_key:?})");
        let request = RefCell::new(Some(request));
        let fetches = self.fetches.clone();
        let in_flight = InFlight::new(&self.fetches);
        self.sched.post(TaskSource::Networking, move |b| {
            let Some(request) = request.borrow_mut().take() else {
                module_trace!("task found no request {url}");
                drop(take_joined());
                return;
            };
            if realm.upgrade().is_none_or(|r| r.is_disposed()) {
                module_trace!("task skipped, realm gone {url}");
                drop(take_joined());
                return;
            }
            module_trace!("fetching {url} (document {})", b.doc(page).is_some());
            let traced = url.clone();
            let complete = move |b: &mut Browser, res: Result<String, String>| {
                // Dropped when this returns, the result handed to the engine.
                let _in_flight = in_flight;
                let joined = take_joined();
                let fetched = res.is_ok();
                if !fetched {
                    fetches.failed.set(fetches.failed.get() + 1);
                }
                match &res {
                    Ok(text) => module_trace!("loaded {traced} ({} bytes)", text.len()),
                    Err(e) => module_trace!("failed {traced}: {e}"),
                }
                let Some(realm) = realm.upgrade() else {
                    module_trace!("dropped {traced}: realm gone");
                    return;
                };
                let Ok(scope) = realm.scope() else {
                    module_trace!("dropped {traced}: no scope");
                    return;
                };
                if let Some(entry) = worklet_entry.as_ref().filter(|_| fetched) {
                    entry.set_loaded(true);
                }
                let response_base = b
                    .doc(page)
                    .and_then(|p| p.preloads.script_response_url(&traced))
                    .unwrap_or_else(|| traced.clone());
                let settle = |request: ModuleRequest| match &res {
                    Ok(text) => pyro_webapi::module_script::complete_with_base(&scope, request, text, Some(&response_base)),
                    Err(e) if is_worklet => request.reject(
                        &scope,
                        &JsError::dom("AbortError", format!("Failed to fetch worklet module: {traced} ({e})")),
                    ),
                    Err(e) => request.reject(
                        &scope,
                        &JsError::type_error(format!("Failed to fetch dynamically imported module: {traced} ({e})")),
                    ),
                };
                let page_dom = (!is_worklet
                    && !pyro_js::in_script()
                    && ty == ModuleType::JavaScript
                    && fetched)
                    .then(|| pyro_webapi::target::page_of(&scope).ok())
                    .flatten();
                let _module_span = page_dom.as_deref().map(|dom| {
                    pyro_webapi::perf::script::ScriptSpan::begin(
                        dom,
                        &scope,
                        pyro_webapi::perf::script::ScriptKind::ModuleScript,
                        pyro_webapi::perf::script::Invoker::Url(&traced),
                        None,
                    )
                });
                let r = settle(request);
                drop(_module_span);
                for request in joined {
                    if let Err(e) = settle(request) {
                        scope.report_exception(&e);
                    }
                }
                if let Some(entry) = worklet_entry.as_ref().filter(|_| fetched && r.is_err()) {
                    entry.set_loaded(false);
                }
                match &r {
                    Ok(()) => module_trace!("handed to engine {traced}"),
                    Err(e) => module_trace!("engine rejected {traced}: {e}"),
                }
                if let Err(e) = r {
                    scope.report_exception(&e);
                }
            };
            let options = referrer_key.as_deref().and_then(|key| b.doc(page)?.preloads.module_options(key));
            let registered = options.is_some();
            if let (Some(options), Some(mut doc)) = (options.clone(), b.doc_mut(page)) {
                // Its own imports get the same, unless its response gives a referrer policy.
                doc.preloads.inherit_module_options(url.clone(), options);
            }
            let options = options.unwrap_or_default();
            // CSP: the import is checked with the nonce its referring script passed down. An
            // `import()` the engine reports with the document (or base) URL as its referrer (an
            // inline classic or module script's, a string compilation's) has no options of its
            // own: it takes the nonce of the document's inline scripts, while they all had one.
            let descendant_nonce = b.import_nonce(page, referrer_key.as_deref(), registered, &options);
            if let Some((bytes, mime)) = blob {
                // A blob: module is checked as one (script-src `blob:`), with no fetch.
                let module = Some(ty).filter(|ty| *ty != ModuleType::JavaScript);
                if let Err(error) = b.script_csp_check(page, &url, module, None, false, descendant_nonce.as_deref(), None) {
                    complete(b, Err(error));
                    return;
                }
                let essence = pyro_net::parse_content_type(&mime).0;
                let result = pyro_webapi::module_script::decode_module_source(ty, &essence, &bytes, &url);
                complete(b, result);
                return;
            }
            let opts = ScriptFetch {
                initiator_url: referrer.clone(),
                referrer,
                referrer_policy: options.referrer_policy,
                credentials: options.credentials,
                descendant_nonce,
                ..ScriptFetch::default()
            };
            if let Some(credentials) = worklet_credentials {
                // A worklet graph's module: its own credentials mode, referrer, referrer policy, and module map.
                let opts = ScriptFetch {
                    module: Some(ty),
                    credentials: Some(credentials),
                    initiator_url: opts.initiator_url,
                    referrer: opts.referrer,
                    referrer_policy: opts.referrer_policy.or(worklet_referrer_policy),
                    ..ScriptFetch::default()
                };
                b.fetch_script(page, url, ResourceKind::ModuleScript, opts, complete);
            } else if opts.credentials.is_some() {
                let opts = ScriptFetch { module: Some(ty), ..opts };
                b.fetch_script(page, url, ResourceKind::ModuleScript, opts, complete);
            } else {
                // A modulepreload of this URL already fetched (or is fetching) it
                // as this module type.
                let opts = ScriptFetch { module: Some(ty), ..opts };
                b.fetch_imported_module(page, url, opts, Box::new(complete));
            }
        });
    }
}

/// A response's `X-Frame-Options` lines joined by `, ` (`None`: absent). A value is decoded as
/// isomorphic bytes (Fetch "decode"), so a non-ASCII byte makes its item invalid, never an error.
fn x_frame_options_header(headers: &http::HeaderMap) -> Option<String> {
    let values: Vec<String> = headers
        .get_all("x-frame-options")
        .iter()
        .map(|v| v.as_bytes().iter().map(|&b| b as char).collect())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// What a framed response's `X-Frame-Options` allows (HTML "check a navigation response's
/// adherence to X-Frame-Options").
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum FrameOptions {
    Allow,
    Deny,
    SameOrigin,
}

/// Reads an `X-Frame-Options` value list: split on `,`, items trimmed of HTTP whitespace only (so a
/// `\x0B` prefix makes a value invalid) and ASCII-lowercased. Items of different kinds conflict and
/// refuse the frame (Chrome: `SAMEORIGIN, DENY`, `SAMEORIGIN, ` and `ALLOWALL, INVALID` all block); a
/// list of one kind (`INVALID, ` is two invalid items) means that kind. `ALLOWALL` and unknown values
/// (`ALLOW-FROM`, a quoted `"DENY"`) allow.
fn frame_options(value: &str) -> FrameOptions {
    #[derive(PartialEq, Clone, Copy)]
    enum Item {
        Deny,
        SameOrigin,
        AllowAll,
        Invalid,
    }
    let mut kind = None;
    for item in value.split(',') {
        let item = item.trim_matches(|c: char| matches!(c, '\t' | ' '));
        let item = if item.eq_ignore_ascii_case("deny") {
            Item::Deny
        } else if item.eq_ignore_ascii_case("sameorigin") {
            Item::SameOrigin
        } else if item.eq_ignore_ascii_case("allowall") {
            Item::AllowAll
        } else {
            Item::Invalid
        };
        match kind {
            None => kind = Some(item),
            Some(k) if k == item => {}
            Some(_) => return FrameOptions::Deny,
        }
    }
    match kind {
        Some(Item::Deny) => FrameOptions::Deny,
        Some(Item::SameOrigin) => FrameOptions::SameOrigin,
        _ => FrameOptions::Allow,
    }
}

/// Whether an ENFORCED policy of `header_csp` (`Resource::header_csp`: enforced policies joined by
/// `,`, a newline, report-only ones) has a `frame-ancestors` directive: a directive name, not text
/// that merely mentions it (a `report-uri` or a source host).
fn enforces_frame_ancestors(header_csp: Option<&str>) -> bool {
    let enforced = header_csp.map_or("", |csp| csp.split_once('\n').map_or(csp, |(e, _)| e));
    enforced.split(',').any(|policy| {
        pyro_net::csp::Policy::parse(policy, pyro_net::csp::PolicySource::Header, pyro_net::csp::Disposition::Enforce)
            .directive("frame-ancestors")
            .is_some()
    })
}

/// The decision of HTML "check a navigation response's adherence to X-Frame-Options" for a child
/// frame's response at `response_url` with header lines `value`, and `header_csp`; `ancestors`: the
/// origins above the frame, parent first (`None`: the chain could not be read). Every unknown
/// fails closed: an unparsable response URL or chain blocks. An enforced `frame-ancestors`
/// directive supersedes the header; `about:`, `blob:` and `data:` responses are not governed.
/// `DENY` blocks; `SAMEORIGIN` blocks unless the response's origin is the origin of EVERY ancestor
/// up to the top (an opaque origin is never the same); conflicting values block ([`frame_options`]).
fn x_frame_options_blocks(value: &str, response_url: &str, header_csp: Option<&str>, ancestors: Option<&[Option<url::Url>]>) -> bool {
    let options = frame_options(value);
    if options == FrameOptions::Allow {
        return false;
    }
    let Ok(url) = url::Url::parse(response_url) else { return true };
    if matches!(url.scheme(), "about" | "blob" | "data") || enforces_frame_ancestors(header_csp) {
        return false;
    }
    match options {
        FrameOptions::Allow => false,
        FrameOptions::Deny => true,
        FrameOptions::SameOrigin => {
            let origin = url.origin();
            match ancestors {
                None => true,
                Some(all) => {
                    !origin.is_tuple() || all.iter().any(|a| a.as_ref().map(url::Url::origin).as_ref() != Some(&origin))
                }
            }
        }
    }
}

/// A response's `Allow-CSP-From` values joined by `, ` (`None`: absent); a value that is not
/// ASCII makes it empty, which allows nothing.
fn allow_csp_from_header(headers: &http::HeaderMap) -> Option<String> {
    allow_from_header(headers, "allow-csp-from")
}

/// The values of an embedded-enforcement opt-in header (`Allow-CSP-From`,
/// `Allow-Connection-Allowlist-From`) joined by `, `, as [`allow_csp_from_header`] reads them.
fn allow_from_header(headers: &http::HeaderMap, name: &str) -> Option<String> {
    let mut values = Vec::new();
    for value in headers.get_all(name) {
        let Ok(value) = value.to_str() else { return Some(String::new()) };
        values.push(value);
    }
    (!values.is_empty()).then(|| values.join(", "))
}

/// Complete-length from a `Content-Range: bytes <range>/<total>` header (`None` when absent,
/// not `bytes`, or `*`).
fn parse_content_range_total(headers: &http::HeaderMap) -> Option<u64> {
    let raw = headers.get(http::header::CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = raw.strip_prefix("bytes").or_else(|| raw.get(..5).filter(|p| p.eq_ignore_ascii_case("bytes")).map(|_| &raw[5..]))?.trim_start();
    let (_, total) = rest.split_once('/')?;
    total.trim().parse().ok()
}

/// MIME Sniffing "rules for identifying an unknown MIME type" (sniff-scriptable flag set) for a
/// navigation response whose type is unknown (`*/*`, `unknown/unknown`, `application/unknown`):
/// an HTML signature is `text/html`, `<?xml` `text/xml`, a byte order mark or text without binary
/// bytes `text/plain` (WPT `a-type.historical`). `None` for anything else, which keeps its type.
fn sniff_unknown_document_mime(mime: &str, body: &[u8]) -> Option<&'static str> {
    if !matches!(mime, "" | "*/*" | "unknown/unknown" | "application/unknown") {
        return None;
    }
    let header = &body[..body.len().min(1445)];
    let start = header.iter().position(|b| !matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ')).unwrap_or(header.len());
    let rest = &header[start..];
    const HTML: [&[u8]; 16] = [
        b"<!DOCTYPE HTML",
        b"<HTML",
        b"<HEAD",
        b"<SCRIPT",
        b"<IFRAME",
        b"<H1",
        b"<DIV",
        b"<FONT",
        b"<TABLE",
        b"<A",
        b"<STYLE",
        b"<TITLE",
        b"<B",
        b"<BODY",
        b"<BR",
        b"<P",
    ];
    for pattern in HTML {
        if rest.len() > pattern.len()
            && rest[..pattern.len()].eq_ignore_ascii_case(pattern)
            && matches!(rest[pattern.len()], b' ' | b'>')
        {
            return Some("text/html");
        }
    }
    if rest.starts_with(b"<!--") {
        return Some("text/html");
    }
    if rest.starts_with(b"<?xml") {
        return Some("text/xml");
    }
    if header.starts_with(&[0xFE, 0xFF]) || header.starts_with(&[0xFF, 0xFE]) || header.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        return Some("text/plain");
    }
    // Binary data bytes (MIME Sniffing § 3): an image, media or archive keeps its type.
    let binary = |b: &u8| matches!(b, 0x00..=0x08 | 0x0B | 0x0E..=0x1A | 0x1C..=0x1F);
    (!header.iter().any(binary)).then_some("text/plain")
}

/// MIME Sniffing § 7.2 "rules for distinguishing if a resource is text or binary":
/// when the supplied type is `text/plain` (without `nosniff` and without a non-Apache-bug
/// charset), binary bytes without a UTF-8/UTF-16 BOM sniff to `application/octet-stream`.
fn sniff_text_plain_is_binary(resource: &Resource) -> bool {
    if resource.nosniff
        || resource.mime != "text/plain"
        || !resource.charset.as_deref().is_none_or(|c| matches!(c, "iso-8859-1" | "utf-8"))
    {
        return false;
    }
    let header = &resource.body[..resource.body.len().min(1445)];
    if header.starts_with(&[0xFE, 0xFF]) || header.starts_with(&[0xFF, 0xFE]) || header.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        return false;
    }
    header.iter().any(|b| matches!(b, 0x00..=0x08 | 0x0B | 0x0E..=0x1A | 0x1C..=0x1F))
}

/// `scheme://host[:port]` of an absolute URL, or `"null"`.
/// Whether a navigation whose response chain is `coop` (a hop per response, each with its origin)
/// may lend its document the old state of an outbound view transition: the chain is proven to stay
/// at `origin` (an empty list proves nothing) and the commit does not switch the browsing context group.
pub(crate) fn view_transition_chain_allowed(coop: &[CoopResponse], origin: &str, group_switch: bool) -> bool {
    !group_switch && !coop.is_empty() && coop.iter().all(|hop| hop.origin == origin)
}

pub(crate) fn origin_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => match u.origin() {
            o @ url::Origin::Tuple(..) => o.ascii_serialization(),
            url::Origin::Opaque(_) => "null".into(),
        },
        Err(_) => "null".into(),
    }
}

pub(crate) fn resolve_url(base: &str, href: &str) -> Option<String> {
    // `String::from` takes the serialization; `to_string` would copy it.
    url::Url::parse(base).ok()?.join(href).ok().map(String::from)
}

/// The object a `blob:` URL names (File API "obtain a blob object") for `request`, from the
/// context's blob URL store (documents and workers share it). A fetch is resolved by the
/// requesting document ([`pyro_webapi::PageDom::blob_url`]: its origin and top-level site must be
/// the creator's). A navigation is resolved by the store alone, by the URL's origin
/// ([`pyro_webapi::PageDom::blob_url_for_navigation`]; a frame's also within the embedding document's
/// top-level site): a popup with no opener (`noopener`) has no document of that origin to ask.
fn blob_body(browser: &Browser, request: &FetchRequest, url: &str) -> Option<pyro_net::BlobBody> {
    let page = request.page;
    let host = browser.page(page)?.frames.clone();
    // The requesting document, else the page's own top-level one (the store is the context's).
    let doc = requesting_document(browser, request)
        .or_else(|| host.page_dom(crate::frames::FrameKey { page, child: None }))
        .or_else(|| browser.page(page)?.main_frame.page_dom.clone())?;
    let (bytes, mime) = match request.kind {
        ResourceKind::Document | ResourceKind::Iframe => {
            doc.blob_url_for_navigation(url, &origin_of(url), request.kind == ResourceKind::Document)?
        }
        _ => doc.blob_url(url)?,
    };
    Some(pyro_net::BlobBody { bytes, mime })
}

/// The document that made the object `url` names, from the context's blob URL store (which records the
/// creating document's id), whichever page of the context it is in (a `noopener` popup has no opener to
/// ask): its frame host and frame. `None` for a worker's, a revoked or unknown URL.
pub(crate) fn blob_creator(browser: &Browser, page: PageId, url: &str) -> Option<(Rc<crate::frames::FrameHost>, FrameKey)> {
    let host = browser.page(page)?.frames.clone();
    let asking = host.page_dom(FrameKey { page, child: None }).or_else(|| browser.page(page)?.main_frame.page_dom.clone())?;
    let owner = asking.blob_url_owner(url)?;
    let context = browser.page(page)?.context;
    browser.pages.iter().filter(|p| p.context == context).find_map(|p| {
        p.frames.keys().into_iter().find_map(|key| {
            (p.frames.page_dom(key)?.id() == owner).then(|| (p.frames.clone(), key))
        })
    })
}

/// The policies a `blob:` document has (HTML: its creator's policy container): those of the document
/// that made the blob when that is a top-level document (`creator_top`, its COOP state), the default
/// when it is a frame or unknown (a frame has no COOP; unknown is the stricter, cutting choice). Its
/// origin is the blob's: matched against the document it replaces, a blob of another origin leaves
/// the group whatever policy its creator had.
pub(crate) fn blob_creator_coop(origin: &str, creator_top: Option<&CoopState>, url: &str) -> CoopResponse {
    let (enforced, report_only) = match creator_top {
        Some(s) => (CoopPolicy { value: s.value, report_to: s.report_to.clone() }, s.report_only.clone()),
        None => Default::default(),
    };
    CoopResponse { enforced, report_only, origin: origin.to_owned(), url: url.to_owned(), endpoints: Vec::new() }
}

/// The base URL `node`'s document resolves its URLs against: its first
/// `<base href>`, else the document's fallback base URL.
pub(crate) fn node_base_url(dom: &pyro_dom::Dom, node: NodeId) -> Option<String> {
    node_base_str(dom, node).map(str::to_owned)
}

/// [`node_base_url`] borrowed from the DOM.
fn node_base_str(dom: &pyro_dom::Dom, node: NodeId) -> Option<&str> {
    let doc = dom.node_document(node).ok()?;
    dom.document_base_url(doc).ok()
}

/// The `integrity` and `crossorigin` attributes a script fetch honours.
#[derive(Clone, Default)]
pub(crate) struct ScriptFetch {
    parser_priority: bool,
    pub integrity: Option<String>,
    /// Whether the element explicitly specified an `integrity` attribute (even empty `""`),
    /// which prevents import map `"integrity"` from overriding it.
    pub has_integrity_attr: bool,
    pub crossorigin: Option<String>,
    /// The module type of a [`ResourceKind::ModuleScript`] fetch, whose
    /// response MIME type must match it (`None`: JavaScript).
    pub module: Option<ModuleType>,
    /// The element's `referrerpolicy` state (`None`: the document's policy).
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// The fetch's credentials mode, set by its initiator (a worklet's module graph).
    pub credentials: Option<pyro_net::Credentials>,
    /// A script element's `charset` attribute, as prepare saw it.
    pub charset: Option<String>,
    /// The request's referrer (`None`: the document's URL): an imported
    /// module's importing script.
    pub referrer: Option<String>,
    /// The script element (`None`: an import, a preload): the request's CSP initiator, whose
    /// cryptographic nonce is read from it when the request is checked, and the target of its
    /// violations.
    pub element: Option<NodeId>,
    /// The element is parser-inserted (CSP `'strict-dynamic'` does not trust it).
    pub parser_inserted: bool,
    /// An import's CSP initiator when it has no element: the nonce its referring script passed
    /// down (HTML "descendant script fetch options", [`crate::preload::ModuleFetchOptions`]).
    /// `None`: the request is unattributed and matches no nonce-source.
    pub descendant_nonce: Option<String>,
    /// The initiator already ran the request's CSP pre-request check (a module script element
    /// that joins the document's module fetches): its guard, attached as is, with no second
    /// check of the request.
    pub csp_checked: Option<std::sync::Arc<pyro_net::csp::RequestCsp>>,
    /// The request's Integrity Policy check already ran (a module import: [`Browser::fetch_imported_module`]
    /// asks before it consults the document's module map), so `fetch_script` neither decides nor reports again.
    pub integrity_policy_checked: bool,
    /// Resource Timing `initiatorUrl` override (`None` falls back to element or document URL).
    pub initiator_url: Option<String>,
}

impl ScriptFetch {
    fn of(info: &pyro_dom::script::ScriptInfo) -> ScriptFetch {
        ScriptFetch {
            parser_priority: false,
            // Keep the raw attribute string for `Request.integrity` (visible to service workers);
            // `integrity_error` ignores values with no valid hash metadata.
            integrity: info.integrity.clone(),
            has_integrity_attr: info.integrity.is_some(),
            crossorigin: info.crossorigin.clone(),
            module: None,
            referrer_policy: pyro_net::ReferrerPolicy::from_attribute(info.referrerpolicy.as_deref()),
            credentials: None,
            charset: info.charset.clone(),
            referrer: None,
            element: Some(info.node),
            parser_inserted: info.parser_inserted,
            descendant_nonce: None,
            csp_checked: None,
            integrity_policy_checked: false,
            initiator_url: None,
        }
    }

    /// The options a script fetched (or inlined) with these hands the modules
    /// it imports: its referrer policy, "include" credentials for
    /// `crossorigin=use-credentials` ("same-origin" otherwise), and (CSP) the
    /// nonce of its element, read from the element in `bindings` (HTML
    /// "descendant script fetch options" carry the cryptographic nonce).
    fn module_options(&self, bindings: Option<&pyro_webapi::PageDom>) -> crate::preload::ModuleFetchOptions {
        let include = self.crossorigin.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("use-credentials"));
        let nonce = self
            .element
            .zip(bindings)
            .map(|(el, bindings)| pyro_webapi::csp::element_nonce(bindings, el))
            .filter(|nonce| !nonce.is_empty());
        crate::preload::ModuleFetchOptions {
            referrer_policy: self.referrer_policy,
            credentials: include.then_some(pyro_net::Credentials::Include),
            nonce,
        }
    }
}

/// pyro: whether `resource` is CORS-cross-origin (its tainting "opaque", Fetch): the response's
/// own tainting (a no-cors redirect chain through another origin is opaque though it ends at this
/// one), else the final URL's origin for a loader that does not report it.
pub(crate) fn is_opaque(resource: &Resource, cors: bool, document_origin: &str) -> bool {
    resource.opaque
        || (!cors && !resource.cors_same_origin && {
            let origin = origin_of(&resource.url);
            origin != "null" && origin != document_origin
        })
}

/// SRI for a fetched response: `None` when it may be used, else the
/// console message. A cross-origin response fetched without CORS is opaque
/// and never matches (Fetch: integrity metadata on a no-cors request).
pub(crate) fn integrity_error(
    resource: &Resource,
    integrity: Option<&str>,
    cors: bool,
    document_origin: &str,
) -> Option<String> {
    // Signature-based SRI and `Unencoded-Digest`: Ed25519 keys of the metadata must have signed the
    // response, and what the response says about its own body must hold, with or without metadata.
    let keys = integrity.map(pyro_webapi::signature_sri::parse_keys).unwrap_or_default();
    if !keys.is_empty() && is_opaque(resource, cors, document_origin) {
        return Some(format!(
            "Subresource Integrity: The resource '{}' has an integrity attribute, but the resource requires the \
             request to be CORS enabled to check the integrity, and it is not. The resource has been blocked \
             because the integrity cannot be enforced.",
            resource.url
        ));
    }
    if !pyro_webapi::signature_sri::verify_facts(resource.integrity_headers.as_deref(), &resource.body, &keys) {
        return Some(format!(
            "Subresource Integrity: The resource '{}' failed its signature or Unencoded-Digest check. The \
             resource has been blocked.",
            resource.url
        ));
    }
    let integrity = integrity.filter(|v| !pyro_webapi::sri::is_empty(v))?;
    if is_opaque(resource, cors, document_origin) {
        return Some(format!(
            "Subresource Integrity: The resource '{}' has an integrity attribute, but the resource requires the \
             request to be CORS enabled to check the integrity, and it is not. The resource has been blocked \
             because the integrity cannot be enforced.",
            resource.url
        ));
    }
    (!pyro_webapi::sri::matches(integrity, &resource.body)).then(|| {
        format!(
            "Failed to find a valid digest in the 'integrity' attribute for resource '{}' with computed SHA-256 \
             integrity '{}'. The resource has been blocked.",
            resource.url,
            pyro_webapi::sri::sha256_expression(&resource.body)
        )
    })
}

/// Chrome's error for a response that refuses to be framed (CSP `frame-ancestors`).
pub(crate) const BLOCKED_BY_RESPONSE: &str = "net::ERR_BLOCKED_BY_RESPONSE";

/// Whether a document request that failed with `error` (a loader error)
/// shows Chrome's error document: any network error (`net::ERR_...`) but an
/// aborted navigation (a download, a cancel), mixed-content blocks, and the URLs Chrome hands
/// elsewhere or never navigates to (an unknown scheme, an invalid URL).
fn shows_error_document(error: &str) -> bool {
    let Some(code) = error.strip_prefix("net::ERR_") else { return false };
    let code = &code[..code.bytes().take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_').count()];
    !code.is_empty() && !matches!(code, "ABORTED" | "UNKNOWN_URL_SCHEME" | "INVALID_URL" | "BLOCKED_BY_MIXED_CONTENT")
}

impl Browser {
    pub fn set_loader(&mut self, loader: Option<Rc<dyn ResourceLoader>>) {
        self.loader = loader;
    }

    /// Cancel and forget an uncommitted document independently of the active
    /// document's loader. Release the state guard before cancellation callbacks.
    pub(crate) fn cancel_pending_document(&mut self, page: FrameKey) {
        let Some(mut state) = self.doc_mut(page) else { return };
        let pending = state.pending_loader.take();
        let cancel = state.pending_cancel.take();
        state.pending_script = None;
        state.pending_planned = None;
        state.pending_post_dropped = None;
        drop(state);
        drop(cancel);
        if let Some(loader) = pending {
            self.forget_network_activity(page, &loader);
        }
    }

    pub(crate) fn drop_pending_post(&mut self, page_id: crate::PageId, frame_id: &str, loader_id: &str) {
        let Some(frame_key) = self.page(page_id).and_then(|p| p.frames.key_of(frame_id)) else { return };
        if let Some(mut doc) = self.doc_mut(frame_key) {
            if doc.pending_loader.as_ref().is_some_and(|l| l.0 == loader_id) {
                doc.pending_post_dropped = Some(LoaderId(loader_id.to_owned()));
            }
        }
    }

    /// Cancels the uncommitted navigation when the frame's scripts started
    /// it (`Browser::document_reopened`), reported as an aborted one. Not
    /// `navigation_failed`: a child frame's opened document fires its own
    /// load events when it is closed.
    fn stop_script_navigation(&mut self, page: FrameKey) {
        let Some(state) = self.doc(page) else { return };
        let Some((loader_id, url)) = state.pending_script.clone().filter(|(id, _)| state.pending_loader() == Some(id))
        else {
            return;
        };
        let frame_id = state.main_frame.id.clone();
        drop(state);
        self.cancel_pending_document(page);
        self.emit(
            page.page,
            PageEvent::FrameNavigateFailed {
                frame_id,
                loader_id,
                url,
                error: "net::ERR_ABORTED".into(),
                cdp_request_id: None,
                error_page: false,
            },
        );
    }

    /// The guard `run_navigation` kept for the first navigation of popup `page` to `url`, with its
    /// opener's document (where its violations are reported): only for a window still on its
    /// initial about:blank document and made by that opener.
    fn take_popup_guard(
        &mut self,
        page: FrameKey,
        url: &str,
    ) -> Option<(std::rc::Rc<pyro_webapi::PageDom>, std::sync::Arc<pyro_net::csp::RequestCsp>)> {
        if page.child.is_some() || self.popup_allowlist_guards.is_empty() || !self.doc(page)?.nav.is_first_blank() {
            return None;
        }
        let creator = self.page(page.page).and_then(|p| p.popup_creator);
        let at = self
            .popup_allowlist_guards
            .iter()
            .position(|(opener, guarded, ..)| guarded == url && creator.is_none_or(|c| c == *opener))?;
        let (_, _, dom, guard) = self.popup_allowlist_guards.remove(at);
        Some((dom, guard))
    }

    fn take_popup_post(&mut self, page: FrameKey, url: &str) -> Option<(Vec<u8>, String)> {
        if page.child.is_some() || self.popup_posts.is_empty() {
            return None;
        }
        let creator = self.page(page.page).and_then(|p| p.popup_creator);
        let at = self
            .popup_posts
            .iter()
            .position(|(opener, target_url, _)| target_url == url && creator.is_none_or(|c| c == *opener))?;
        let (_, _, post) = self.popup_posts.remove(at);
        Some(post)
    }

    /// Starts fetching a document for a non-blank navigation.
    pub(crate) fn start_document_fetch(
        &mut self,
        page: FrameKey,
        opts: NavigateOpts,
        loader_id: LoaderId,
        history: HistoryHandling,
    ) -> Result<(), JsError> {
        let Some(loader) = self.loader_for(page) else {
            return Err(JsError::Unsupported(&"navigation without a resource loader"));
        };
        let frame_id = self.doc(page).map(|p| p.main_frame.id.0.clone());
        if page.child.is_none() {
            if let Some(p) = self.page_mut(page.page) {
                p.top_credentials = url::Url::parse(&opts.url)
                    .ok()
                    .filter(|u| !u.username().is_empty() || u.password().is_some())
                    .map(|u| (u.origin(), u.username().to_owned(), u.password().map(str::to_owned)));
            }
        }
        // Not an automation client's (`Page.navigate`) or a traversal, which
        // `document.open()` does not stop.
        let script = opts.cdp_request_id.is_none()
            && !matches!(opts.reason, crate::NavigationReason::AddressBar | crate::NavigationReason::History);
        // Chrome: web content cannot navigate a frame to a local file ("Not
        // allowed to load local resource"), whatever its referrer policy.
        // The initiator is the parent document for a child frame, else the
        // frame's current document.
        if script && opts.url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
            let initiator = match page.child {
                Some(_) => self
                    .doc(page)
                    .and_then(|p| p.main_frame.parent.clone())
                    .and_then(|parent| self.frame(page.page, &parent))
                    .map(|f| f.origin),
                None => self.doc(page).map(|p| p.main_frame.origin.clone()),
            };
            if initiator.is_some_and(|o| o.starts_with("http:") || o.starts_with("https:")) {
                self.navigation_failed(page, &opts, loader_id, "net::ERR_ACCESS_DENIED".into());
                if let Some(nav) = self.doc(page).map(|d| d.nav.clone()) {
                    nav.navigation_stopped();
                }
                return Ok(());
            }
        }
        // Bounce Tracking Mitigations: a top-level navigation starts (or continues) an extended navigation.
        self.bounce_navigation_started(page, &opts);
        if let Some(mut p) = self.doc_mut(page) {
            p.pending_loader = Some(loader_id.clone());
            p.pending_script = script.then(|| (loader_id.clone(), opts.url.clone()));
        }
        // CSP Embedded Enforcement: a child frame's required policy, taken once here. The loader
        // sends it; the response is judged against it at commit (whatever loader answered), and
        // the committed document keeps it to bound its own frames' requirements.
        // For history traversal back to a local-scheme document (`blob:`, `data:`, `about:`),
        // reload the required CSP stored with its history entry rather than re-reading `iframe.csp`.
        let requirement = match self.traverse_local_required_csp.remove(&page) {
            Some(policy) => Some(crate::csp_embedded::Requirement { policy, parent_origin: String::new() }),
            None => crate::csp_embedded::requirement(self, page, &opts.url),
        };
        // Connection-Allowlist embedded enforcement: a child frame's required allowlist, likewise.
        let required_allowlist = crate::ca_embedded::requirement(self, page);
        let required_doc_policy = self.document_policy_requirement(page);
        if let Some(mut p) = self.doc_mut(page) {
            p.nav_required_document_policy = required_doc_policy.clone();
        }
        // Connection-Allowlist: a top-level navigation a script, a link or a form started is a
        // connection of the document that started it (the frame's current one). It carries the
        // guard, which fails it unsent when the allowlist refuses it and checks its redirects;
        // a child frame's navigation is checked against its parent's list by `csp_precheck`.
        let nav_guard = (script && page.child.is_none())
            .then(|| self.doc(page).and_then(|p| p.main_frame.page_dom.clone()))
            .flatten()
            .and_then(|dom| {
                let url = url::Url::parse(&opts.url).ok()?;
                let guard = pyro_webapi::csp::allowlist_guard(&dom, &url)?;
                Some((dom, guard))
            });
        // A popup's first navigation: the guard its opener's allowlist made for it (`run_navigation`),
        // so the redirects of an allowed URL are checked against the opener's list too.
        // A prerender's first request: the initiator's CSP and allowlist guard from its start.
        let nav_guard = self.take_prerender_guard(page).or(nav_guard);
        let nav_guard = nav_guard.or_else(|| self.take_popup_guard(page, &opts.url));
        let nav_guard = self
            .pending_form_action_guard
            .take_if(|(target, _, _)| *target == page)
            .map(|(_, dom, guard)| (dom, guard))
            .or(nav_guard);
        let delayed_prerender = self.delayed_prerender_frames.remove(&page);
        let mut opts = opts;
        if opts.post.is_none() {
            opts.post = self.take_popup_post(page, &opts.url);
        }
        if let Some(mut p) = self.doc_mut(page) {
            p.pending_post_dropped = None;
        }
        let (iframe_initiator, iframe_initiator_url) = if page.child.is_some()
            && opts.reason == crate::NavigationReason::InitialFrameNavigation
        {
            // The initiator type is the container's element name: "frame" for a <frame>.
            // `<object>` and `<embed>` already reported their initial fetch in `images.rs`
            // before promoting to a child navigable (WPT resource_subframe_self_navigation).
            let frame = self.doc(page).and_then(|d| d.main_frame.owner).zip(self.page(page.page).map(|p| p.frames.clone()));
            match frame {
                Some((owner, host)) if host.dom.borrow().element(owner).is_ok_and(|e| matches!(&*e.name.local, "object" | "embed")) => {
                    (None, None)
                }
                Some((owner, host)) if host.dom.borrow().element(owner).is_ok_and(|e| &*e.name.local == "frame") => {
                    let url = host.dom.borrow().resource_initiator(owner).map(str::to_owned);
                    (Some(pyro_webapi::resource_timing::Initiator::Frame), url)
                }
                Some((owner, host)) => {
                    let url = host.dom.borrow().resource_initiator(owner).map(str::to_owned);
                    (Some(pyro_webapi::resource_timing::Initiator::Iframe), url)
                }
                None => (Some(pyro_webapi::resource_timing::Initiator::Iframe), None),
            }
        } else {
            (None, None)
        };
        let req = FetchRequest {
            csp: nav_guard.as_ref().map(|(_, guard)| guard.clone()),
            required_csp: requirement.as_ref().map(|r| r.policy.clone()),
            required_connection_allowlist: required_allowlist.clone(),
            initiator_origin: opts.initiator_origin.clone(),
            purpose: Some(Purpose::Navigation {
                reload: matches!(history, HistoryHandling::Reload),
                self_initiated_reload: matches!(history, HistoryHandling::Reload)
                    && pyro_net::Url::parse(&opts.url).ok().and_then(|t| pyro_net::cookies::partition_key(&t)).is_some_and(|target_site| {
                        opts.initiator_document.is_some_and(|id| {
                            self.page_dom_by_id(id).is_some_and(|d| {
                                pyro_net::Url::parse(&d.document_url())
                                    .ok()
                                    .and_then(|u| pyro_net::cookies::partition_key(&u))
                                    .is_some_and(|init_site| init_site == target_site)
                            })
                        })
                    }),
                history: opts.reason == crate::NavigationReason::History || matches!(history, HistoryHandling::Traverse),
                prerender: delayed_prerender,
                user_activated: opts.user_activated.unwrap_or_else(|| {
                    self.doc(page).is_some_and(|p| {
                        p.main_frame
                            .page_dom
                            .as_ref()
                            .and_then(|d| d.take_next_navigation_user_activated())
                            .unwrap_or_else(|| p.nav.directive_gesture.get() == Some(true))
                    })
                }),
                client_id: opts
                    .initiator_document
                    .and_then(|id| self.page_dom_by_id(id))
                    .or_else(|| {
                        page.child
                            .is_some()
                            .then(|| self.page(page.page).and_then(|p| p.frames.page_dom(p.frames.parent_key(page))))
                            .flatten()
                    })
                    .and_then(|d| pyro_webapi::service_worker_client_id(&d)),
            }),
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: opts.post.clone(),
            url: opts.url.clone(),
            kind: if page.child.is_some() { ResourceKind::Iframe } else { ResourceKind::Document },
            page: page.page,
            referrer: opts.referrer.clone(),
            referrer_policy: opts.referrer_policy,
            frame_id,
            loader_id: Some(loader_id.0.clone()),
            crossorigin: None,
            initiator: iframe_initiator,
            initiator_url: iframe_initiator_url,
            module: None,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: None,
        };
        let pending_id = loader_id.clone();
        // A speculation-rules prefetch of this URL, made by the document that navigates, answers it
        // instead of the network (`crate::prefetch`), including reloads and history traversals
        // whose `Location` or `History` belongs to the initiator document.
        let claim = self.claim_prefetch(page, &opts, history);
        let claim_url = opts.url.clone();
        let done: FetchDone = Box::new(move |b, res| {
                if let Some((dom, guard)) = &nav_guard {
                    pyro_webapi::csp::report_guard(dom, Some(guard), None);
                }
                let current = b.doc(page).and_then(|p| p.pending_loader.clone());
                if current.as_ref() != Some(&loader_id) {
                    return; // superseded by another navigation
                }
                if let Some(mut p) = b.doc_mut(page) {
                    p.pending_loader = None;
                    if let Some(cancel) = p.pending_cancel.take() {
                        cancel.disarm();
                    }
                }
                // A prerender whose response cannot be activated (not a success, a download, a
                // redirect out of the origin) is discarded before anything commits.
                let res = if page.child.is_none() && b.page(page.page).is_some_and(|p| p.prerender.is_some()) {
                    match b.prerender_response(page.page, res) {
                        Some(res) => res,
                        None => return,
                    }
                } else {
                    res
                };
                // A response that neither accepts nor subsumes the required policy fails with
                // net::ERR_BLOCKED_BY_CSP; one that accepts it enforces it (`enforce`).
                let judged = res
                    .and_then(|r| crate::csp_embedded::judge(b, page, requirement.as_ref(), r))
                    .and_then(|(r, enforce)| Ok((crate::ca_embedded::judge(b, page, required_allowlist.as_deref(), r)?, enforce)));
                let (res, enforce) = match judged {
                    Ok((resource, enforce)) => (Ok(resource), enforce),
                    Err(e) => (Err(e), None),
                };
                let required_csp = requirement.map(|r| r.policy);
                match res {
                    Ok(resource) if matches!(resource.status, 204 | 205) => {
                        // HTML "process a navigate response": a 204 or 205 response is not a navigation, whatever its `Content-Disposition` (Chrome starts no download). The
                        // frame keeps the document it shows (an iframe its initial about:blank one, Window
                        // object included), as Chrome does, which reports net::ERR_ABORTED to Page.navigate
                        // without firing a Navigation API `navigateerror`.
                        b.navigation_aborted_no_commit(page, &opts, loader_id, "net::ERR_ABORTED".into());
                    }
                    Ok(resource)
                        if (200..300).contains(&resource.status)
                            && (resource.content_disposition.as_deref().is_some_and(is_attachment)
                                || resource.mime == "application/octet-stream"
                                || sniff_text_plain_is_binary(&resource)) =>
                    {
                        // A Content-Disposition: attachment response turns the
                        // navigation into a download: nothing commits (Chrome
                        // reports net::ERR_ABORTED to Page.navigate without
                        // firing a Navigation API `navigateerror`).
                        b.navigation_aborted_no_commit(page, &opts, loader_id, "net::ERR_ABORTED".into());
                        // HTML: a document sandboxed without `allow-downloads` starts none.
                        let sandboxed = b.doc(page).is_some_and(|p| {
                            p.main_frame.sandbox.downloads_blocked
                                || (p.main_frame.owner.is_none()
                                    && b.page(page.page).and_then(|pg| pg.popup_sandbox).is_some_and(|f| f.downloads_blocked))
                        });
                        if let Some(frame_id) = b.doc(page).filter(|_| !sandboxed).map(|p| p.main_frame.id.clone()) {
                            let suggested = suggested_filename(
                                resource
                                    .content_disposition
                                    .as_deref()
                                    .and_then(disposition_filename)
                                    .as_deref()
                                    .unwrap_or(""),
                                &resource.url,
                            );
                            b.emit(page.page, PageEvent::DownloadStarted);
                            b.emit(
                                page.page,
                                PageEvent::Download {
                                    frame_id,
                                    url: resource.url,
                                    suggested_filename: suggested,
                                    body: Ok(bytes::Bytes::from(std::sync::Arc::unwrap_or_clone(resource.body))),
                                },
                            );
                        }
                    }
                    Ok(resource)
                        if page.child.is_none()
                            && resource.url.starts_with("data:")
                            && opts.cdp_request_id.is_none()
                            && !matches!(opts.reason, crate::NavigationReason::AddressBar | crate::NavigationReason::History) =>
                    {
                        b.navigation_failed(page, &opts, loader_id, "Not allowed to navigate top frame to data URL".into());
                        b.close_blocked_popup(page);
                    }
                    Ok(resource) if b.coop_sandbox_blocks(page, &resource) => {
                        // HTML "enforce a response's cross-origin opener policy": a sandboxed
                        // top-level navigation whose response has a COOP is a network error.
                        b.navigation_failed(page, &opts, loader_id, BLOCKED_BY_RESPONSE.into());
                        b.close_blocked_popup(page);
                    }
                    Ok(resource) if b.frame_ancestors_block(page, &resource) => {
                        // CSP `frame-ancestors` refuses this frame's ancestors: Chrome commits
                        // its (opaque-origin) error document instead, and the frame loads.
                        b.prepare_required_csp(page, required_csp, None);
                        if let Some(mut p) = b.doc_mut(page) {
                            p.committing_required_document_policy = required_doc_policy.clone();
                        }
                        b.commit_error_document(page, opts, loader_id, BLOCKED_BY_RESPONSE.into(), history);
                    }
                    Ok(resource) if b.embedder_policy_blocks(page, &opts, &resource) => {
                        // HTML "check a navigation response's adherence to its embedder policy": a
                        // frame of a `require-corp` or `credentialless` document refuses a response
                        // without a COEP of its own; as for `frame-ancestors`, Chrome commits its
                        // opaque-origin error document.
                        let required_doc_policy = required_doc_policy.clone();
                        b.prepare_required_csp(page, required_csp, None);
                        if let Some(mut p) = b.doc_mut(page) {
                            p.committing_required_document_policy = required_doc_policy.clone();
                        }
                        b.commit_error_document(page, opts, loader_id, BLOCKED_BY_RESPONSE.into(), history);
                    }
                    Ok(resource) if b.x_frame_options_block(page, &resource) => {
                        // `X-Frame-Options` refuses the frame (HTML "check a navigation
                        // response's adherence to X-Frame-Options"): the same opaque error
                        // document as `frame-ancestors`.
                        b.prepare_required_csp(page, required_csp, None);
                        if let Some(mut p) = b.doc_mut(page) {
                            p.committing_required_document_policy = required_doc_policy.clone();
                        }
                        b.commit_error_document(page, opts, loader_id, BLOCKED_BY_RESPONSE.into(), history);
                    }
                    Ok(resource) if (200..300).contains(&resource.status) || resource.status == 0 => {
                        b.note_requested_popup_url(page, &opts);
                        let mut opts = opts;
                        if b.doc_mut(page).is_some_and(|mut p| p.pending_post_dropped.take().as_ref() == Some(&loader_id)) {
                            opts.post = None;
                        }
                        opts.url = resource.url.clone();
                        b.prepare_required_csp(page, required_csp, enforce);
                        if let Some(mut p) = b.doc_mut(page) {
                            p.committing_required_document_policy = required_doc_policy;
                        }
                        match b.begin_document(page, &opts, loader_id.clone(), resource, history) {
                            Ok(()) => b.prefetch_committed(page, &loader_id.0),
                            Err(e) => b.navigation_failed(page, &opts, loader_id, e.to_string()),
                        }
                    }
                    Ok(resource) => {
                        // Error pages still commit in browsers; keep their body.
                        b.note_requested_popup_url(page, &opts);
                        let mut opts = opts;
                        if b.doc_mut(page).is_some_and(|mut p| p.pending_post_dropped.take().as_ref() == Some(&loader_id)) {
                            opts.post = None;
                        }
                        opts.url = resource.url.clone();
                        b.prepare_required_csp(page, required_csp, enforce);
                        if let Some(mut p) = b.doc_mut(page) {
                            p.committing_required_document_policy = required_doc_policy;
                        }
                        if let Err(e) = b.begin_document(page, &opts, loader_id.clone(), resource, history) {
                            b.navigation_failed(page, &opts, loader_id, e.to_string());
                        }
                    }
                    Err(e) => {
                        // A child frame a policy blocked commits the error document
                        // (`document_fetch_failed`), which keeps the requirement too.
                        if page.child.is_some() && e.starts_with(pyro_net::csp::BLOCKED_BY_CSP) {
                            b.prepare_required_csp(page, required_csp, None);
                            if let Some(mut p) = b.doc_mut(page) {
                                p.committing_required_document_policy = required_doc_policy;
                            }
                        }
                        b.document_fetch_failed(page, opts, loader_id, e, history)
                    }
                }
                // A traversal whose document did not commit (a download, a 204, a
                // network error) leaves the frame on the entry it was on.
                if let Some(nav) = b.doc(page).filter(|p| p.pending_loader.is_none()).map(|p| p.nav.clone()) {
                    nav.abandon_traversal();
                }
        });
        let fallback_id = pending_id.clone();
        let cancel = match claim {
            Some(crate::prefetch::Claim::Ready(prefetched)) => {
                self.deliver_prefetched(page, &req, pending_id.clone(), prefetched, done);
                None
            }
            Some(crate::prefetch::Claim::Pending(prefetch, started)) => {
                let target = url::Url::parse(&claim_url).ok();
                let waiter: crate::prefetch::Waiter = Box::new(move |b, prefetched| match prefetched {
                    Some(mut prefetched) => {
                        crate::prefetch::rebase_timing(&mut prefetched.resource, started);
                        b.deliver_prefetched(page, &req, fallback_id.clone(), prefetched, done);
                    }
                    // The prefetch failed, was not a success, was cleared, or its response does not
                    // serve this URL: the navigation goes to the network after all.
                    None => {
                        if !b.doc(page).is_some_and(|d| d.pending_loader.as_ref() == Some(&fallback_id)) {
                            return;
                        }
                        let cancel = loader.fetch_cancellable(b, req, done);
                        if let Some(mut d) = b.doc_mut(page).filter(|d| d.pending_loader.as_ref() == Some(&fallback_id)) {
                            d.pending_cancel = cancel;
                        }
                    }
                });
                match target {
                    Some(target) => self.prefetch_wait(prefetch, target, waiter),
                    None => waiter(self, None),
                }
                None
            }
            None => loader.fetch_cancellable(self, req, done),
        };
        if let Some(mut d) = self.doc_mut(page).filter(|d| d.pending_loader.as_ref() == Some(&pending_id)) {
            d.pending_cancel = cancel;
        }
        Ok(())
    }

    /// Answers the navigation `nav` of `page` with the response of a speculation-rules prefetch:
    /// the Network domain sees the navigation's request and response as Chrome reports a
    /// prefetched one (`pyro_net::NetClient::report_prefetched`), then `done` gets the response
    /// in a task, like a response from the network.
    fn deliver_prefetched(
        &mut self,
        page: FrameKey,
        nav: &FetchRequest,
        loader_id: LoaderId,
        prefetched: crate::prefetch::Prefetched,
        done: FetchDone,
    ) {
        let crate::prefetch::Prefetched { resource, head, activation } = prefetched;
        // Its cookies and beacon wait for the commit of this navigation (`prefetch_committed`).
        self.prefetch_claimed(&loader_id.0, activation);
        let network = self.report_prefetched_navigation(page, nav, &loader_id, &resource, head);
        let data_bytes = resource.body.len() as u64;
        self.scheduler().post(TaskSource::Networking, move |b| {
            if let Some(id) = network {
                b.report_resource_delivery(
                    page.page,
                    Some(&loader_id),
                    id,
                    pyro_net::NetworkDelivery { response: true, data_bytes, terminal: true },
                );
            }
            done(b, Ok(resource));
        });
    }

    /// Publishes the Network events of `nav` answered by `resource` (see `deliver_prefetched`)
    /// and lets observers drain the request announcement now, keeping the response behind its
    /// delivery frontier. `None`: no client, or no page.
    fn report_prefetched_navigation(
        &self,
        page: FrameKey,
        nav: &FetchRequest,
        loader_id: &LoaderId,
        resource: &Resource,
        head: pyro_net::ResponseHead,
    ) -> Option<pyro_net::RequestId> {
        let state = self.page(page.page)?;
        let net = self.context_net(state.context)?;
        let url = url::Url::parse(&nav.url).ok()?;
        let mut req = pyro_net::Request::get(url, pyro_net::Destination::Document);
        let referrer = request_referrer(self, nav);
        req.referrer = referrer.referrer;
        req.referrer_policy = referrer.policy;
        req.frame_id = nav.frame_id.clone();
        req.loader_id = nav.loader_id.clone();
        req.defaults = state.request_defaults.clone();
        req.top_level_site = pyro_net::cookies::partition_key(&req.url);
        let encoded = resource.timing.as_ref().and_then(|t| t.response.as_ref()).map_or(resource.body.len() as u64, |r| r.encoded);
        let body = resource.body.clone();
        let id = net.report_prefetched(&req, head, move || bytes::Bytes::from(body.as_ref().clone()), encoded);
        self.report_resource_delivery(page.page, Some(loader_id), id, pyro_net::NetworkDelivery { response: false, data_bytes: 0, terminal: false });
        Some(id)
    }

    /// Whether `resource`, the response of top-level frame `page`'s navigation, is refused for
    /// having a Cross-Origin-Opener-Policy other than `unsafe-none` (on it or on a redirect before
    /// it) while the browsing context has popup sandboxing flags: those its creator's sandbox
    /// (an iframe `sandbox` or a CSP `sandbox` of the creating document) passed on (HTML "enforce a
    /// response's cross-origin opener policy"). The response's OWN CSP `sandbox` does not block
    /// (Chrome loads it, in a new browsing context group, WPT coop-navigate-same-origin-csp-sandbox):
    /// what blocks is a COOP popup made by a sandboxed document (coop-csp-sandbox opens one from
    /// the CSP-sandboxed page).
    fn coop_sandbox_blocks(&self, page: FrameKey, resource: &Resource) -> bool {
        if page.child.is_some() || resource.coop.iter().all(|r| r.enforced.value == CoopValue::UnsafeNone) {
            return false;
        }
        self.page(page.page).is_some_and(|p| p.popup_sandbox.is_some())
    }

    /// HTML "navigate" to about:blank: the new document's cross-origin opener policy is the one of
    /// the top-level document of the frame that started the navigation when that frame is
    /// same-origin with it, else the default (`unsafe-none`); its origin is the initiator's.
    pub(crate) fn coop_of_blank_navigation(&self, initiator: FrameKey) -> CoopResponse {
        let Some(host) = self.page(initiator.page).map(|p| p.frames.clone()) else { return CoopResponse::default() };
        coop_of_blank_navigation_in(&host, initiator)
    }

    /// The top-level document of `page` just committed about:blank with the policy `response`
    /// (`coop_of_blank_navigation`): the window leaves its browsing context group when that policy
    /// does not match the one of the document it replaced, as for any other response.
    pub(crate) fn commit_blank_coop(&mut self, page: FrameKey, response: CoopResponse, initial_blank: bool) {
        let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return };
        let Some(page_dom) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return };
        let chain = [response];
        let switched = host.coop_requires_switch(&chain, initial_blank);
        let left = host.coop_committed(chain[0].enforced.value, chain[0].origin.clone(), switched);
        if switched {
            self.sever_openees(&host);
        }
        host.coop_note_commit(&chain[0], &page_dom, switched);
        if left {
            if let Some(p) = self.page_mut(page.page) {
                p.main_frame.name.clear();
            }
            self.sync_root(page.page);
        }
    }

    /// A popup's first navigation asked for `url` (what a redirect or its final response replaces in
    /// the options): the `initialPopupURL` of COOP access reports (HTML "coop access reporting").
    fn note_requested_popup_url(&self, page: FrameKey, opts: &NavigateOpts) {
        // Only a navigation the opener started (a client's `Page.navigate` carries a request id), as
        // the URL it asked for, without fragment or credentials (what a report may carry).
        if page.child.is_some() || opts.cdp_request_id.is_some() {
            return;
        }
        let url = pyro_webapi::csp_report::strip_url_for_report(&opts.url);
        if let Some(host) = self.page(page.page).map(|p| p.frames.clone()) {
            let mut state = host.coop.borrow_mut();
            if state.initial_blank && state.initial_popup_url.is_none() {
                state.initial_popup_url = Some(url);
            }
        }
    }

    /// A popup whose first navigation a sandboxed creator's COOP refused (`coop_sandbox_blocks`)
    /// is closed, as Chrome does: its opener reads `closed` and loses it, and the page closes.
    /// A popup that already has a document of its own stays, on the document it had.
    pub(crate) fn close_blocked_popup(&mut self, page: FrameKey) {
        if page.child.is_some() || !self.doc(page).is_some_and(|d| d.nav.is_initial_blank()) {
            return;
        }
        let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return };
        if let Some(ticket) = host.popup.borrow().clone() {
            ticket.sever();
        }
        if let Some(frame_id) = self.doc(page).map(|d| d.main_frame.id.clone()) {
            self.emit(page.page, PageEvent::CloseRequested { frame_id });
        }
    }

    /// HTML "check if COOP values require a browsing context group switch": the top-level page
    /// `left` moved to a new browsing context group, so a popup it had opened is no longer related
    /// to it: the popup's `opener` is null and `left` sees a closed window for it.
    fn sever_openees(&self, left: &Rc<crate::frames::FrameHost>) {
        for page in &self.pages {
            let opened_by_left =
                page.frames.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade).is_some_and(|opener| Rc::ptr_eq(&opener, left));
            if opened_by_left {
                if let Some(ticket) = page.frames.popup.borrow().clone() {
                    ticket.sever();
                }
            }
        }
    }

    /// The embedder policy a local-scheme navigation (`about:blank`, `blob:`, `data:`) inherits
    /// when `opts` navigates `page` to `url`. Returns `None` when it falls back to the parent's own
    /// policy container (e.g. `about:srcdoc` or non-document-initiated initial loads), which matches
    /// the parent and therefore never triggers a parent COEP mismatch.
    fn local_scheme_embedder_policy(&self, page: FrameKey, opts: &NavigateOpts, url: &str) -> Option<pyro_net::EmbedderPolicy> {
        if url.starts_with("about:srcdoc") {
            return None;
        }
        if url.starts_with("blob:") {
            if let Some(dom) = blob_creator(self, page.page, url).and_then(|(host, key)| host.page_dom(key)) {
                return Some(dom.embedder_policy());
            }
        }
        opts.initiator_csp
            .as_ref()
            .filter(|_| self.initiator_owns_origin(page, url, opts.initiator_origin.as_deref()))
            .map(|csp| csp.embedder_policy)
    }

    /// HTML "check a navigation response's adherence to its embedder policy": whether `resource`, the
    /// response of child frame `page`'s navigation, is refused because the embedding document's
    /// cross-origin embedder policy is `require-corp` or `credentialless` and the response's (or
    /// inherited local-scheme document's) is `unsafe-none`.
    fn embedder_policy_blocks(&self, page: FrameKey, opts: &NavigateOpts, resource: &Resource) -> bool {
        if page.child.is_none() {
            return false;
        }
        let doc_policy = if is_local_scheme(&resource.url) {
            self.local_scheme_embedder_policy(page, opts, &resource.url)
        } else {
            Some(resource.embedder_policy)
        };
        if doc_policy != Some(pyro_net::EmbedderPolicy::UnsafeNone) {
            return false;
        }
        self.embedder_policy_blocks_parent(page, &resource.url, resource.ephemeral_jar)
    }

    /// Parent COEP check and `"navigation"` violation reporting once a child frame navigation's own
    /// (or inherited) embedder policy is known to be `unsafe-none`.
    pub(crate) fn embedder_policy_blocks_parent(&self, page: FrameKey, url: &str, ephemeral_jar: bool) -> bool {
        let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return false };
        // A credentialless frame (its container's attribute, or an ancestor's) may embed a document
        // without a COEP under a `require-corp` or `credentialless` parent: its storage and
        // credentials are ephemeral already. That holds only when this navigation really went out with
        // the ephemeral jar, not when the container's attribute changed since the request was made.
        if ephemeral_jar {
            return false;
        }
        let parent = host.parent_key(page);
        let Some(dom) = host.page_dom(parent) else { return false };
        // A credentialless embedder's frames need no policy of their own.
        if dom.is_credentialless() {
            return false;
        }
        // The embedding document reports the mismatch: what its report-only policy would refuse
        // (`reporting`) and, when its enforced policy refuses it, that too (`enforce`).
        use pyro_webapi::coep_report::queue_violation;
        // (A Document-Isolation-Policy constrains subresources, not the frames it embeds.)
        let reporting = dom.embedder_reporting();
        if reporting.report_only != pyro_net::EmbedderPolicy::UnsafeNone && !reporting.report_only_dip {
            queue_violation(&dom, None, "navigation", url, None, true);
        }
        let blocks = dom.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone && !reporting.dip;
        if blocks {
            queue_violation(&dom, None, "navigation", url, None, false);
        }
        blocks
    }

    /// Whether CSP `frame-ancestors` blocks `resource`, the response of child frame `page`'s
    /// navigation (CSP3 §6.4.2.1 "navigation response check"): its header policies (a page
    /// that bypasses CSP has none) against the origins of every frame above it. The
    /// violations are not fired at any document: the response never becomes one, and Chrome
    /// fires no `securitypolicyviolation` at the embedder (they only go to the response
    /// policy's `report-uri` / `report-to`, sent from here, report-only ones too).
    /// (`X-Frame-Options` is [`Browser::x_frame_options_block`].)
    fn frame_ancestors_block(&self, page: FrameKey, resource: &Resource) -> bool {
        if page.child.is_none() || self.page(page.page).is_some_and(|p| p.bypass_csp) {
            return false;
        }
        let Some(csp) = resource.header_csp.as_deref() else { return false };
        if !csp.to_ascii_lowercase().contains("frame-ancestors") {
            return false;
        }
        let Ok(url) = url::Url::parse(&resource.url) else { return false };
        let mut list = pyro_net::csp::PolicyList::new(Some(&url));
        let (enforce, report_only) = csp.split_once('\n').unwrap_or((csp, ""));
        list.add_header(enforce, pyro_net::csp::Disposition::Enforce);
        list.add_header(report_only, pyro_net::csp::Disposition::Report);
        // A chain that cannot be read is refused by every source list (an opaque ancestor).
        let ancestors = self.ancestor_origins(page).unwrap_or_else(|| vec![None]);
        let outcome = list.frame_ancestors_check(&ancestors);
        if !outcome.violations.is_empty() {
            // The frame's current document supplies the network the reports go out on.
            if let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
                pyro_webapi::csp::report_response_violations(
                    &bindings,
                    &outcome.violations,
                    &resource.url,
                    resource.status,
                    resource.reporting_endpoints.as_deref(),
                );
            }
        }
        outcome.blocked
    }

    /// The origins of every frame above child frame `page`, parent first (an opaque one, a
    /// sandboxed frame's, as `None`). `None` for the whole list when a frame of the chain cannot
    /// be looked up: a truncated list would let a check over "every ancestor" pass over fewer, so
    /// callers fail closed.
    fn ancestor_origins(&self, page: FrameKey) -> Option<Vec<Option<url::Url>>> {
        let mut ancestors = Vec::new();
        let mut next = self.doc(page)?.main_frame.parent.clone();
        while let Some(id) = next.take() {
            let frame = self.frame(page.page, &id)?;
            ancestors.push(if frame.origin == "null" { None } else { url::Url::parse(&frame.origin).ok() });
            next = frame.parent;
        }
        Some(ancestors)
    }

    /// Whether `X-Frame-Options` blocks `resource`, the response of child frame `page`'s
    /// navigation (HTML "check a navigation response's adherence to X-Frame-Options"): the
    /// decision is [`x_frame_options_blocks`]. It is not CSP, so `Page.setBypassCSP` does not skip
    /// it. A blocked response commits the opaque error document, as `frame-ancestors` does.
    fn x_frame_options_block(&self, page: FrameKey, resource: &Resource) -> bool {
        let Some(value) = resource.x_frame_options.as_deref() else { return false };
        if page.child.is_none() {
            return false;
        }
        let ancestors = self.ancestor_origins(page);
        x_frame_options_blocks(value, &resource.url, resource.header_csp.as_deref(), ancestors.as_deref())
    }

    /// The document request of a navigation failed on the network. A new
    /// window's navigation (its top-level frame still shows its first
    /// about:blank document: a popup, a new target) then commits an error
    /// document ([`Browser::commit_error_document`]), as Chrome commits
    /// one, so the window has a document and clients waiting for its first
    /// commit (Playwright's `popup` event) go on. So does a child frame whose
    /// navigation CSP blocked (the parent's `frame-src`, or the frame's
    /// required policy: CSP Embedded Enforcement): Chrome's error
    /// document is opaque, so the frame reads as blocked (cross-origin), not
    /// as its parent's same-origin about:blank. Any other navigation fails
    /// and leaves the document as it was (Chrome would show its error page
    /// there too).
    fn document_fetch_failed(
        &mut self,
        page: FrameKey,
        opts: NavigateOpts,
        loader_id: LoaderId,
        error: String,
        history: HistoryHandling,
    ) {
        let new_window = page.child.is_none() && self.doc(page).is_some_and(|d| d.nav.is_first_blank());
        let blocked_frame = page.child.is_some() && error.starts_with(pyro_net::csp::BLOCKED_BY_CSP);
        // A child frame shows Chrome's error document for a network error too (a redirect to an
        // about: or other non-HTTP(S) URL, or an unparseable redirect target, is one): its document
        // is then of an opaque origin, which its embedder cannot script (WPT
        // navigating-across-documents/redirect-to-about, redirect-to-unparseable-url).
        let failed_frame = page.child.is_some()
            && !error.contains("The service worker's response failed:")
            && (shows_error_document(&error) || error == "net::ERR_INVALID_URL");
        if new_window && error == "net::ERR_UNSAFE_REDIRECT" && opts.cdp_request_id.is_none() {
            self.navigation_failed(page, &opts, loader_id, error);
            self.close_blocked_popup(page);
        } else if (new_window && shows_error_document(&error)) || failed_frame || blocked_frame {
            self.commit_error_document(page, opts, loader_id, error, history);
        } else {
            self.navigation_failed(page, &opts, loader_id, error);
        }
    }

    /// Commits Chrome's error document for a navigation that failed with
    /// `error`: an empty HTML document at [`crate::ERROR_DOCUMENT_URL`]
    /// (chromium-headless-shell's is empty too; Chrome's full build fills
    /// it with its "This site can't be reached" page), opaque origin, under
    /// the failed navigation's loader, with the URL it could not reach as
    /// its frame's `unreachable` and its session history entry's URL (a
    /// reload fetches that URL again). As in Chrome, `Page.navigate` first
    /// gets the error (`FrameNavigateFailed` with `error_page`), then the
    /// document commits and loads. In a child frame (a CSP block) the frame
    /// then loads like any other, firing its container's `load`.
    pub(crate) fn commit_error_document(
        &mut self,
        page: FrameKey,
        opts: NavigateOpts,
        loader_id: LoaderId,
        error: String,
        history: HistoryHandling,
    ) {
        let Some(frame_id) = self.doc(page).map(|p| p.main_frame.id.clone()) else { return };
        pyro_webapi::fail_client_navigate(&frame_id.0);
        self.forget_network_activity(page, &loader_id);
        self.emit(
            page.page,
            PageEvent::FrameNavigateFailed {
                frame_id: frame_id.clone(),
                loader_id: loader_id.clone(),
                url: opts.url.clone(),
                error: error.clone(),
                cdp_request_id: opts.cdp_request_id,
                error_page: true,
            },
        );
        let unreachable = crate::NavigationError { url: opts.url.clone(), error };
        let document = NavigateOpts { post: None, url: crate::ERROR_DOCUMENT_URL.into(), cdp_request_id: None, ..opts };
        let resource = Resource {
            url: crate::ERROR_DOCUMENT_URL.into(),
            status: 200,
            mime: "text/html".into(),
            charset: None,
            multipart_boundary: None,
            body: Default::default(),
            immutable_local: false,
            content_disposition: None,
            header_csp: None,
            allow_csp_from: None,
            refresh: None,
            content_language: None, content_dpr: None,
            last_modified: None,
            reporting_endpoints: None, permissions_policy: None,
            connection_allowlist: None,
            link_fetches: Vec::new(),
            integrity_headers: None, integrity_policy: None,
            x_frame_options: None,
            allow_connection_allowlist_from: None,
            dictionary_links: Vec::new(),
            speculation_rules: Vec::new(),
            no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
            referrer_policy: None,
            origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
            embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
            embedder_reporting: Default::default(),
            coop: Vec::new(),
            sent_referrer: None,
            timing: None,
            partial: None,
                nosniff: false,
            opaque: false,
            cors_same_origin: false,
        };
        if let Err(e) =
            self.begin_document_with(page, &document, loader_id.clone(), resource, history, Some(unreachable))
        {
            // Nothing committed: the navigation ends as a plain failure.
            self.emit(
                page.page,
                PageEvent::FrameNavigateFailed {
                    frame_id,
                    loader_id,
                    url: document.url,
                    error: e.to_string(),
                    cdp_request_id: None,
                    error_page: false,
                },
            );
            // As `navigation_failed`: a child frame still releases its parent's load-event
            // blocker.
            if page.child.is_some() {
                self.finish_blank_document(page);
            }
        }
    }

    pub(crate) fn navigation_failed(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        loader_id: LoaderId,
        error: String,
    ) {
        self.navigation_ended(page, opts, loader_id, error, true);
    }

    pub(crate) fn navigation_aborted_no_commit(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        loader_id: LoaderId,
        error: String,
    ) {
        self.navigation_ended(page, opts, loader_id, error, false);
    }

    fn navigation_ended(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        loader_id: LoaderId,
        error: String,
        abort_hooks: bool,
    ) {
        let Some(frame_id) = self.doc(page).map(|p| p.main_frame.id.clone()) else { return };
        pyro_webapi::fail_client_navigate(&frame_id.0);
        // The activation this navigation carried dies with it: no later commit may take it.
        let mut superseded = false;
        if let Some(mut state) = self.doc_mut(page) {
            if state.pending_loader.as_ref() == Some(&loader_id) {
                state.pending_loader = None;
                state.pending_cancel = None;
                state.pending_script = None;
                state.pending_planned = None;
                state.pending_post_dropped = None;
            } else if state.pending_loader.is_some() {
                superseded = true;
            }
            state.nav.directive_gesture.set(None);
            if abort_hooks {
                state.nav.navigation_stopped();
            }
        }
        self.forget_network_activity(page, &loader_id);
        // A popup's navigator note was for this navigation, which commits nothing.
        if page.child.is_none() {
            if let Some(ticket) = self.page(page.page).and_then(|p| p.frames.popup.borrow().clone()) {
                ticket.clear_navigator_csp();
            }
        }
        let sw_failed = error.contains("The service worker's response failed:");
        self.emit(
            page.page,
            PageEvent::FrameNavigateFailed {
                frame_id,
                loader_id,
                url: opts.url.clone(),
                error,
                cdp_request_id: opts.cdp_request_id,
                error_page: false,
            },
        );
        // A failed initial child navigation leaves its initial empty document
        // usable, but must release the parent's load-event blocker. If a
        // replacement navigation is already pending, unblock the parent's load
        // event without firing the iframe's own `load` yet.
        if page.child.is_some() && !sw_failed {
            if superseded {
                if let Some(mut state) = self.doc_mut(page) {
                    state.unblocked_parent_load = true;
                }
                if let Some(parent) = self
                    .page(page.page)
                    .and_then(|p| p.frames.frame(page))
                    .and_then(|f| f.parent)
                    .and_then(|id| self.page(page.page).and_then(|p| p.frames.key(&id)))
                {
                    self.maybe_fire_load(parent);
                }
            } else {
                self.finish_blank_document(page);
            }
        }
    }

    /// The CSP a document at `url` committing in frame `page` inherits (CSP3 § 4.2.1): one a
    /// `javascript:` result set aside (the document it replaces); else for `about:srcdoc` its
    /// parent's; for `about:blank`, `blob:` and `data:` its parent's, or in a popup's top-level
    /// frame its creator's (as the document that started the navigation usually is); `None` for
    /// any other URL. What a `javascript:` result set aside is taken only by its own frame.
    pub(crate) fn local_scheme_csp(&mut self, page: FrameKey, url: &str) -> Option<pyro_webapi::csp::InheritedCsp> {
        if self.csp_inherit_next.as_ref().is_some_and(|(k, _)| *k == page) {
            return self.csp_inherit_next.take().map(|(_, i)| i);
        }
        if !is_local_scheme(url) {
            return None;
        }
        let host = self.page(page.page).map(|p| p.frames.clone())?;
        if page.child.is_some() {
            let parent = host.parent_key(page);
            return host.page_dom(parent).map(|dom| pyro_webapi::csp::InheritedCsp::of(&dom));
        }
        let creator = host.creator_csp.borrow().clone();
        creator
    }

    /// The policies of frame `page`'s document, for the reload of it (`history`) that is about to replace
    /// it, when it is a local-scheme document at `url` itself: its policy container is kept (HTML "determining
    /// navigation params policy container": the history policy container, WPT inheritance/location-reload).
    /// Read BEFORE the commit, which makes the new, empty document the frame's. `about:srcdoc` is reloaded
    /// from its parent's.
    pub(crate) fn reload_csp(&self, page: FrameKey, history: HistoryHandling, url: &str) -> Option<pyro_webapi::csp::InheritedCsp> {
        if history != HistoryHandling::Reload || !is_local_scheme(url) || url.starts_with("about:srcdoc") {
            return None;
        }
        let own = self.doc(page).filter(|d| d.main_frame.url == url).and_then(|d| d.main_frame.page_dom.clone());
        own.map(|dom| pyro_webapi::csp::InheritedCsp::of(&dom))
    }

    /// The policy container a local-scheme document gets when `opts` navigates frame `page` to `url`
    /// (HTML "determining navigation params policy container", CSP3 § 4.2.1), in this order:
    /// 1. a `javascript:` result's, set aside ([`Browser::local_scheme_csp`]);
    /// 2. (a reload's own, [`Browser::reload_csp`], taken before the commit by its callers);
    /// 3. the navigation INITIATOR's (`NavigateOpts::initiator_csp`, or the note a popup's navigator left),
    ///    for about:blank, `blob:` and `data:` alike, not the parent's, the popup creator's or the blob
    ///    creator's: a window another one navigates to about:blank takes the navigator's policies (WPT
    ///    window-open-local-after-network-scheme), and a strict page that navigates a frame to a blob a laxer
    ///    document made imposes its own list. It is used only when the initiator owns the document's origin
    ///    ([`Browser::initiator_owns_origin`]): origin and policy come from one document;
    /// 4. otherwise the parent's, or a popup's creator's ([`Browser::local_scheme_csp`]).
    /// `None` for any other URL. Whatever the popup's navigator note says, it is spent here: the note is for
    /// the navigation that commits next, never a later one.
    pub(crate) fn navigation_csp(&mut self, page: FrameKey, opts: &NavigateOpts, url: &str) -> Option<pyro_webapi::csp::InheritedCsp> {
        let noted = if page.child.is_none() { self.take_navigator_note(page, url) } else { None };
        if self.csp_inherit_next.as_ref().is_some_and(|(k, _)| *k == page) || !is_local_scheme(url) {
            return self.local_scheme_csp(page, url);
        }
        // HTML / Fetch: a `blob:` URL's policy container comes from the environment that created it
        // (its blob URL entry's creator), rather than a same-origin initiator that later navigates to it.
        if url.starts_with("blob:") {
            if let Some(creator) = blob_creator(self, page.page, url)
                .and_then(|(host, key)| host.page_dom(key))
                .map(|dom| pyro_webapi::csp::InheritedCsp::of(&dom))
            {
                return Some(creator);
            }
        }
        if url.starts_with("about:srcdoc") {
            if opts.reason == crate::NavigationReason::History {
                if let Some(csp) = opts.initiator_csp.as_ref() {
                    return Some((**csp).clone());
                }
            }
        } else {
            let from = opts
                .initiator_csp
                .as_ref()
                .map(|csp| (opts.initiator_origin.clone(), (**csp).clone()))
                .or_else(|| {
                    // The note is for the navigation the opener asked for, which the embedder starts with
                    // the opener's origin as its initiator: a later one (`Page.navigate`, a traversal) has none.
                    noted
                        .filter(|(origin, _)| opts.initiator_origin.as_deref() == Some(origin.as_str()))
                        .map(|(origin, csp)| (Some(origin), (*csp).clone()))
                });
            if let Some((origin, csp)) = from {
                if self.initiator_owns_origin(page, url, origin.as_deref()) {
                    return Some(csp);
                }
            }
        }
        self.local_scheme_csp(page, url)
    }

    /// Whether a navigation of frame `page` to the local-scheme `url`, started by a document of origin
    /// `initiator` (serialized; `None`: unknown), may give the new document that document's policy list: the
    /// document's origin must be the initiator's, as the list and the origin of a document belong together
    /// (an ancestor of another site that navigates a victim's child frame to about:blank gets a document of
    /// the VICTIM's origin, whose policy it must not set). about:blank takes its parent's (or its opener's)
    /// origin, a `blob:` document the URL's; `data:` and a window nobody opened get an origin of their own,
    /// which nobody else's documents share, so any initiator may give those its list. An opaque origin
    /// of the parent or opener ("null") belongs to no initiator that can be told from another: it is refused.
    fn initiator_owns_origin(&self, page: FrameKey, url: &str, initiator: Option<&str>) -> bool {
        let document = if url.starts_with("blob:") {
            Some(origin_of(url))
        } else if crate::matches_about_blank(url) {
            let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return false };
            if page.child.is_some() {
                host.frame(host.parent_key(page)).map(|f| f.origin)
            } else {
                self.page(page.page).and_then(|p| p.opener_origin.as_ref().map(|o| o.0.clone()))
            }
        } else {
            None
        };
        match document {
            None => true,
            Some(origin) if origin == "null" => url.starts_with("blob:"),
            Some(origin) => initiator == Some(origin.as_str()),
        }
    }

    /// What a popup's navigator noted for the navigation to `url` that is committing in top-level frame
    /// `page` (`PopupState::note_navigator`): its origin and policy container. The note is taken by every
    /// commit of the popup, whether or not it is for this URL, and dropped when a navigation fails, so a
    /// stale one is never applied to a later navigation.
    fn take_navigator_note(&self, page: FrameKey, url: &str) -> Option<(String, std::sync::Arc<pyro_webapi::csp::InheritedCsp>)> {
        let ticket = self.page(page.page).and_then(|p| p.frames.popup.borrow().clone())?;
        ticket.take_navigator_csp(url)
    }

    /// The Document-Isolation-Policy of the document that creates a local-scheme document in frame `page`: its
    /// parent's, or in a popup's top-level frame its opener's (`None`: no creator).
    pub(crate) fn creator_isolation(&self, page: FrameKey) -> Option<u8> {
        let host = self.page(page.page).map(|p| p.frames.clone())?;
        if page.child.is_some() {
            return host.page_dom(host.parent_key(page)).map(|dom| dom.document_isolation());
        }
        let opener = host.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade)?;
        let creator = host.opener_frame.get().filter(|k| k.page == opener.page).unwrap_or(FrameKey { page: opener.page, child: None });
        opener.page_dom(creator).map(|dom| dom.document_isolation())
    }

    /// Whether the navigation to `url` may invoke a text directive of it (URL Fragment Text
    /// Directives "should allow text fragment"): a browser-initiated one (an address bar
    /// navigation) or one started with a user activation, of a top-level document that has no
    /// opener (a popup `window.open` made keeps one unless `noopener`), or of a frame
    /// same-origin with its top-level document. A traversal and a frame's `src` never do.
    fn text_directive_allowed(&self, page: FrameKey, opts: &NavigateOpts, url: &str, mime: &str) -> bool {
        use crate::NavigationReason;
        let essence = pyro_net::parse_content_type(mime).0;
        if !essence.eq_ignore_ascii_case("text/html") && !essence.eq_ignore_ascii_case("text/plain") {
            return false;
        }
        let Some(state) = self.doc(page) else { return false };
        let gesture = state.nav.directive_gesture.get();
        let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return false };
        if page.child.is_some() {
            let top_origin = self.doc(FrameKey::from(page.page)).map(|d| d.main_frame.origin.clone());
            return matches!(opts.reason, NavigationReason::Script | NavigationReason::Anchor | NavigationReason::FormGet) && gesture == Some(true) && top_origin.as_deref() == Some(origin_of(url).as_str());
        }
        // A window that kept a cross-origin opener invokes none (the opener could read the scroll
        // position through a cross-origin side channel). A same-origin opener already shares access.
        let has_opener = host.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade);
        let opener_cleared = host.popup.borrow().as_ref().is_some_and(|t| t.opener_cleared());
        if let (Some(opener_host), false) = (has_opener, opener_cleared) {
            let opener_origin = opener_host.frame(FrameKey::from(opener_host.page)).map(|f| f.origin);
            let same_origin_opener = opener_origin.as_deref().is_some_and(|o| o != "null" && o == origin_of(url));
            if !same_origin_opener {
                return false;
            }
        }
        match opts.reason {
            NavigationReason::AddressBar => opts.cdp_request_id.is_some() || gesture != Some(false),
            NavigationReason::Anchor | NavigationReason::FormGet | NavigationReason::FormPost | NavigationReason::Script => {
                gesture == Some(true)
            }
            NavigationReason::History | NavigationReason::InitialFrameNavigation => false,
        }
    }

    pub(crate) fn begin_document(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        loader_id: LoaderId,
        resource: Resource,
        history: HistoryHandling,
    ) -> Result<(), JsError> {
        self.begin_document_with(page, opts, loader_id, resource, history, None)
    }

    /// [`Browser::begin_document`] of the error document of `unreachable`
    /// when it is set ([`Browser::commit_document`]).
    fn begin_document_with(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        loader_id: LoaderId,
        mut resource: Resource,
        history: HistoryHandling,
        unreachable: Option<crate::NavigationError>,
    ) -> Result<(), JsError> {
        // MIME Sniffing: a response of an unknown type renders as what its bytes are.
        // (`X-Content-Type-Options: nosniff` keeps the supplied type.)
        if unreachable.is_none() && !resource.nosniff {
            if let Some(mime) = sniff_unknown_document_mime(&resource.mime, &resource.body) {
                resource.mime = mime.to_owned();
            }
        }
        // CSP Embedded Enforcement: the required policy this document accepted, taken before
        // anything can fail (`Browser::prepare_required_csp`).
        let enforce_required = self.doc_mut(page).and_then(|mut p| p.enforce_required_csp.take());
        // URL Fragment Text Directives: the directive leaves the document's URL (and its session
        // history entry); whether it activates is decided now, while the document it replaces
        // is still the active one.
        let stripped;
        let mut opts = opts;
        let mut text_directive = None;
        if unreachable.is_none() {
            if let Some((url, directives)) = strip_fragment_directive(&resource.url) {
                let allowed = self.text_directive_allowed(page, opts, &resource.url, &resource.mime);
                text_directive = Some((directives, allowed));
                resource.url = url.clone();
                stripped = NavigateOpts { url, ..opts.clone() };
                opts = &stripped;
            }
        }
        let activation = self.doc(page).and_then(|d| d.nav.directive_gesture.take());
        let origin = origin_of(&resource.url);
        // A `blob:` document has no response headers of its own: it inherits the
        // Cross-Origin-Opener-Policy of the document that navigates to it, which for a popup's
        // first navigation is its creator's (Chrome; WPT blob-popup, coep-blob-popup). Matching that
        // policy against the blob's origin (its creator's) keeps the opener of a same-origin blob.
        if page.child.is_none() && unreachable.is_none() && resource.url.starts_with("blob:") {
            let creator = blob_creator(self, page.page, &resource.url);
            let creator_state = creator.as_ref().and_then(|(host, key)| key.child.is_none().then(|| host.coop.borrow().clone()));
            resource.coop = vec![blob_creator_coop(&origin, creator_state.as_ref(), &resource.url)];
        }
        // The policy the navigation request was sent with (its initiator's).
        let policy = match (&opts.referrer, opts.referrer_policy) {
            (Some(_), None) if resource.sent_referrer.is_none() => {
                self.doc(page).and_then(|p| p.main_frame.page_dom.as_ref().map(|d| d.referrer_policy()))
            }
            (_, policy) => policy,
        };
        // Navigation Timing: the commit takes the fetch's phases (and a
        // failed commit must not leave them for the next one).
        let nav = self.doc(page).map(|p| p.nav.clone());
        if let Some(nav) = &nav {
            let mut incoming = resource.timing.take();
            // A top-level navigation that joins a new browsing context group (COOP) does not
            // expose its cross-origin redirects, whatever they opted in to: the timing would cross
            // the group (WPT navigation-timing/response-start-after-coop-bcg-switch).
            if page.child.is_none() && !resource.coop.is_empty() {
                let switched = self.page(page.page).is_some_and(|p| p.frames.coop_requires_switch(&resource.coop, p.frames.coop_initial_blank_now()));
                if let Some(fetch) = incoming.as_mut().filter(|_| switched) {
                    if let Some(response) = fetch.response.as_mut() {
                        response.redirects_exposed = false;
                        // A COOP browsing context group switch isolates the new group's time origin from
                        // pre-switch cross-origin redirect timing when redirects are not exposed.
                        if response.timing.cross_origin_redirect {
                            if let Some(fetch_start) = response.timing.fetch_start {
                                fetch.start = fetch_start;
                            }
                        }
                    }
                }
            }
            nav.set_incoming_fetch(incoming);
        }
        // CSP `sandbox` of the response (enforced, unless the page bypasses CSP): part of the
        // sandboxing flags that decide the document's origin at commit.
        // A `javascript:` result adds those of the document it replaces.
        let mut inherited_sandbox =
            self.csp_sandbox_next.take_if(|(k, _)| *k == page).map(|(_, flags)| flags);
        // A top-level frame's local-scheme document (`blob:`, `data:`, about:blank) has the policy
        // container of the document that navigated to it (HTML "determining navigation params
        // policy container"; for `blob:` its URL's creator). Pyro does not track that document
        // here; when the frame's current document is CSP-sandboxed and a document started the
        // navigation (not the embedder or a history traversal, which restore no policy
        // container of it), it is that one or a document allowed to navigate it, and its
        // policies and sandbox are kept: a sandboxed page cannot shed them by navigating itself
        // to a `blob:` or `data:` URL it made.
        let document_initiated = opts.cdp_request_id.is_none()
            && !matches!(opts.reason, crate::NavigationReason::AddressBar | crate::NavigationReason::History);
        let bypass = self.page(page.page).is_some_and(|p| p.bypass_csp);
        let mut kept_csp = None;
        if document_initiated
            && !bypass
            && page.child.is_none()
            && inherited_sandbox.is_none()
            && is_local_scheme(&resource.url)
        {
            let current = self.doc(page).and_then(|d| Some((d.csp_sandbox?, d.main_frame.page_dom.clone()?)));
            if let Some((flags, dom)) = current {
                inherited_sandbox = Some(flags);
                kept_csp = Some(pyro_webapi::csp::InheritedCsp::of(&dom));
            }
        }
        // A reload of a local-scheme document keeps the policies it has (`Browser::reload_csp`), read now,
        // while the document is what it was (the commit below replaces it).
        if kept_csp.is_none() && !bypass && unreachable.is_none() {
            kept_csp = self.reload_csp(page, history, &resource.url);
        }
        // A popup's top-level local-scheme document (its first about:blank navigation, `blob:`,
        // `data:`) has its creator's policy container, CSP `sandbox` included (WPT
        // sandbox-inherit-to-blank-document-unsandboxed).
        if !bypass && page.child.is_none() && inherited_sandbox.is_none() && is_local_scheme(&resource.url) {
            inherited_sandbox = self.page(page.page).and_then(|p| {
                let creator = p.frames.creator_csp.borrow();
                creator.as_ref().and_then(crate::frames::csp_sandbox_of)
            });
        }
        // The same container's embedder policy (HTML § 7.1.4) goes with it: a top-level local-scheme
        // document a script navigated to (`location = blobURL`) has the one of the document that did.
        let prior_embedder = (document_initiated && page.child.is_none() && is_local_scheme(&resource.url))
            .then(|| {
                self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|dom| (dom.embedder_policy(), dom.embedder_reporting())))
            })
            .flatten();
        let csp_sandbox = resource
            .header_csp
            .as_deref()
            .filter(|_| !self.page(page.page).is_some_and(|p| p.bypass_csp))
            .and_then(|csp| crate::frames::Sandbox::from_csp(csp.split_once('\n').map_or(csp, |(enforce, _)| enforce)));
        let required_sandbox = enforce_required
            .as_deref()
            .filter(|_| !self.page(page.page).is_some_and(|p| p.bypass_csp))
            .and_then(|csp| crate::frames::Sandbox::from_csp(csp.split_once('\n').map_or(csp, |(enforce, _)| enforce)));
        let csp_sandbox = [csp_sandbox, inherited_sandbox, required_sandbox].into_iter().flatten().reduce(|mut a, b| {
            a.merge(b);
            a
        });
        if let Some(mut state) = self.doc_mut(page) {
            state.committing_csp_sandbox = csp_sandbox;
            state.committing_opaque_plugin = unreachable.is_none() && resource.mime.eq_ignore_ascii_case("application/pdf");
        }
        let error_document = unreachable.is_some();
        // Bounce Tracking Mitigations: the sites this response's redirect chain went through.
        if !error_document {
            self.bounce_response_committed(page, Browser::bounce_response_sites(&resource.coop, &resource.url));
        }
        // COOP navigation reports (HTML "cross-origin opener policy reporting"): the reports about
        // the document being replaced and about redirects go out now, while that document is the
        // active one; those the new document receives are queued once it has its endpoints.
        let coop_reports = if page.child.is_none() && !error_document && !resource.coop.is_empty() {
            let host = self.page(page.page).map(|p| p.frames.clone());
            let carrier = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
            let referrer = resource.sent_referrer.clone().or_else(|| opts.referrer.clone()).unwrap_or_default();
            host.map(|host| {
                crate::coop_report::queue_navigation_reports(&host, carrier.as_ref(), &resource.coop, &referrer, &opts.url)
            })
        } else {
            None
        };
        // Whether the document being replaced is still a popup's initial about:blank one, which has its
        // creator's policy: asked now, before the commit makes it a past document.
        let coop_initial_blank = page.child.is_none()
            && self.page(page.page).map(|p| p.frames.clone()).is_some_and(|host| host.coop_initial_blank_now());
        // The Document-Isolation-Policy of the document that is about to commit: its response's, or for a
        // local-scheme document its creator's (`commit_document` compares it with the previous document's
        // for Window reuse).
        let isolation = if is_local_scheme(&resource.url) { self.creator_isolation(page).unwrap_or(0) } else { resource.isolation_policy };
        self.isolation_next = Some((page, isolation));
        // A redirect chain that left the origin it ended at never lends its document an old view
        // transition state (Chrome: a "cross-origin redirect" navigation has none). The loader names
        // each hop's origin in `coop` (none for a local-scheme document, which has no redirects).
        // Positive evidence is required: a hop list that says nothing (a local or embedder-supplied
        // resource) proves nothing, so it counts as crossing (it also leaves `pageswap`'s activation null).
        let chain_proven = view_transition_chain_allowed(&resource.coop, &origin, false);
        if !chain_proven {
            self.cross_origin_redirect_next = Some(page);
        }
        // A COOP browsing context group switch (computed here: the commit below cannot see it) never
        // carries pixels across.
        let group_switch = page.child.is_none()
            && self.page(page.page).map(|p| p.frames.clone()).is_some_and(|host| host.coop_requires_switch(&resource.coop, coop_initial_blank));
        if group_switch {
            self.view_transition_blocked_next = Some(page);
        }
        let js_prior_dom = if self.csp_inherit_next.as_ref().is_some_and(|(k, _)| *k == page) {
            self.doc(page).and_then(|d| d.main_frame.page_dom.clone())
        } else {
            None
        };
        let prev_top_frame = (page.child.is_none() && !error_document)
            .then(|| self.doc(page).map(|d| (d.main_frame.origin.clone(), d.nav.is_initial_blank())))
            .flatten();
        let prev_child_frame = (page.child.is_some() && !error_document)
            .then(|| {
                self.doc(page).map(|d| {
                    (
                        d.main_frame.origin.clone(),
                        d.main_frame.name.clone(),
                        d.nav.is_initial_blank(),
                    )
                })
            })
            .flatten();
        let committed = self.commit_document(page, opts, loader_id.clone(), &origin, history, unreachable);
        if let Some(nav) = &nav {
            nav.set_incoming_fetch(None);
        }
        committed?;
        let page_dom = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()).ok_or(JsError::ContextDestroyed)?;
        if let Some(prior) = js_prior_dom {
            if !page_dom.has_opaque_origin() && prior.origin_key() == page_dom.origin_key() {
                page_dom.share_document_domain(&prior);
            }
        }
        if !(200..300).contains(&resource.status) {
            page_dom.add_bfcache_blocking_reason("response-status-not-ok");
        }
        if resource.cache_control_no_store {
            page_dom.add_bfcache_blocking_reason("response-cache-control-no-store");
        }
        if page.child.is_none()
            && self.page(page.page).is_some_and(|p| p.prerender.is_some())
            && resource.accept_ch.is_some()
        {
            page_dom.set_prerender_accept_ch(resource.accept_ch.clone());
        }
        if page_dom.has_inbound_transition() {
            if let Some(realm) = self.doc(page).and_then(|p| p.main_frame.main_realm().cloned()) {
                crate::window::expire_inbound_transition(&realm, &page_dom);
            }
        }
        // HTML "obtain a similar-origin window agent": the first document of a (tuple) origin in the
        // browsing context group decides whether its agent cluster is origin-keyed
        // (`window.originAgentCluster`); a sandboxed document's origin is opaque, and a document with
        // a Document-Isolation-Policy uses its own isolated cluster without altering the group's map.
        if isolation == 0 && origin != "null" && !page_dom.has_opaque_origin() {
            if let Some(host) = self.page(page.page).map(|p| p.frames.clone()) {
                let requested = resource.origin_agent_cluster
                    && crate::window::top_level_origin_keying_secure(&host, page, &resource.url);
                host.record_origin_keying(&origin, requested);
                page_dom.set_origin_keyed(host.origin_keyed(&origin));
                if let Some(key) = host.with_frame(page, |f| crate::frames::agent_cluster_key(&host, f, isolation)) {
                    page_dom.set_window_agent_cluster(host.cluster_group.get(), key);
                }
            }
        }
        // HTML "enforce a response's cross-origin opener policy": a top-level document whose
        // response (or one of its redirects) does not match the policy of the document it
        // replaces joins a new browsing context group: a popup is cut from its opener before the
        // new document runs anything. The document's policy is what the next navigation matches.
        if page.child.is_none() && !error_document {
            if let Some(host) = self.page(page.page).map(|p| p.frames.clone()) {
                let left_group = match resource.coop.last().cloned() {
                    Some(last) => {
                        let switched = host.coop_requires_switch(&resource.coop, coop_initial_blank);
                        let left = host.coop_committed(last.enforced.value, last.origin.clone(), switched);
                        if switched {
                            self.sever_openees(&host);
                            // The new document is in a new browsing context group, so in a new agent cluster:
                            // `bindings.rs` keyed it before the COOP decision, with the old group.
                            host.enter_new_browsing_context_group();
                            if isolation == 0 && origin != "null" && !page_dom.has_opaque_origin() {
                                let requested = resource.origin_agent_cluster
                                    && crate::window::top_level_origin_keying_secure(&host, page, &resource.url);
                                host.record_origin_keying(&origin, requested);
                            }
                            if let Some(key) = host.with_frame(page, |f| crate::frames::agent_cluster_key(&host, f, isolation)) {
                                page_dom.set_window_agent_cluster(host.cluster_group.get(), key);
                            }
                        }
                        let virtual_switch = switched || coop_reports.as_ref().is_some_and(|r| r.virtual_switch);
                        host.coop_note_commit(&last, &page_dom, virtual_switch);
                        left
                    }
                    // A document the loader says nothing of (a local scheme, a cached or embedder
                    // supplied one) has no policy; a popup's initial about:blank keeps its creator's.
                    // A `javascript:` result (no response, no policy of its own) keeps the document
                    // it replaces' state, an opaque-origin document's included: it neither leaves
                    // the group nor loses its policy, only its reporter is the new document.
                    None if self.csp_inherit_next.as_ref().is_some_and(|(k, _)| *k == page) => {
                        let current = host.coop_state_response(&resource.url);
                        host.coop_note_commit(&current, &page_dom, false);
                        false
                    }
                    None if resource.url != "about:blank" => {
                        let left = host.coop_committed(CoopValue::UnsafeNone, origin.clone(), false);
                        host.coop_note_commit(&CoopResponse::default(), &page_dom, false);
                        left
                    }
                    None => false,
                };
                if left_group {
                    // The popup's own copy of its browsing context name.
                    if let Some(p) = self.page_mut(page.page) {
                        p.main_frame.name.clear();
                    }
                    page_dom.set_window_name("");
                    self.sync_root(page.page);
                } else if let Some((old_origin, was_initial_blank)) = prev_top_frame {
                    // HTML "commit a navigation" / "reset the browsing context name":
                    // clear window.name on a cross-origin navigation in a top-level
                    // browsing context without a live opener (not from initial about:blank
                    // and not to about:blank).
                    let has_opener = host.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade).is_some()
                        && !host.popup.borrow().as_ref().is_some_and(|t| t.opener_cleared());
                    if !has_opener
                        && !was_initial_blank
                        && resource.url != "about:blank"
                        && (old_origin == "null" || origin == "null" || old_origin != origin)
                    {
                        host.root.borrow_mut().name.clear();
                        if let Some(p) = self.page_mut(page.page) {
                            p.main_frame.name.clear();
                        }
                        page_dom.set_window_name("");
                        self.sync_root(page.page);
                    }
                }
            }
        }
        if let Some((old_origin, old_name, was_initial_blank)) = prev_child_frame {
            if !was_initial_blank
                && resource.url != "about:blank"
                && (old_origin == "null" || origin == "null" || old_origin != origin)
            {
                let mut name_changed = false;
                if let Some(mut doc) = self.doc_mut(page) {
                    if old_origin != "null" {
                        doc.main_frame.names_by_origin.insert(old_origin, old_name);
                    }
                    if origin != "null" {
                        if let Some(saved) = doc.main_frame.names_by_origin.get(&origin).cloned() {
                            if doc.main_frame.name != saved {
                                doc.main_frame.name = saved;
                                name_changed = true;
                            }
                        }
                    }
                }
                if name_changed {
                    if let Some(p) = self.page(page.page) {
                        p.frames.invalidate_child_name_cache();
                    }
                }
            }
        }
        // URL Fragment Text Directives and HTML "try to scroll to the fragment": a document a
        // navigation committed scrolls to the fragment's text, else its element, once there is
        // one (or restores the entry's persisted scroll position on reload/traversal).
        let has_directive = text_directive.is_some();
        let (manual_scroll, saved_scroll) = if matches!(history, HistoryHandling::Traverse | HistoryHandling::Reload) {
            self.doc(page).map(|d| d.nav.persisted_scroll_for_current()).unwrap_or((false, None))
        } else {
            (false, None)
        };
        if !error_document && !manual_scroll {
            if let Some(pos) = saved_scroll {
                pyro_webapi::highlights::begin_scroll_restoration(&page_dom, pos);
            } else {
                let fragment = pyro_net::Url::parse(&resource.url).ok().and_then(|u| u.fragment().map(str::to_owned));
                let directives = text_directive.take().filter(|(_, allowed)| *allowed).map(|(d, _)| d);
                pyro_webapi::highlights::begin_fragment_scroll(&page_dom, fragment.as_deref(), directives, resource.force_load_at_top);
            }
        }
        // JS Self-Profiling: whether the document may construct a `Profiler` (nothing is started for it before one is).
        page_dom.set_js_profiling(resource.js_profiling && !error_document);
        page_dom.set_prerender_cross_origin_frames(resource.prerender_cross_origin_frames && !error_document);
        if !error_document {
            page_dom.set_document_policy(
                resource.doc_policy.policy.as_deref(),
                resource.doc_policy.report_only.as_deref(),
            );
            if let Some(require_header) = resource.doc_policy.require.as_deref() {
                if let Some(mut p) = self.doc_mut(page) {
                    p.required_document_policy = pyro_webapi::document_policy::merge_required_policy(
                        Some(require_header),
                        p.required_document_policy.as_deref(),
                    );
                }
            }
        }
        // An activation the document did not use stays for a client redirect while it loads.
        if activation == Some(true) && !has_directive {
            if let Some(nav) = &nav {
                nav.directive_gesture.set(Some(true));
            }
        }
        match resource.sent_referrer.take() {
            // What the request's last hop was sent (a redirect chain may have cut it).
            Some(sent) => page_dom.set_sent_referrer(sent, resource.referrer_policy),
            None => page_dom.set_document_referrer(
                opts.referrer.as_deref(),
                policy.unwrap_or_default(),
                resource.referrer_policy,
            ),
        }
        page_dom.set_last_modified(resource.last_modified);
        let http_status = if !error_document
            && (resource.url.starts_with("http://") || resource.url.starts_with("https://"))
        {
            resource.status
        } else {
            0
        };
        page_dom.set_document_status(http_status);
        let dom = page_dom.dom.clone();
        let doc = page_dom.document();
        // A page that bypasses CSP (`Page.setBypassCSP`) records no policy, from a header or a
        // `<meta>`.
        let bypass_csp = self.page(page.page).is_some_and(|p| p.bypass_csp);
        if bypass_csp {
            let _ = dom.borrow_mut().set_csp_bypassed(doc, true);
        }
        // A local-scheme document inherits its policies before its parser starts, so a `<meta>`
        // of its own adds to them ([`Browser::local_scheme_csp`]).
        let inherited = match kept_csp {
            Some(kept) => Some(kept),
            None => self.navigation_csp(page, opts, &resource.url),
        };
        // The embedder policy of the document (HTML § 7.1.4): its response's, or for a local-scheme
        // document (`about:blank`, `srcdoc`, `blob:`, `data:`, a `javascript:` result) its
        // creator's, before its scripts make a request.
        let (embedder_policy, embedder_reporting) = match (&inherited, prior_embedder) {
            (Some(i), _) => (i.embedder_policy, i.embedder_reporting.clone()),
            (None, Some(prior)) => prior,
            (None, None) => (resource.embedder_policy, resource.embedder_reporting.clone()),
        };
        // HTML "obtain an embedder policy": a document that is not a secure context (an HTTPS frame below an
        // HTTP page, a document of an insecure origin) has the default policy whatever its response says.
        let secure = self.page(page.page).map(|p| p.frames.clone()).is_none_or(|host| crate::window::frame_chain_secure(&host, page, &resource.url));
        let (embedder_policy, embedder_reporting) = if secure { (embedder_policy, embedder_reporting) } else { Default::default() };
        page_dom.set_embedder_policy(embedder_policy);
        page_dom.set_embedder_reporting(embedder_reporting);
        // Its Document-Isolation-Policy likewise (`isolation`, decided before the commit): the response's, or
        // the creator's for a local-scheme document. A policy keys the agent cluster with the origin.
        page_dom.set_document_isolation(isolation);
        if isolation != 0 {
            if let Some(host) = self.page(page.page).map(|p| p.frames.clone()) {
                if let Some(key) = host.with_frame(page, |f| crate::frames::agent_cluster_key(&host, f, isolation)) {
                    page_dom.set_window_agent_cluster(host.cluster_group.get(), key);
                }
            }
        }
        // `Page.setBypassCSP` is for CSP only: Chrome keeps enforcing a document's Integrity Policy under it,
        // for its own header and for a local-scheme document's inherited one alike (checked in headless
        // Chrome: a header document and a srcdoc child both still block an unhashed script with
        // bypass on), so the inherited policy is taken below whatever `bypass_csp` and `header_csp` say.
        let inherited_integrity = inherited.as_ref().and_then(|i| i.integrity_policy.clone());
        if let Some(inherited) = inherited.filter(|_| !bypass_csp && resource.header_csp.is_none()) {
            inherited.apply(&page_dom);
        }
        if resource.url.split('#').next().is_some_and(|b| b == "about:srcdoc") && !matches!(history, HistoryHandling::Traverse) {
            if let Some(d) = self.doc(page) {
                d.nav.set_current_local_csp(Some(std::sync::Arc::new(pyro_webapi::csp::InheritedCsp::of(&page_dom))));
                d.nav.set_current_srcdoc_data(Some(String::from_utf8_lossy(&resource.body).into_owned()));
            }
        }
        if resource.url.starts_with("blob:") && !matches!(history, HistoryHandling::Traverse) {
            if let Some(d) = self.doc(page) {
                d.nav.set_current_blob_body(Some((resource.body.clone(), resource.mime.clone())));
            }
        }
        if let Some(d) = self.doc(page) {
            d.nav.set_current_post_body(if !error_document { opts.post.clone() } else { None });
            if !error_document && !matches!(history, HistoryHandling::Traverse) {
                d.nav.set_current_document_state(Some((
                    opts.initiator_origin.clone(),
                    opts.referrer.clone(),
                    opts.referrer_policy,
                )));
            }
        }
        // The document's own `Connection-Allowlist` (a local-scheme document's, inherited just above,
        // stands: its resource carries none).
        if resource.connection_allowlist.is_some() {
            page_dom.set_connection_allowlist(resource.connection_allowlist.clone());
        }
        // Likewise its own `Integrity-Policy` (a local-scheme document's inherited policy stands).
        if resource.integrity_policy.is_some() {
            page_dom.set_integrity_policy(resource.integrity_policy.clone());
        } else if inherited_integrity.is_some() {
            page_dom.set_integrity_policy(inherited_integrity);
        }
        if let Some(csp) = resource.header_csp.as_deref().filter(|_| !bypass_csp) {
            let (enforce, report_only) = csp.split_once('\n').unwrap_or((csp, ""));
            if !enforce.is_empty() {
                let _ = dom.borrow_mut().set_header_csp(doc, true);
            }
            let _ = dom.borrow_mut().set_trusted_types_policies(doc, enforce, report_only);
        }
        // A `sandbox` directive adds its flags to the document's (CSP 3 § 6.3.2.1), before
        // its parser starts (scripts); its opaque origin was decided at commit. (A `javascript:`
        // result: the directive of the document it replaces.)
        if let Some(flags) = csp_sandbox {
            if let Some(mut state) = self.doc_mut(page) {
                let sandbox = &mut state.main_frame.sandbox;
                sandbox.scripts_disabled |= flags.scripts_disabled;
                sandbox.automatic_features_blocked |= flags.automatic_features_blocked;
                sandbox.popups_blocked |= flags.popups_blocked;
                sandbox.navigation_blocked |= flags.navigation_blocked;
                sandbox.top_navigation_blocked |= flags.top_navigation_blocked;
                sandbox.top_navigation_needs_activation |= flags.top_navigation_needs_activation;
                sandbox.document_domain_blocked |= flags.document_domain_blocked;
                sandbox.forms_blocked |= flags.forms_blocked;
                sandbox.propagates_to_popups |= flags.propagates_to_popups;
                sandbox.downloads_blocked |= flags.downloads_blocked;
                sandbox.storage_access_blocked |= flags.storage_access_blocked;
                sandbox.presentation_blocked |= flags.presentation_blocked;
            }
            if flags.automatic_features_blocked {
                page_dom.set_automatic_features_sandboxed(true);
            }
            if flags.forms_blocked {
                page_dom.set_forms_sandboxed(true);
            }
            if flags.storage_access_blocked {
                page_dom.set_storage_access_sandboxed(true);
            }
            if flags.presentation_blocked {
                page_dom.set_presentation_sandboxed(true);
            }
            if flags.scripts_disabled {
                page_dom.set_scripting_disabled(true);
            }
            if flags.popups_blocked {
                page_dom.set_popups_sandboxed(true);
            }
            if flags.navigation_blocked {
                page_dom.set_navigation_sandboxed(true);
            }
            page_dom.set_document_domain_sandboxed(true);
        }
        // CSP Embedded Enforcement: an accepted required policy joins the policies recorded above
        // (the response's own, or those a local-scheme document inherited), before the parser.
        if let Some(policy) = enforce_required {
            crate::csp_embedded::enforce_on_document(self, page, &policy);
        }
        if let Some(refresh) = resource.refresh.as_deref() {
            self.refresh_header(page, refresh);
        }
        if !resource.dictionary_links.is_empty() {
            self.dictionary_headers(page, resource.dictionary_links.clone());
        }
        self.adopt_early_hints(page, &loader_id.0, &page_dom);
        if !resource.link_fetches.is_empty() {
            self.link_headers(page, resource.link_fetches.clone());
        }
        // Speculation rules are fetched for top-level documents only.
        if crate::speculation_rules::SUPPORTED && !resource.speculation_rules.is_empty() && page.child.is_none() {
            self.speculation_header(page, &resource.url, &resource.speculation_rules);
        }
        if resource.content_language.is_some() {
            let _ = dom.borrow_mut().set_content_language(doc, resource.content_language.as_deref());
        }
        // The document's Reporting API endpoints (CSP `report-to`); a document without the header
        // has none, and the previous document's report state goes.
        page_dom.set_reporting_endpoints(resource.reporting_endpoints.as_deref());
        // The COOP navigation reports of this document (to its own endpoints, now known).
        if let Some(reports) = coop_reports {
            for report in reports.to_document {
                pyro_webapi::reporting_store::queue_endpoint_report(&page_dom, report);
            }
        }
        // The document's declared permissions policy (`Permissions-Policy`, and report-only); its
        // inherited one was set when the document was made (`bindings::create`).
        page_dom.set_permissions_policy_headers(resource.permissions_policy.as_deref());
        if let Some(host) = self.page(page.page).map(|p| p.frames.clone()) {
            let dip_secure = secure
                || (isolation != 0
                    && resource.url.starts_with("data:")
                    && page.child.is_some()
                    && host
                        .nav(host.parent_key(page))
                        .is_some_and(|nav| crate::window::frame_chain_secure(&host, host.parent_key(page), &nav.url())));
            let coop_coep_isolated = embedder_policy != pyro_net::EmbedderPolicy::UnsafeNone
                && host.coop_value() == CoopValue::SameOriginPlusCoep;
            host.apply_document_isolation(page, &page_dom, isolation, coop_coep_isolated, secure, dip_secure);
        }
        // `bindings::create` parses every `about:blank` document from the blank markup (html,
        // head, body). A document made from a body at that URL (a `javascript:` URL's string
        // result replacing an about:blank document keeps its URL) must start empty: the parser
        // cannot add its html element to a document that has one, and the string's markup is lost.
        if crate::matches_about_blank(&resource.url) {
            let mut dom = dom.borrow_mut();
            let children: Vec<NodeId> = dom.children(doc).map(|c| c.collect()).unwrap_or_default();
            for child in children {
                let _ = dom.remove_child(doc, child);
            }
        }
        let json_document = pyro_net::is_json_mime(&resource.mime);
        let mut parser = if json_document {
            DocumentParser::new_json(dom.clone(), doc, &resource.mime)
        } else if resource.mime == "text/plain" {
            DocumentParser::new_plaintext(dom.clone(), doc)
        } else if resource.mime == "text/css" || resource.mime == "text/vtt" || pyro_net::is_javascript_mime(&resource.mime) {
            // HTML "page load processing model for text files": shown as text, with the resource's own type.
            DocumentParser::new_text_as(dom.clone(), doc, &resource.mime)
        } else if pyro_dom::parse::is_xml_mime(&resource.mime) {
            DocumentParser::new_xml(dom.clone(), doc, &resource.mime)
        } else {
            DocumentParser::new(dom.clone(), doc, !page_dom.scripting_disabled()).map(|mut parser| {
                parser.enable_template_patches();
                parser
            })
        }
        .map_err(|e| JsError::type_error(format!("{e:?}")))?;
        parser.set_transport_charset(resource.charset.as_deref());
        // HTML encoding sniffing: a child document without a declared encoding
        // inherits its same-origin container document's.
        let mut inherited = None;
        if page.child.is_some() {
            let parent = self.page(page.page).map(|p| p.frames.parent_key(page)).filter(|&k| k != page);
            inherited = parent.and_then(|k| self.doc(k)).and_then(|d| d.main_frame.page_dom.clone()).and_then(|pd| {
                let dom = pd.dom.borrow();
                let data = dom.document_data(pd.document()).ok()?;
                (origin_of(&data.url.to_string()) == origin).then_some(data.charset)
            });
        }
        // Otherwise the locale default: windows-1252 for Chrome's en-US, no UTF-8
        // sniffing (encoding/sniffing.html). file: keeps UTF-8, which Chrome detects there.
        let http = resource.url.starts_with("http://") || resource.url.starts_with("https://");
        // Chrome runs its encoding detector on an unlabelled http(s) document unless a same-origin parent supplies one.
        parser.set_detect_charset(http && inherited.is_none());
        let tld = url::Url::parse(&resource.url).ok().and_then(|u| match u.host() {
            Some(url::Host::Domain(d)) => d.trim_end_matches('.').rsplit('.').next().map(str::to_owned),
            _ => None,
        });
        parser.set_detect_tld(tld.as_deref());
        parser.set_fallback_charset(inherited.or(http.then_some("windows-1252")));
        // An image is shown in an image document (HTML § 7.6.6 "Page load processing model for
        // media"): Chromium's markup, the image at the top left in a frame, centred on a dark
        // background in a window.
        let body = if !resource.mime.trim().is_empty()
            && pyro_dom::picture::supported_image_type(&resource.mime)
            && !json_document
            && !pyro_dom::parse::is_xml_mime(&resource.mime)
        {
            let src = resource.url.replace('&', "&amp;").replace('"', "&quot;");
            let (body, img) = match page.child {
                Some(_) => ("margin: 0px;", "display: block;"),
                None => (
                    "margin: 0px; height: 100%; background-color: rgb(14, 14, 14);",
                    "display: block;-webkit-user-select: none;margin: auto;background-color: hsl(0, 0%, 90%);",
                ),
            };
            // A media document is in standards mode and reports its resource's MIME type.
            let _ = dom.borrow_mut().set_content_type(doc, &resource.mime);
            page_dom.set_image_document_url(Some(&resource.url));
            bytes::Bytes::from(format!("<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width, minimum-scale=0.1\"></head><body style=\"{body}\"><img style=\"{img}\" src=\"{src}\"></body></html>")
                .into_bytes())
        } else if resource.mime.starts_with("video/") || resource.mime.starts_with("audio/") {
            // A video or audio document (HTML § 7.6.6): Chromium's markup, the one media element
            // playing the resource.
            let src = resource.url.replace('&', "&amp;").replace('"', "&quot;");
            let ty = resource.mime.replace('&', "&amp;").replace('"', "&quot;");
            let _ = dom.borrow_mut().set_content_type(doc, &resource.mime);
            bytes::Bytes::from(format!("<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width\"></head><body><video controls autoplay name=\"media\"><source src=\"{src}\" type=\"{ty}\"></video></body></html>")
                .into_bytes())
        } else {
            bytes::Bytes::from(std::sync::Arc::unwrap_or_clone(resource.body))
        };
        let stream_id = self.delivering_stream_id;
        let mut p = self.doc_mut(page).ok_or(JsError::Type("no such page".into()))?;
        p.main_frame.dom = Some(dom.clone());
        p.main_frame.document = Some(doc);
        p.nav.set_document(Some((dom.clone(), doc)));
        if stream_id.is_some() {
            p.nav.set_streaming_pending();
        }
        let stops = p.nav.stop_count();
        let aborts = p.nav.abort_count();
        let parse_loader = loader_id.clone();
        p.load = Some(DocumentLoad {
            stops,
            aborts,
            loader_id,
            url: p.main_frame.base_url.clone(),
            dom,
            parser: Some(parser),
            speculation: Default::default(),
            phase: ParsePhase::Feed(body),
            stream_id,
            pending_chunks: VecDeque::new(),
            stream_eof: stream_id.is_none(),
            blocked: false,
            stylesheet_blocked_script: None,
            prerender_paused_script: None,
            prerender_paused_async: Vec::new(),
            deferred: VecDeque::new(),
            awaiting_module: false,
            parsing_done: false,
            dcl_queued: false,
            dcl_fired: false,
            load_fired: false,
            async_pending: 0,
            inline_module_seq: 0,
        });
        drop(p);
        if let Some(sid) = stream_id {
            self.streaming_docs.insert(sid, page);
        }
        self.scheduler().post(TaskSource::Networking, move |b| {
            if b.current_loader(page).as_ref() == Some(&parse_loader) {
                b.continue_parsing(page);
            }
        });
        Ok(())
    }

    pub(crate) fn load_mut(&mut self, page: FrameKey) -> Option<crate::frames::StateMut<'_, DocumentLoad>> {
        self.doc_mut(page)?.filter_map(|p| p.load.as_mut())
    }

    pub(crate) fn current_loader(&self, page: FrameKey) -> Option<LoaderId> {
        self.doc(page)?.load.as_ref().map(|l| l.loader_id.clone())
    }

    /// Runs the parser until it blocks on a script or finishes.
    pub(crate) fn continue_parsing(&mut self, page: FrameKey) {
        loop {
            if self.document_aborted(page) {
                self.abort_document_load(page);
                return;
            }
            // The parser runs with no borrow of the frame state held: it
            // runs custom element constructors and callbacks (HTML "create
            // an element for a token"), which may reach the frame tree.
            let (mut parser, phase, loader_id) = {
                let Some(mut guard) = self.load_mut(page) else { return };
                let load = &mut *guard;
                if load.blocked || load.parsing_done || matches!(load.phase, ParsePhase::Done | ParsePhase::WaitForData) {
                    return;
                }
                let Some(parser) = load.parser.take() else { return };
                let next = match load.phase {
                    ParsePhase::Finish | ParsePhase::FinishResume => ParsePhase::FinishResume,
                    _ => ParsePhase::Resume,
                };
                (parser, std::mem::replace(&mut load.phase, next), load.loader_id.clone())
            };
            let step = match phase {
                ParsePhase::Feed(body) => parser.feed_bytes(&body),
                ParsePhase::Resume | ParsePhase::FinishResume => parser.resume(),
                ParsePhase::Finish => parser.finish_bytes(),
                ParsePhase::Done | ParsePhase::WaitForData => unreachable!("checked above"),
            };
            match self.load_mut(page) {
                // A constructor may have started another document's load.
                Some(mut load) if load.loader_id == loader_id => load.parser = Some(parser),
                _ => return,
            }
            self.drain_dom_resources(page);
            match step {
                ParseStep::Script(node) => self.parser_reached_script(page, node),
                ParseStep::NeedInput => {
                    let mut load = self.load_mut(page).expect("load");
                    match load.phase {
                        ParsePhase::Resume => {
                            if let Some(next_chunk) = load.pending_chunks.pop_front() {
                                load.phase = ParsePhase::Feed(next_chunk);
                            } else if !load.stream_eof {
                                load.phase = ParsePhase::WaitForData;
                                return;
                            } else {
                                load.phase = ParsePhase::Finish;
                            }
                        }
                        _ => {
                            load.phase = ParsePhase::Done;
                            if let Some(mut p) = load.parser.take() {
                                p.end();
                            }
                            load.parsing_done = true;
                            load.speculation.end_of_parsing();
                            let sid = load.stream_id.take();
                            drop(load);
                            if let Some(sid) = sid {
                                self.streaming_docs.remove(&sid);
                            }
                            if let Some(dom) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
                                dom.set_parser_position(None);
                                pyro_webapi::lifecycle::set_ready_state(&dom, dom.document(), "interactive");
                            }
                            self.run_deferred(page);
                            return;
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn stream_document_chunk(&mut self, id: u64, chunk: bytes::Bytes) {
        let Some(&page) = self.streaming_docs.get(&id) else {
            self.stream_template_chunk(id, chunk);
            return;
        };
        let resume = {
            let Some(mut load) = self.load_mut(page) else {
                self.streaming_docs.remove(&id);
                return;
            };
            if load.stream_id != Some(id) || load.parsing_done {
                return;
            }
            if matches!(load.phase, ParsePhase::WaitForData) {
                load.phase = ParsePhase::Feed(chunk);
                true
            } else {
                load.pending_chunks.push_back(chunk);
                false
            }
        };
        if resume {
            self.continue_parsing(page);
        }
    }

    pub(crate) fn stream_document_eof(&mut self, id: u64, sizes: Option<(u64, u64)>) {
        let Some(page) = self.streaming_docs.remove(&id) else {
            self.stream_template_eof(id);
            return;
        };
        if let Some(nav) = self.doc(page).map(|p| p.nav.clone()) {
            nav.finish_streaming_fetch(sizes);
        }
        let resume = {
            let Some(mut load) = self.load_mut(page) else { return };
            if load.stream_id != Some(id) || load.parsing_done {
                return;
            }
            load.stream_eof = true;
            if matches!(load.phase, ParsePhase::WaitForData) {
                load.phase = if let Some(next) = load.pending_chunks.pop_front() {
                    ParsePhase::Feed(next)
                } else {
                    ParsePhase::Finish
                };
                true
            } else {
                false
            }
        };
        if resume {
            self.continue_parsing(page);
        }
    }

    /// A script end tag, in the document or in markup one of its scripts
    /// wrote: it waits for blocking stylesheets, or is prepared.
    fn parser_reached_script(&mut self, page: FrameKey, node: NodeId) {
        let blocks = self
            .doc(page)
            .and_then(|p| p.main_frame.page_dom.clone())
            .and_then(|p| p.dom.borrow().script_info(node).ok())
            .is_some_and(|s| s.kind == ScriptKind::Classic && (s.src.is_none() || (!s.async_ && !s.defer)));
        // The parser is paused here: the script's ancestors are its open
        // elements, which an expect link's target must not be among.
        if let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
            bindings.set_parser_position(Some(node));
            bindings.update_render_blocking();
        }
        // A blocked script is prepared once the stylesheets load, where the spec
        // prepares at the end tag and only waits to execute. A script in
        // another document now (its element was moved away) is prepared at
        // once, which returns: waiting would prepare it wherever it is later,
        // back in this document if it was moved back.
        let moved_away = || {
            self.doc(page)
                .and_then(|p| p.main_frame.page_dom.clone())
                .is_some_and(|p| p.dom.borrow().node_document(node).ok() != Some(p.document()))
        };
        let css_blocked = self.stylesheets_block_scripts(page);
        let pus_paused = self.prerender_until_script_active(page);
        if blocks && !moved_away() && (css_blocked || pus_paused) {
            // The nonce CSP checks an inline script with is the one it has now.
            let end_tag_nonce =
                self.doc(page).and_then(|p| p.main_frame.page_dom.clone()).map(|b| pyro_webapi::csp::element_nonce(&b, node));
            let mut load = self.load_mut(page).expect("load");
            if load.dom.borrow_mut().add_ref(node).is_ok() {
                let source =
                    load.dom.borrow().script_info(node).ok().filter(|s| s.src.is_none()).map(|s| s.inline_text);
                let nonce = end_tag_nonce.filter(|_| source.is_some());
                let entry = Some((Rc::new(ResourceNode { dom: load.dom.clone(), node }), source, nonce));
                if css_blocked {
                    load.stylesheet_blocked_script = entry;
                } else {
                    load.prerender_paused_script = entry;
                }
                load.blocked = true;
                drop(load);
                // The script's fetch, and the requests after it, overlap the
                // stylesheets' (the script runs when they are done).
                if !self.doc(page).is_some_and(|d| d.main_frame.sandbox.scripts_disabled) {
                    self.speculate_script(page, node);
                    self.speculate_ahead(page);
                    // Overlap deferred main-world realm materialization with the
                    // stylesheet and script fetches now in flight on the I/O thread.
                    if let Some(realm) = self.main_realm(page) {
                        let _ = realm.scope();
                    }
                }
                return;
            }
        }
        self.prepare_script(page, node);
    }

    /// "Prepare the script element" for a parser-inserted script.
    fn prepare_script(&mut self, page: FrameKey, node: NodeId) {
        self.prepare_script_with(page, node, None, None);
    }

    /// [`Browser::prepare_script`] for a script whose inline source text and
    /// cryptographic nonce were taken at its end tag (`source`, `nonce`),
    /// before blocking stylesheets held it.
    fn prepare_script_with(&mut self, page: FrameKey, node: NodeId, source: Option<String>, nonce: Option<String>) {
        self.flush_pending_shadow_adopted(page);
        let Some(load) = self.doc(page).and_then(|p| p.filter_map(|p| p.load.as_ref())) else { return };
        let dom = load.dom.clone();
        let base = load.url.clone();
        drop(load);
        // HTML "script end tag": a microtask checkpoint comes first, so
        // mutation observers are told about the parser's insertions up to
        // this script before it runs (no script is on the stack here, so the
        // queued delivery runs at once).
        if let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
            pyro_webapi::mutation_observer::checkpoint(&bindings);
            // CSP3 §6.3.2: the script's URLs resolve against a `<base>` the policies allow.
            pyro_webapi::csp::resolve_base_uri(&bindings);
        }
        if self.doc(page).is_some_and(|d| d.main_frame.sandbox.scripts_disabled) {
            return;
        }
        // The script's parser document: the document this load parses.
        let parser_document = self.doc(page).and_then(|p| p.main_frame.document);
        let info = {
            let mut d = dom.borrow_mut();
            let Ok(mut info) = d.script_info(node) else { return };
            if let Some(source) = source {
                info.inline_text = source;
            }
            if info.already_started {
                return;
            }
            // Spec order: an element without source text, a disconnected one
            // (the script before it removed it) and a data block return
            // before "already started" is set, and are no longer
            // parser-inserted: a later insertion, or text inserted into the
            // element, prepares it like a script-created element.
            if (info.src.is_none() && info.inline_text.is_empty())
                || !d.is_connected(node).unwrap_or(false)
                || info.kind == ScriptKind::Data
            {
                let _ = d.clear_parser_inserted(node);
                // Prepare step 4: without an `async` attribute it is now
                // force async (`script.async` is true; reinserted, it runs as
                // soon as possible).
                if !info.async_ {
                    let _ = d.set_script_force_async(node, true);
                }
                return;
            }
            let _ = d.mark_script_started(node);
            // Prepare step 15: a script moved into another document before it
            // was prepared (the parser kept inserting into the moved element)
            // does not run there, nor after it is moved back. It stays
            // "already started", so it fires no events either. (A script moved
            // after this point is `execute_classic`'s check.)
            if parser_document.is_some_and(|parser| d.node_document(node).ok() != Some(parser)) {
                return;
            }
            info
        };
        if info.kind == ScriptKind::WebBundle {
            let wb_base = {
                let d = dom.borrow();
                d.node_document(node).ok().and_then(|doc| d.document_base_url(doc).ok().map(str::to_owned))
            };
            self.add_web_bundle(page, &dom, node, &info, wb_base.as_deref().unwrap_or(&base));
            return;
        }
        if info.kind == ScriptKind::SpeculationRules {
            let rules_base = {
                let d = dom.borrow();
                d.node_document(node).ok().and_then(|doc| d.document_base_url(doc).ok().map(str::to_owned))
            };
            // Until speculation rules are supported the script is inert, as in a browser without them.
            if crate::speculation_rules::SUPPORTED {
                self.add_speculation_rules(page, &dom, node, &info, rules_base.as_deref().unwrap_or(&base));
            }
            return;
        }
        if info.kind == ScriptKind::ImportMap {
            // HTML "prepare the script element": an import map with a `src` fires `error` and is never
            // fetched; one without is an inline script to CSP3 ("Should element's inline type behavior be
            // blocked"): without a matching nonce, hash or 'unsafe-inline' it is not registered.
            if info.src.is_some() {
                self.external_import_map_error(page, &dom, node);
                return;
            }
            if !self.inline_script_allowed(page, &info, nonce.as_deref()) {
                return;
            }
            let map_base = {
                let d = dom.borrow();
                d.node_document(node).ok().and_then(|doc| d.document_base_url(doc).ok().map(str::to_owned))
            };
            self.add_import_map(page, &info, map_base.as_deref().unwrap_or(&base));
            return;
        }
        if dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let element = Rc::new(ResourceNode { dom, node });
        let ty = match info.kind {
            ScriptKind::Classic if !info.nomodule => ScriptType::Classic,
            ScriptKind::Module => ScriptType::Module,
            // nomodule classic.
            _ => return,
        };
        let src_url = match info.src.as_deref() {
            Some(s) => {
                // `<base href>` aware; the inline-script URL stays `base`. HTML prepare step 31.3: a `src` that is
                // the empty string is no URL at all (it would resolve to the document's own): `error` in a
                // task, nothing fetched and no inline text run (as `prepare_inserted_script`'s path).
                let empty = s.is_empty();
                let resolved = if empty {
                    None
                } else {
                    let dom = element.dom.borrow();
                    resolve_url(node_base_str(&dom, node).unwrap_or(&base), s)
                        .filter(|u| !url::Url::parse(u).is_ok_and(|p| pyro_net::is_potentially_dangling_markup(s, &p)))
                };
                match resolved {
                    Some(u) => Some(u),
                    None => {
                        // HTML prepare steps 31.3 and 31.4: an empty source (an
                        // SVG script's, above) or a URL that does not parse gets
                        // `error` in a task (no insertion point then).
                        let loader_id = self.frame_loader(page);
                        self.scheduler().post(TaskSource::DomManipulation, move |b| {
                            if b.frame_loader(page) == loader_id {
                                // A script moved to another document since it was prepared gets no event
                                // (HTML "execute the script element" step 2; it used to be the fetch of
                                // the document that found it moved): WPT moving-between-documents/*empty-src*.
                                if empty && b.script_moved(page, &element) {
                                    return;
                                }
                                b.script_loaded(page, &element, false);
                            }
                        });
                        return;
                    }
                }
            }
            None => None,
        };
        // CSP: an inline script runs only if `script-src-elem` allows it (its nonce, a hash of
        // its text, 'unsafe-inline'); a blocked one is skipped, with no event.
        if src_url.is_none()
            && (!self.inline_script_allowed(page, &info, nonce.as_deref())
                || !pyro_webapi::signature_sri::inline_script_allowed(
                    info.signature.as_deref(),
                    info.integrity.as_deref(),
                    &info.inline_text,
                ))
        {
            return;
        }
        if src_url.is_some() || ty == ScriptType::Module {
            // A parser-blocking script is implicitly render-blocking; inline module scripts with
            // `blocking="render"` are explicitly render-blocking until their module graph executes.
            self.block_rendering_on_script(page, node, src_url.is_some() && ty == ScriptType::Classic && !info.async_ && !info.defer);
        }
        match (ty, src_url) {
            (ScriptType::Classic, None) => {
                self.note_inline_script_nonce(page, node, nonce.as_deref());
                let script_base = node_base_url(&element.dom.borrow(), node).unwrap_or_else(|| base.clone());
                self.execute_at_insertion_point(page, &info.inline_text, &script_base, info.start_line, &element)
            }
            (ScriptType::Classic, Some(url)) if info.async_ => {
                self.fetch_async(page, ty, url, element, ScriptFetch::of(&info))
            }
            (ScriptType::Classic, Some(url)) if info.defer => {
                self.fetch_deferred(page, ty, url, element, ScriptFetch::of(&info))
            }
            (ScriptType::Classic, Some(url)) => {
                // Parser-blocking: pause until fetched and executed.
                let loader_id = self.current_loader(page);
                if let Some(mut l) = self.load_mut(page) {
                    l.blocked = true;
                }
                let u = url.clone();
                let opts = ScriptFetch { parser_priority: true, ..ScriptFetch::of(&info) };
                self.fetch_script(page, url, ResourceKind::Script, opts, move |b, res| {
                    if b.current_loader(page) != loader_id {
                        return;
                    }
                    if let Some(mut l) = b.load_mut(page) {
                        l.blocked = false;
                    }
                    // "Execute the script element" fires `load`/`error` while
                    // the parser's insertion point is still defined: their
                    // handlers' `document.write`s go in at the script.
                    match res {
                        _ if b.script_moved(page, &element) => {}
                        Ok(text) => b.at_insertion_point(page, |b| {
                            b.execute_classic(page, &text, &u, 1, &element);
                            b.script_loaded(page, &element, true);
                        }),
                        Err(e) => {
                            b.report_load_error(page, &e);
                            b.at_insertion_point(page, |b| b.script_loaded(page, &element, false));
                        }
                    }
                    b.continue_parsing(page);
                });
                self.speculate_ahead(page);
            }
            (ScriptType::Module, Some(url)) if info.async_ => {
                self.fetch_async(page, ty, url, element, ScriptFetch::of(&info))
            }
            (ScriptType::Module, Some(url)) => self.fetch_deferred(page, ty, url, element, ScriptFetch::of(&info)),
            (ScriptType::Module, None) => {
                // The script's base URL is the document base URL when it is
                // prepared (a `<base>` before it counts).
                let mut script_base = node_base_url(&element.dom.borrow(), node).unwrap_or_else(|| base.clone());
                if info.crossorigin.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("use-credentials")) {
                    script_base = format!(
                        "{}#pyro-inline-script-{}",
                        script_base.split('#').next().unwrap_or(&script_base),
                        node.index()
                    );
                }
                let seq = {
                    let mut l = self.load_mut(page).expect("load");
                    l.inline_module_seq += 1;
                    l.inline_module_seq
                };
                let url = self.inline_module_identity(page, &script_base, &seq.to_string());
                let text = at_start_line(&info.inline_text, info.start_line);
                if info.async_ {
                    self.execute_module(page, &text, &url, false, Some(element), false);
                } else {
                    // HTML "prepare the script element": a parser-inserted inline module script
                    // resolves its static import specifiers when prepared (before any subsequent
                    // `<script type="importmap">`). Flush any buffered import maps first, then
                    // record URL-like specifiers if no import map was registered yet.
                    self.flush_pending_import_maps(page);
                    if let Some(realm) = self.main_realm(page) {
                        if let Ok(scope) = realm.scope() {
                            if !scope.has_import_map() {
                                record_inline_module_static_imports(&scope, &info.inline_text, &script_base);
                            }
                        }
                    }
                    let ps = PendingScript { element, ty, url, source: Some(Ok(text)), external: false };
                    self.load_mut(page).expect("load").deferred.push_back(Rc::new(RefCell::new(ps)));
                }
            }
        }
    }

    /// A script element's fetch. A module script fetched as an import is
    /// (no integrity, referrer policy or credentials of its own, a CORS
    /// request without credentials across origins) shares the document's
    /// module fetches ([`Browser::fetch_imported_module`]): concurrent loads of
    /// a URL are one fetch, as HTML's module map joins them, and a failure is
    /// not kept. Anything else is a fetch of its own.
    fn fetch_element_script(
        &mut self,
        page: FrameKey,
        url: String,
        kind: ResourceKind,
        opts: ScriptFetch,
        done: impl FnOnce(&mut Browser, Result<String, String>) + 'static,
    ) {
        let shared = kind == ResourceKind::ModuleScript
            && opts.integrity.is_none()
            && opts.referrer_policy.is_none()
            && opts.credentials.is_none()
            && opts.module.is_none_or(|ty| ty == ModuleType::JavaScript);
        if shared {
            // HTML / CSP3: if `<link rel="modulepreload">` already fetched this URL into the
            // document's module map, `<script type="module" src="...">` reuses that entry without
            // starting a new fetch or running a second `script-src` check (which would fail
            // `'strict-dynamic'` on a parser-inserted `<script>`).
            let already_preloaded = self.doc(page).is_some_and(|d| d.preloads.has_module(&url, ModuleType::JavaScript));
            let guard = if already_preloaded {
                None
            } else {
                // CSP: the element's own check (its nonce and parser metadata, violations at the
                // element) before it joins the document's module fetches, which then attach its
                // guard instead of checking the request again.
                match self.script_csp_check(page, &url, None, opts.element, opts.parser_inserted, None, None) {
                    Ok(guard) => guard,
                    Err(error) => {
                        self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                        return;
                    }
                }
            };
            let options = self.script_fetch_options(page, &opts);
            self.note_script_fetch_options(page, &url, options);
            let shared_opts = ScriptFetch {
                csp_checked: guard,
                element: opts.element,
                crossorigin: opts.crossorigin,
                ..ScriptFetch::default()
            };
            self.fetch_imported_module(page, url, shared_opts, Box::new(done));
        } else {
            self.fetch_script(page, url, kind, opts, done);
        }
    }

    /// The nonce an import of `page` is checked with (CSP): its referring script's (`options`,
    /// registered under `referrer` when `registered`), else, for a referrer that is the
    /// document's URL or base URL with no options of its own (an inline script's or a string
    /// compilation's `import()`), the nonce of the document's inline scripts. `None`: none.
    pub(crate) fn import_nonce(
        &self,
        page: FrameKey,
        referrer: Option<&str>,
        registered: bool,
        options: &crate::preload::ModuleFetchOptions,
    ) -> Option<String> {
        let referrer = referrer?;
        if registered {
            return options.nonce.clone();
        }
        let doc = self.doc(page)?;
        let document = doc.main_frame.url == referrer || doc.main_frame.base_url == referrer;
        if !document {
            return None;
        }
        doc.preloads.inline_nonce().map(str::to_owned)
    }

    /// An inline script of `page` runs (a classic one with no `src`, or an inline module): its
    /// element's nonce, read from it now, becomes the document's inline nonce
    /// ([`crate::preload::InlineNonce`]) for the `import()`s that name the document. `taken`:
    /// its nonce taken at its end tag, else read now.
    pub(crate) fn note_inline_script_nonce(&mut self, page: FrameKey, node: NodeId, taken: Option<&str>) {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return };
        let nonce = taken.map_or_else(|| pyro_webapi::csp::element_nonce(&bindings, node), str::to_owned);
        if let Some(mut doc) = self.doc_mut(page) {
            doc.preloads.note_inline_nonce(&nonce);
        }
    }

    /// The options a script element's fetch hands its imports (its nonce read from it now).
    fn script_fetch_options(&self, page: FrameKey, opts: &ScriptFetch) -> crate::preload::ModuleFetchOptions {
        let bindings = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        opts.module_options(bindings.as_deref())
    }

    /// A script element's fetch of `url` passed CSP: what the script hands the modules it imports (HTML
    /// "descendant script fetch options"), for both kinds: a classic script's `import()` too,
    /// whether it blocks the parser, is async, deferred or written by `document.write`.
    fn note_script_fetch_options(&mut self, page: FrameKey, url: &str, options: crate::preload::ModuleFetchOptions) {
        if let Some(mut doc) = self.doc_mut(page) {
            doc.preloads.set_module_options(url.to_owned(), options);
        }
    }

    /// CSP's pre-request check of a script request of `page` (`module`: a module's type, which
    /// picks the destination; `None`: a classic script). With `element` the request is that
    /// element's: its nonce is read from it and its violations fire at it. Without one, an
    /// import carries the nonce its referring script passed down (`descendant_nonce`); else it
    /// is unattributed and no nonce-source matches it. `Ok`: the guard for the redirects
    /// (`None`: no policy); `Err`: blocked, the network error to report.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn script_csp_check(
        &self,
        page: FrameKey,
        url: &str,
        module: Option<ModuleType>,
        element: Option<NodeId>,
        parser_inserted: bool,
        descendant_nonce: Option<&str>,
        integrity: Option<&str>,
    ) -> Result<Option<std::sync::Arc<pyro_net::csp::RequestCsp>>, String> {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return Ok(None) };
        let Ok(parsed) = url::Url::parse(url) else { return Ok(None) };
        let dest = module.map_or(pyro_net::csp::RequestDest::Script, pyro_webapi::csp::module_dest);
        let mut check = pyro_net::csp::CspRequest::new(parsed, dest);
        match (element, descendant_nonce) {
            (Some(el), _) => {
                check.initiator = pyro_webapi::csp::element_initiator(&bindings, el, parser_inserted);
                check.raw_url = bindings.dom.borrow().get_attribute(el, "src").ok().flatten().map(str::to_owned);
            }
            (None, Some(nonce)) => check.initiator = pyro_net::csp::ScriptInitiator::Descendant { nonce: nonce.to_owned() },
            (None, None) => {}
        }
        check.integrity = integrity.unwrap_or_default().to_owned();
        pyro_webapi::csp::check_request(&bindings, check, element)
            .map_err(|_| format!("{} {url}", pyro_webapi::csp::BLOCKED_BY_CSP))
    }

    /// Fetches `url` and decodes it as text (non-2xx statuses are errors),
    /// honouring a script's `crossorigin` (CORS mode) and `integrity` (a
    /// mismatch is an error).
    pub(crate) fn fetch_script(
        &mut self,
        page: FrameKey,
        url: String,
        kind: ResourceKind,
        opts: ScriptFetch,
        done: impl FnOnce(&mut Browser, Result<String, String>) + 'static,
    ) {
        // A script element's options, registered once its request passes CSP (a blocked one must
        // not clear another element's nonce for the same URL).
        let element_options = opts.element.is_some().then(|| self.script_fetch_options(page, &opts));
        let Some(loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| done(b, Err("no resource loader".into())));
            return;
        };
        let frame_id = self.doc(page).map(|p| p.main_frame.id.0.clone());
        // Subresources carry the document's loader id (CDP Network.* routing).
        let loader_id = self.doc(page).map(|p| p.main_frame.loader_id.0.clone());
        let ScriptFetch {
            integrity,
            has_integrity_attr,
            crossorigin,
            module,
            referrer_policy,
            credentials,
            parser_priority,
            charset,
            referrer,
            element,
            parser_inserted,
            descendant_nonce,
            csp_checked,
            integrity_policy_checked,
            initiator_url,
        } = opts;
        let integrity = integrity.or_else(|| {
            (kind == ResourceKind::ModuleScript && !has_integrity_attr)
                .then(|| self.doc(page).and_then(|p| p.preloads.import_map_integrity(&url)))
                .flatten()
        });
        let referrer = referrer.or_else(|| self.doc(page).map(|p| p.main_frame.url.clone()));
        // A module response's `Referrer-Policy` is its imports' (by its request URL).
        let module_key = (kind == ResourceKind::ModuleScript).then(|| url.clone());
        // HTML "fetch a classic script": without a charset in the response, the
        // element's `charset` encoding, else the document's encoding. A UTF-16
        // document leaves UTF-8 instead, as Chrome (a script without a byte order
        // mark is not UTF-16; WPT the-input-byte-stream-003/-004 load testharness.js
        // into a UTF-16 page).
        let document_charset = (kind == ResourceKind::Script)
            .then(|| self.doc(page).and_then(|p| p.main_frame.page_dom.clone()))
            .flatten()
            .and_then(|pd| {
                let dom = pd.dom.borrow();
                let charset = dom.document_data(pd.document()).ok().map(|d| d.charset);
                charset
            })
            // The document's encoding is a canonical name.
            .filter(|c| !c.eq_ignore_ascii_case("UTF-16LE") && !c.eq_ignore_ascii_case("UTF-16BE"));
        let charset = charset.filter(|_| kind == ResourceKind::Script);
        let module = (kind == ResourceKind::ModuleScript).then(|| module.unwrap_or(ModuleType::JavaScript));
        let cors = kind == ResourceKind::ModuleScript || crossorigin.is_some();
        // CSP: the pre-request check of the script's request (`script-src-elem`; a JSON module:
        // connect-src, a CSS one: style-src-elem), its violations at the element (else the
        // document). Blocked, it fails as a network error. The guard checks its redirects. A
        // request its initiator checked already carries that guard.
        let page_dom = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        let csp_integrity = if kind == ResourceKind::ModuleScript {
            let mod_ty = module.unwrap_or(ModuleType::JavaScript);
            let mismatch = self.doc(page).is_some_and(|d| {
                d.preloads.has_module(&url, mod_ty)
                    && d.preloads
                        .module_integrity(&url, mod_ty)
                        .is_some_and(|pre| pre.as_deref() != integrity.as_deref())
            });
            if mismatch { None } else { integrity.as_deref() }
        } else {
            integrity.as_deref()
        };
        let csp_guard = match csp_checked {
            Some(guard) => Some(guard),
            None => match self.script_csp_check(
                page,
                &url,
                module,
                element,
                parser_inserted,
                descendant_nonce.as_deref(),
                csp_integrity,
            ) {
                Ok(guard) => guard,
                Err(error) => {
                    self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                    return;
                }
            },
        };
        // Integrity Policy (`Integrity-Policy` header of the document): a script request with no valid
        // hash, or in `no-cors` mode, is a network error under the enforced header (reported under
        // both). Decided here, natively, from the document's own policy container.
        // JSON and CSS modules have the destinations `json` and `style`, which the policy does not block
        // (Chrome loads both under an enforced `blocked-destinations=(script)` with no report).
        let script_destination = !matches!(module, Some(ModuleType::Json | ModuleType::Css));
        let style_destination = module == Some(ModuleType::Css);
        if let Some(bindings) = page_dom.as_ref().filter(|_| !integrity_policy_checked && (script_destination || style_destination)) {
            let metadata = integrity.as_deref().unwrap_or_default();
            let blocked = if style_destination {
                pyro_webapi::integrity_policy::blocks_style(bindings, &url, metadata, cors)
            } else {
                pyro_webapi::integrity_policy::blocks_script(bindings, &url, metadata, cors)
            };
            if blocked {
                let error = format!(
                    "Integrity Policy: the script '{url}' has no valid integrity metadata (or is not a CORS request) and was blocked."
                );
                self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                return;
            }
        }
        if let Some(options) = element_options {
            self.note_script_fetch_options(page, &url, options);
        }
        let initiator = Some(pyro_webapi::resource_timing::Initiator::Script);
        let script_initiator_url = initiator_url.or_else(|| {
            element.and_then(|n| page_dom.as_ref().and_then(|d| d.dom.borrow().resource_initiator(n).map(str::to_owned)))
        });
        let request_url = url.clone();
        let render_blocking = element.zip(page_dom.as_ref()).is_some_and(|(node, bindings)| {
            let dom = bindings.dom.borrow();
            if !crate::stylesheets::is_in_head(&dom, node) {
                return false;
            }
            let explicit = dom
                .get_attribute(node, "blocking")
                .ok()
                .flatten()
                .is_some_and(|v| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("render")));
            let implicit = parser_inserted
                && kind == ResourceKind::Script
                && !dom.has_attribute(node, "async").unwrap_or(false)
                && !dom.has_attribute(node, "defer").unwrap_or(false);
            explicit || implicit
        });
        let req = FetchRequest {
            csp: csp_guard.clone(),
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority,
            render_blocking,
            post: None,
            url,
            kind,
            page: page.page,
            referrer,
            referrer_policy,
            frame_id,
            loader_id,
            crossorigin,
            credentials,
            initiator,
            initiator_url: script_initiator_url,
            module,
            part: None,
            accept_signature: integrity.as_deref().and_then(pyro_webapi::signature_sri::accept_signature_for),
            ch_width: None,
            integrity: integrity.clone(),
        };
        let cancel = self.fetch_document_resource(
            page,
            &loader,
            req,
            Box::new(move |b, res| {
                if let Some(bindings) = &page_dom {
                    pyro_webapi::csp::report_guard(bindings, csp_guard.as_ref(), element);
                }
                if let (Some(key), Ok(r)) = (module_key, &res) {
                    if let (Some(policy), Some(mut doc)) = (r.referrer_policy, b.doc_mut(page)) {
                        doc.preloads.note_module_referrer_policy(key, policy);
                    }
                }
                let res = match res {
                    Ok(r) if (200..300).contains(&r.status) => {
                        // (Without `integrity` too: the response's own `Unencoded-Digest` and signatures.)
                        let origin = b.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_default();
                        let blocked = integrity_error(&r, integrity.as_deref(), cors, &origin)
                            .or_else(|| {
                                module.and_then(|ty| pyro_webapi::module_script::mime_error(ty, &r.mime, &r.url))
                            })
                            .or_else(|| {
                                // Fetch: a classic script is blocked by nosniff
                                // or an audio/image/video/CSV MIME type.
                                (kind == ResourceKind::Script && pyro_net::script_response_blocked(&r.mime, r.nosniff))
                                    .then(|| {
                                        format!(
                                            "Refused to execute script from '{}': MIME type ('{}') is not executable",
                                            r.url, r.mime
                                        )
                                    })
                            });
                        // CSP Integrity: a script that passed its checks is reported with its hash to the
                        // policies asking for it (an opaque response has none to give).
                        if blocked.is_none() {
                            if let Some(bindings) = &page_dom {
                                if let Some(list) = pyro_webapi::csp::policy_list(bindings) {
                                    let origin = b.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_default();
                                    let data = (!is_opaque(&r, cors, &origin)).then_some(&r.body[..]);
                                    pyro_webapi::csp_report::report_script_hashes(bindings, &list, &request_url, data);
                                }
                            }
                        }
                        match blocked {
                            Some(e) => Err(e),
                            // A module script is UTF-8 whatever its charset
                            // says (HTML "fetch a single module script").
                            None if module.is_some() => {
                                if let Some(mut doc) = b.doc_mut(page) {
                                    doc.preloads.note_script_response(&request_url, &r.url);
                                }
                                pyro_webapi::module_script::decode_module_source(
                                    module.unwrap(),
                                    &r.mime,
                                    &r.body,
                                    &r.url,
                                )
                            }
                            None => {
                                // HTML "fetch a classic script": a response that is not CORS-same-origin
                                // makes the script's errors muted. The URL's latest fetch decides, so a
                                // later CORS (`crossorigin`) fetch of a URL fetched no-cors before is
                                // not muted.
                                if let Some(state) = b.doc(page) {
                                    if let Some(bindings) = &state.main_frame.page_dom {
                                        let muted = is_opaque(&r, cors, &state.main_frame.origin);
                                        bindings.set_script_errors_muted(&r.url, muted);
                                        bindings.set_script_errors_muted(&request_url, muted);
                                    }
                                }
                                // The script's base URL is its response's: where a redirect led.
                                if let Some(mut doc) = b.doc_mut(page) {
                                    doc.preloads.note_script_response(&request_url, &r.url);
                                }
                                Ok(pyro_net::decode_text_first(
                                    &r.body,
                                    &[r.charset.as_deref(), charset.as_deref(), document_charset],
                                )
                                .into_owned())
                            }
                        }
                    }
                    Ok(r) => Err(format!("HTTP {} for {}", r.status, r.url)),
                    Err(e) => Err(e),
                };
                done(b, res)
            }),
        );
        if let Some(cancel) = cancel {
            cancel.disarm();
        }
    }

    /// CSP for an inline `<script>` of `page` (`script-src-elem`: its nonce, a hash of its
    /// text, 'unsafe-inline'): whether it may run. Violations at the element.
    /// `nonce`: the element's nonce taken earlier (at its end tag, [`Browser::prepare_script_with`]);
    /// `None`: read from the element now.
    fn inline_script_allowed(&self, page: FrameKey, info: &pyro_dom::script::ScriptInfo, nonce: Option<&str>) -> bool {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return true };
        let kind = pyro_webapi::csp::InlineKind::Script;
        let nonce = nonce.map_or_else(|| pyro_webapi::csp::element_nonce(&bindings, info.node), str::to_owned);
        // A parser-created inline script is located at its start tag's end (no script runs then).
        let location = if info.parser_inserted { pyro_webapi::csp::parser_location(&bindings, info.node) } else { None };
        let list = pyro_webapi::csp::policy_list(&bindings);
        pyro_webapi::csp::inline_allowed_in_at(&bindings, list.as_deref(), kind, &nonce, &info.inline_text, Some(info.node), location.as_ref())
    }

    /// [`Browser::inline_script_allowed`] for an inline script the parser did not insert
    /// (`pyro_webapi::csp::inserted_script_allowed`: `'strict-dynamic'` trusts it).
    fn inserted_inline_script_allowed(&self, page: FrameKey, info: &pyro_dom::script::ScriptInfo) -> bool {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return true };
        let nonce = pyro_webapi::csp::element_nonce(&bindings, info.node);
        pyro_webapi::csp::inserted_script_allowed(&bindings, &nonce, &info.inline_text, info.node)
    }

    fn fetch_deferred(
        &mut self,
        page: FrameKey,
        ty: ScriptType,
        url: String,
        element: Rc<ResourceNode>,
        opts: ScriptFetch,
    ) {
        let ps = Rc::new(RefCell::new(PendingScript { element, ty, url: url.clone(), source: None, external: true }));
        self.load_mut(page).expect("load").deferred.push_back(ps.clone());
        let kind = if ty == ScriptType::Module { ResourceKind::ModuleScript } else { ResourceKind::Script };
        let loader_id = self.current_loader(page);
        self.fetch_element_script(page, url, kind, opts, move |b, res| {
            if b.current_loader(page) != loader_id {
                return;
            }
            ps.borrow_mut().source = Some(res);
            b.run_deferred(page);
        });
    }

    /// Fetches a script of the "set of scripts that will execute as soon as
    /// possible" (parser-inserted `async`, or script-inserted external) and
    /// runs it when it arrives. While it is in flight it delays the `load`
    /// event of a document that is still loading; a document without a
    /// `DocumentLoad` (about:blank, a written document) has no such gate.
    fn fetch_async(
        &mut self,
        page: FrameKey,
        ty: ScriptType,
        url: String,
        element: Rc<ResourceNode>,
        opts: ScriptFetch,
    ) {
        let loader_id = self.frame_loader(page);
        if loader_id.is_none() {
            return;
        }
        let counted = match self.load_mut(page) {
            Some(mut l) => {
                l.async_pending += 1;
                true
            }
            None => false,
        };
        let kind = if ty == ScriptType::Module { ResourceKind::ModuleScript } else { ResourceKind::Script };
        let u = url.clone();
        self.fetch_element_script(page, url, kind, opts, move |b, res| {
            if b.frame_loader(page) != loader_id {
                return;
            }
            let run = move |b: &mut Browser| {
                if b.frame_loader(page) != loader_id {
                    return;
                }
                match res {
                    _ if b.script_moved(page, &element) => {}
                    Ok(text) if ty == ScriptType::Classic => {
                        b.execute_external(page, &text, &u, &element);
                        b.script_loaded(page, &element, true);
                    }
                    Ok(text) => {
                        b.execute_module(page, &text, &u, false, Some(element), true);
                    }
                    Err(e) => {
                        b.report_load_error(page, &e);
                        b.script_loaded(page, &element, false);
                    }
                }
                // The script or its `load`/`error` handler may have replaced the
                // document: its load is not the one counted.
                if b.frame_loader(page) != loader_id {
                    return;
                }
                if counted {
                    if let Some(mut l) = b.load_mut(page) {
                        l.async_pending -= 1;
                    }
                }
                b.maybe_fire_load(page);
            };
            if b.prerender_until_script_active(page) {
                if let Some(mut l) = b.load_mut(page) {
                    l.prerender_paused_async.push(Box::new(run));
                    return;
                }
            }
            run(b);
        });
    }

    /// Fetches a script of the document's in-order list ([`InOrderScripts`])
    /// and runs the ready scripts at the front of the list when it arrives.
    fn fetch_in_order(
        &mut self,
        page: FrameKey,
        ty: ScriptType,
        url: String,
        element: Rc<ResourceNode>,
        opts: ScriptFetch,
    ) {
        let Some(loader_id) = self.frame_loader(page) else { return };
        let counted = match self.load_mut(page) {
            Some(mut l) => {
                l.async_pending += 1;
                true
            }
            None => false,
        };
        let ps = Rc::new(RefCell::new(PendingScript { element, ty, url: url.clone(), source: None, external: true }));
        {
            let Some(mut doc) = self.doc_mut(page) else { return };
            let in_order = &mut doc.in_order_scripts;
            if in_order.loader.as_ref() != Some(&loader_id) {
                in_order.loader = Some(loader_id.clone());
                in_order.list.clear();
            }
            in_order.list.push_back((ps.clone(), counted));
        }
        let kind = if ty == ScriptType::Module { ResourceKind::ModuleScript } else { ResourceKind::Script };
        self.fetch_script(page, url, kind, opts, move |b, res| {
            if b.frame_loader(page).as_ref() != Some(&loader_id) {
                return;
            }
            ps.borrow_mut().source = Some(res);
            b.run_in_order(page);
        });
    }

    /// Runs the scripts at the front of the in-order list while they are
    /// fetched, in list order, then checks for the document's `load`.
    fn run_in_order(&mut self, page: FrameKey) {
        loop {
            let next = {
                let Some(mut doc) = self.doc_mut(page) else { return };
                let loader = doc.main_frame.loader_id.clone();
                let in_order = &mut doc.in_order_scripts;
                if in_order.loader.as_ref() != Some(&loader) {
                    return;
                }
                if in_order.list.front().is_none_or(|(ps, _)| ps.borrow().source.is_none()) {
                    break;
                }
                in_order.list.pop_front()
            };
            let Some((ps, counted)) = next else { break };
            let (ty, url, element, source) = {
                let mut p = ps.borrow_mut();
                (p.ty, p.url.clone(), p.element.clone(), p.source.take())
            };
            let Some(source) = source else { continue };
            let loader_id = self.frame_loader(page);
            match source {
                _ if self.script_moved(page, &element) => {}
                Ok(text) if ty == ScriptType::Classic => {
                    self.execute_external(page, &text, &url, &element);
                    self.script_loaded(page, &element, true);
                }
                Ok(text) => {
                    self.execute_module(page, &text, &url, false, Some(element), true);
                }
                Err(e) => {
                    self.report_load_error(page, &e);
                    self.script_loaded(page, &element, false);
                }
            }
            // The script or its `load`/`error` handler may have replaced the
            // document: the rest of the list went with it.
            if self.frame_loader(page) != loader_id {
                return;
            }
            if counted {
                if let Some(mut l) = self.load_mut(page) {
                    l.async_pending -= 1;
                }
            }
        }
        self.maybe_fire_load(page);
    }

    /// The loader of the document `page` shows (`None` without a document).
    fn frame_loader(&self, page: FrameKey) -> Option<LoaderId> {
        self.doc(page).map(|p| p.main_frame.loader_id.clone())
    }

    /// `load` (`ok`) or `error` on a script element, after it executed or its
    /// fetch failed. Dispatched in the loader's task, as the spec's "execute
    /// the script element" does.
    fn script_loaded(&self, page: FrameKey, element: &ResourceNode, ok: bool) {
        if let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
            bindings.unblock_rendering(element.node);
            pyro_webapi::lifecycle::resource_loaded(&bindings, element.node, ok);
        }
    }

    /// HTML "prepare the script element": a `<script type=importmap src>` queues an element task that
    /// fires `error` at it, and nothing is fetched or registered (external import maps are not supported).
    fn external_import_map_error(&mut self, page: FrameKey, dom: &DomRef, node: NodeId) {
        if dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let element = Rc::new(ResourceNode { dom: dom.clone(), node });
        let loader_id = self.frame_loader(page);
        self.scheduler().post(TaskSource::DomManipulation, move |b| {
            if b.frame_loader(page) == loader_id && !b.script_moved(page, &element) {
                b.script_loaded(page, &element, false);
            }
        });
    }

    /// HTML "execute the script element" step 2: a script whose node document
    /// is no longer its preparation-time document (the document of the frame
    /// that prepared it, `page`) was moved to another document since it was
    /// prepared. It returns before anything else: the script does not run,
    /// its fetch or parse error is not reported, and it gets neither `load`
    /// nor `error`. Checked where a prepared script's fetch completes, before
    /// executing it; rendering stops waiting for it.
    fn script_moved(&self, page: FrameKey, element: &ResourceNode) -> bool {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return false };
        let moved = bindings.dom.borrow().node_document(element.node).ok() != Some(bindings.document());
        if moved {
            bindings.unblock_rendering(element.node);
        }
        moved
    }

    /// HTML "block rendering" on a script whose fetch starts, if it is
    /// potentially render-blocking: `implicit`ly (a parser-blocking script)
    /// or through `blocking=render`. `script_loaded` unblocks it.
    fn block_rendering_on_script(&self, page: FrameKey, node: NodeId, implicit: bool) {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return };
        let explicit = bindings
            .dom
            .borrow()
            .get_attribute(node, "blocking")
            .ok()
            .flatten()
            .is_some_and(|v| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("render")));
        if implicit {
            bindings.block_rendering(node, pyro_webapi::RenderBlocker::Implicit);
        } else if explicit {
            bindings.block_rendering(node, pyro_webapi::RenderBlocker::Explicit);
        }
    }

    /// "Prepare the script element" for a script the parser did not insert:
    /// a connected `<script>` inserted by script (or moved, or cloned), or
    /// one whose `src` was set while connected. The DOM reports these as
    /// `ResourceKind::Script` resource events; parser-inserted scripts are
    /// driven by `ParseStep::Script` instead and never arrive here (one whose
    /// `src` changes after it was prepared is "already started").
    pub(crate) fn script_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        if state.main_frame.sandbox.scripts_disabled {
            return;
        }
        let base = state.main_frame.base_url.clone();
        drop(state);
        let dom = bindings.dom.clone();
        // Prepared at its insertion (`prepare_inserted_script`): start it as
        // prepared, unless it was moved to another document since (it would
        // not run there; HTML "execute the script element" step 2).
        let prepared = dom.borrow_mut().take_prepared_script(node);
        let info = if let Some((info, document)) = prepared {
            if document != bindings.document() {
                return;
            }
            info
        } else {
            let d = dom.borrow();
            let Ok(info) = d.script_info(node) else { return };
            // Spec order: an already-started element, an inline element
            // without source text, a disconnected element, and an unknown
            // type return before "already started" is set.
            if info.already_started || !d.is_connected(node).unwrap_or(false) {
                return;
            }
            if info.src.is_none() && info.inline_text.is_empty() {
                return;
            }
            if info.kind == ScriptKind::Data {
                return;
            }
            drop(d);
            // Trusted Types "prepare the script text" (see `prepare_inserted_script`): the
            // policy may run script, after which the script is taken as it is then.
            let mut info = info;
            if pyro_webapi::trusted_types::script_source_unverified(&bindings, node, &info.inline_text) {
                let Some(realm) = self.main_realm(page) else { return };
                let Ok(scope) = realm.scope() else { return };
                let checked = std::mem::take(&mut info.inline_text);
                let Some(source) = pyro_webapi::trusted_types::script_source(&scope, &bindings, node, &checked) else {
                    return;
                };
                let d = dom.borrow();
                let Ok(fresh) = d.script_info(node) else { return };
                if fresh.already_started || !d.is_connected(node).unwrap_or(false) || fresh.inline_text != checked {
                    return;
                }
                if (fresh.src.is_none() && fresh.inline_text.is_empty()) || fresh.kind == ScriptKind::Data {
                    return;
                }
                info = fresh;
                info.inline_text = source;
            }
            let mut d = dom.borrow_mut();
            let _ = d.mark_script_started(node);
            info
        };
        if info.kind == ScriptKind::WebBundle {
            let wb_base = {
                let d = dom.borrow();
                d.node_document(node).ok().and_then(|doc| d.document_base_url(doc).ok().map(str::to_owned))
            };
            self.add_web_bundle(page, &dom, node, &info, wb_base.as_deref().unwrap_or(&base));
            return;
        }
        if info.kind == ScriptKind::SpeculationRules {
            let rules_base = {
                let d = dom.borrow();
                d.node_document(node).ok().and_then(|doc| d.document_base_url(doc).ok().map(str::to_owned))
            };
            // Until speculation rules are supported the script is inert, as in a browser without them.
            if crate::speculation_rules::SUPPORTED {
                self.add_speculation_rules(page, &dom, node, &info, rules_base.as_deref().unwrap_or(&base));
            }
            return;
        }
        if info.kind == ScriptKind::ImportMap {
            // As in `prepare_script_with`: `error` for a `src`, CSP's inline check otherwise (a script the
            // parser did not insert: 'strict-dynamic' trusts it).
            if info.src.is_some() {
                self.external_import_map_error(page, &dom, node);
                return;
            }
            if !self.inserted_inline_script_allowed(page, &info) {
                return;
            }
            let map_base = {
                let d = dom.borrow();
                d.node_document(node).ok().and_then(|doc| d.document_base_url(doc).ok().map(str::to_owned))
            };
            self.add_import_map(page, &info, map_base.as_deref().unwrap_or(&base));
            return;
        }
        if dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let element = Rc::new(ResourceNode { dom, node });
        let ty = match info.kind {
            ScriptKind::Classic if !info.nomodule => ScriptType::Classic,
            ScriptKind::Module => ScriptType::Module,
            _ => return, // nomodule classic: already started, never run
        };
        let src_url = match info.src.as_deref() {
            None => None,
            Some(s) if s.is_empty() => {
                self.script_loaded(page, &element, false);
                return;
            }
            Some(s) => {
                let resolved = {
                    let dom = element.dom.borrow();
                    resolve_url(node_base_str(&dom, node).unwrap_or(&base), s)
                };
                match resolved {
                    Some(u) => Some(u),
                    None => {
                        self.script_loaded(page, &element, false);
                        return;
                    }
                }
            }
        };
        // A script the parser did not insert: 'strict-dynamic' trusts it (prepare_inserted_script).
        if src_url.is_none()
            && (!self.inserted_inline_script_allowed(page, &info)
                || !pyro_webapi::signature_sri::inline_script_allowed(
                    info.signature.as_deref(),
                    info.integrity.as_deref(),
                    &info.inline_text,
                ))
        {
            return;
        }
        match (ty, src_url) {
            // Spec: runs immediately, at insertion; here once the inserting
            // script (or task) returns. While the parser is parsing (not
            // paused on a script it waits for) the inserting script was one
            // it ran, so `document.write` has that insertion point; otherwise
            // there is none.
            (ScriptType::Classic, None) => {
                self.note_inline_script_nonce(page, node, None);
                let script_base = node_base_url(&element.dom.borrow(), node).unwrap_or_else(|| base.clone());
                let parsing = self.load_mut(page).is_some_and(|l| l.parser.is_some() && !l.blocked);
                if parsing {
                    self.execute_at_insertion_point(page, &info.inline_text, &script_base, info.start_line, &element);
                } else {
                    self.execute_classic(page, &info.inline_text, &script_base, info.start_line, &element);
                }
                // Scripts it inserted are prepared before the drain returns.
                self.drain_dom_resources(page);
            }
            // External scripts inserted by script ignore `defer`. With an
            // `async` attribute or force async they run as soon as they
            // arrive; otherwise (`script.async = false`) in insertion order.
            (ScriptType::Classic, Some(url)) | (ScriptType::Module, Some(url)) => {
                self.block_rendering_on_script(page, node, false);
                if info.async_ || info.force_async {
                    self.fetch_async(page, ty, url, element, ScriptFetch::of(&info))
                } else {
                    self.fetch_in_order(page, ty, url, element, ScriptFetch::of(&info))
                }
            }
            (ScriptType::Module, None) => {
                self.block_rendering_on_script(page, node, false);
                let script_base = node_base_url(&element.dom.borrow(), node).unwrap_or(base);
                let url = self.dynamic_inline_module_identity(page, &script_base);
                self.execute_module(page, &at_start_line(&info.inline_text, info.start_line), &url, false, Some(element), false);
                self.drain_dom_resources(page);
            }
        }
    }

    /// Runs ready deferred scripts in order once parsing is done, then fires
    /// `DOMContentLoaded`.
    fn run_deferred(&mut self, page: FrameKey) {
        if self.prerender_until_script_active(page) {
            return;
        }
        self.flush_pending_import_maps(page);
        loop {
            self.drain_dom_resources(page);
            let css_blocked = self.stylesheets_block_scripts(page);
            let opened = self.doc(page).is_some_and(|d| d.load.as_ref().is_some_and(|l| l.stops != d.nav.stop_count()));
            let Some(mut load) = self.load_mut(page) else { return };
            // A script (a deferred one included) opened the document: "the end"
            // of this load stops; close() fires the opened document's events.
            if opened {
                load.deferred.clear();
                return;
            }
            if !load.parsing_done || load.awaiting_module || load.dcl_fired {
                return;
            }
            let Some(next) = load.deferred.front().cloned() else { break };
            if css_blocked {
                return;
            }
            let source = next.borrow().source.clone();
            let Some(source) = source else { return }; // still fetching
            load.deferred.pop_front();
            drop(load);
            let (ty, url, element, external) = {
                let n = next.borrow();
                (n.ty, n.url.clone(), n.element.clone(), n.external)
            };
            match source {
                // Moved to another document while it waited: the next one runs.
                _ if self.script_moved(page, &element) => {}
                Ok(text) if ty == ScriptType::Classic => {
                    self.execute_external(page, &text, &url, &element);
                    self.script_loaded(page, &element, true);
                }
                Ok(text) => {
                    if self.execute_module(page, &text, &url, true, Some(element), external) {
                        return; // resumes when the module's promise settles
                    }
                }
                Err(e) => {
                    self.report_load_error(page, &e);
                    self.script_loaded(page, &element, false);
                }
            }
        }
        // HTML queues DOMContentLoaded as a task: `<style>` events queued
        // before it fire first (the last one comes back here).
        if self.doc(page).is_some_and(|d| d.stylesheets.style_events_queued()) {
            return;
        }
        if self.doc(page).is_some_and(|d| d.load.as_ref().is_some_and(|l| !l.dcl_queued && !l.dcl_fired)) {
            let loader_id = self.current_loader(page);
            if let Some(mut load) = self.load_mut(page) {
                load.dcl_queued = true;
            }
            self.sched.post(pyro_runtime::TaskSource::DomManipulation, move |b| {
                if b.current_loader(page) == loader_id {
                    b.fire_dom_content_loaded(page);
                }
            });
        }
    }

    /// HTML "download the hyperlink": blob:/data: bytes arrive with the
    /// request; same-origin HTTP(S) URLs are fetched. The result is reported
    /// as `PageEvent::Download` for the embedder (CDP download behavior).
    pub(crate) fn start_download(&mut self, page: FrameKey, request: pyro_webapi::DownloadRequest) {
        // HTML "sandboxed downloads browsing context flag": no download from a document sandboxed
        // without `allow-downloads`.
        // (A popup's top-level frame also has its creator's flags, `popup_sandbox`.)
        if self.doc(page).is_some_and(|p| {
            p.main_frame.sandbox.downloads_blocked
                || (p.main_frame.owner.is_none()
                    && self.page(page.page).and_then(|pg| pg.popup_sandbox).is_some_and(|f| f.downloads_blocked))
        }) {
            return;
        }
        let Some(frame_id) = self.doc(page).map(|p| p.main_frame.id.clone()) else { return };
        let suggested = suggested_filename(&request.filename, &request.url);
        let attribute = request.filename.clone();
        let pyro_webapi::DownloadRequest { url, data, .. } = request;
        self.emit(page.page, PageEvent::DownloadStarted);
        match data {
            Some((bytes, _mime)) => {
                self.emit(
                    page.page,
                    PageEvent::Download { frame_id, url, suggested_filename: suggested, body: Ok(bytes) },
                );
            }
            None => {
                let Some(loader) = self.loader_for(page) else { return };
                let referrer = self.doc(page).map(|p| p.main_frame.url.clone());
                let loader_id = self.doc(page).map(|p| p.main_frame.loader_id.0.clone());
                let req = FetchRequest {
                    csp: None,
                    required_csp: None,
                    required_connection_allowlist: None,
                    initiator_origin: None,
                    purpose: None,
                    parser_priority: false,
                    render_blocking: false,
                    credentials: None,
                    post: None,
                    url: url.clone(),
                    kind: ResourceKind::Download,
                    page: page.page,
                    referrer,
                    referrer_policy: None,
                    frame_id: Some(frame_id.0.clone()),
                    loader_id,
                    crossorigin: None,
                    initiator: None,
                    initiator_url: None,
                    module: None,
                    part: None,
                    accept_signature: None,
            ch_width: None,
            integrity: None,
                };
                loader.fetch(
                    self,
                    req,
                    Box::new(move |b, res| {
                        // A Content-Disposition filename takes precedence over
                        // the download attribute.
                        let mut suggested = suggested;
                        let body = match res {
                            Ok(r) if (200..300).contains(&r.status) => {
                                if let Some(name) = r.content_disposition.as_deref().and_then(disposition_filename) {
                                    suggested = suggested_filename(&name, &r.url);
                                } else if attribute.is_empty() {
                                    suggested = suggested_filename("", &r.url);
                                }
                                Ok(bytes::Bytes::from(std::sync::Arc::unwrap_or_clone(r.body)))
                            }
                            Ok(r) => Err(format!("HTTP {} for {}", r.status, r.url)),
                            Err(e) => Err(e),
                        };
                        b.emit(page.page, PageEvent::Download { frame_id, url, suggested_filename: suggested, body });
                    }),
                );
            }
        }
    }

    /// `document.open()` on the loaded document: it is loading again, so
    /// DOMContentLoaded/load (and their CDP lifecycle events) can fire anew.
    /// A navigation the frame's scripts started before it, still fetching,
    /// is cancelled (HTML "stop loading"), as Chrome cancels one; one an
    /// automation client started commits. Runs as a task queued by the
    /// open, so a navigation a script queued after it has not started yet.
    pub(crate) fn document_reopened(&mut self, page: FrameKey, sync_leaving: bool) {
        let stale_refresh = self.doc(page).is_some_and(|d| {
            d.refresh.has_immediate() && d.refresh.stop_count() != d.nav.stop_count()
        });
        let navigating = sync_leaving
            || self.doc(page).is_some_and(|d| {
                d.pending_script
                    .as_ref()
                    .is_some_and(|(id, _)| d.pending_loader() == Some(id))
                    || d.nav.leaving_document()
            })
            || stale_refresh;
        self.stop_script_navigation(page);
        let Some(mut state) = self.doc_mut(page) else { return };
        let dom = navigating.then(|| state.main_frame.page_dom.clone()).flatten();
        if navigating {
            state.images.abort_pending();
            if stale_refresh {
                state.refresh.cancel();
            }
        }
        state.main_frame.dom_content_loaded = false;
        state.main_frame.loaded = false;
        state.written_deferred.clear();
        state.written_closed = false;
        let mut sid = None;
        if let Some(load) = &mut state.load {
            load.dcl_queued = false;
            load.dcl_fired = false;
            load.load_fired = false;
            // HTML "abort" the document: the old document's deferred scripts
            // never run (they would run in the new one, and fire its
            // DOMContentLoaded before close()).
            load.deferred.clear();
            if load.parser.take().is_some() {
                load.parsing_done = true;
                sid = load.stream_id.take();
            }
        }
        drop(state);
        if let Some(sid) = sid {
            self.streaming_docs.remove(&sid);
        }
        if let Some(dom) = dom {
            pyro_webapi::lifecycle::stop_document_loads(&dom);
        }
        self.sync_root(page.page);
    }

    /// `window.stop()` ran in the frame (`PageHooks::stop_loading`): HTML
    /// "stop loading" cancels the frame's ongoing navigation and aborts its
    /// document.
    pub(crate) fn stop_loading(&mut self, page: FrameKey) {
        // pyro: HTML § 7.4.6 "stop loading a navigable": stop descendant navigables too
        // (WPT iframe-initially-empty-is-updated.html).
        let children: Vec<FrameKey> = self
            .page(page.page)
            .and_then(|p| {
                let parent_id = p.frames.frame(page)?.id;
                Some(
                    p.frames
                        .keys()
                        .into_iter()
                        .filter(|&k| {
                            k != page && p.frames.frame(k).is_some_and(|f| f.parent.as_ref() == Some(&parent_id))
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        for child in children {
            if let Some(state) = self.doc(child) {
                if !state.nav.has_pending_traversal() {
                    state.nav.abort_document();
                }
            }
            self.stop_loading(child);
        }
        if self.doc(page).is_some_and(|d| d.pending_loader().is_some() && !d.nav.has_pending_traversal()) {
            // The cancelled navigation's activation goes with it.
            if let Some(state) = self.doc(page) {
                state.nav.directive_gesture.set(None);
            }
            self.cancel_pending_document(page);
        }
        if self.document_aborted(page) {
            self.abort_document_load(page);
        }
        if let Some(dom) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) {
            pyro_webapi::lifecycle::stop_document_loads(&dom);
        }
    }

    /// `window.stop()` aborted the frame's document load since it began.
    fn document_aborted(&self, page: FrameKey) -> bool {
        self.doc(page).is_some_and(|d| d.load.as_ref().is_some_and(|l| l.aborts != d.nav.abort_count()))
    }

    /// HTML "abort a document" (`window.stop()`): the parser is dropped with
    /// the rest of the input, no deferred script runs, and neither
    /// DOMContentLoaded nor load (nor pageshow) fires; readyState became
    /// "complete" in `window.stop()`, as in Chromium.
    fn abort_document_load(&mut self, page: FrameKey) {
        let Some(mut state) = self.doc_mut(page) else { return };
        let had_parser = state.load.as_ref().is_some_and(|l| l.parser.is_some());
        if had_parser {
            if let Some(dom) = state.main_frame.page_dom.as_ref() {
                dom.set_parser_aborted(true);
            }
        }
        let mut removed_stream = None;
        if let Some(dom) = state.main_frame.page_dom.as_ref() {
            if state.load.as_ref().is_some_and(|l| !l.parsing_done) {
                dom.add_bfcache_blocking_reason("parser-aborted");
            }
            dom.set_completely_loaded();
        }
        if let Some(load) = &mut state.load {
            load.parser = None;
            load.phase = ParsePhase::Done;
            removed_stream = load.stream_id.take();
            load.pending_chunks.clear();
            load.stream_eof = true;
            load.parsing_done = true;
            load.blocked = false;
            load.stylesheet_blocked_script = None;
            load.deferred.clear();
            load.dcl_fired = true;
            load.load_fired = true;
        }
        state.written_deferred.clear();
        state.written_closed = false;
        state.main_frame.dom_content_loaded = true;
        state.main_frame.loaded = true;
        drop(state);
        if let Some(sid) = removed_stream {
            self.streaming_docs.remove(&sid);
        }
        self.sync_root(page.page);
        // No load event comes: what waited for it is fetched now.
        self.start_dictionary_fetches(page);
    }

    /// `document.close()` ended the script-created parser: "the end" steps
    /// after readyState became interactive.
    pub(crate) fn finish_written_document(&mut self, page: FrameKey) {
        let Some(mut state) = self.doc_mut(page) else { return };
        if state.main_frame.dom_content_loaded {
            return;
        }
        state.written_closed = true;
        drop(state);
        self.run_written_deferred(page);
    }

    fn run_written_deferred(&mut self, page: FrameKey) {
        loop {
            let Some(mut state) = self.doc_mut(page) else { return };
            if !state.written_closed || state.main_frame.dom_content_loaded {
                return;
            }
            let Some(next) = state.written_deferred.front().cloned() else { break };
            let source = next.borrow().source.clone();
            let Some(source) = source else { return };
            state.written_deferred.pop_front();
            drop(state);
            let (ty, url, element, external) = {
                let n = next.borrow();
                (n.ty, n.url.clone(), n.element.clone(), n.external)
            };
            match source {
                _ if self.script_moved(page, &element) => {}
                Ok(text) if ty == ScriptType::Classic => {
                    self.execute_external(page, &text, &url, &element);
                    self.script_loaded(page, &element, true);
                }
                Ok(text) => {
                    self.execute_module(page, &text, &url, false, Some(element), external);
                }
                Err(e) => {
                    self.report_load_error(page, &e);
                    self.script_loaded(page, &element, false);
                }
            }
        }
        let Some(mut state) = self.doc_mut(page) else { return };
        if !state.written_closed || state.main_frame.dom_content_loaded {
            return;
        }
        if let Some(load) = &mut state.load {
            load.dcl_fired = true;
        }
        state.main_frame.dom_content_loaded = true;
        let frame_id = state.main_frame.id.clone();
        let loader_id = state.main_frame.loader_id.clone();
        let bindings = state.main_frame.page_dom.clone();
        drop(state);
        self.sync_root(page.page);
        if let Some(dom) = bindings {
            pyro_webapi::lifecycle::dom_content_loaded(&dom, dom.document());
        }
        self.emit(page.page, PageEvent::FrameDomContentLoaded { frame_id, loader_id, timestamp: self.timestamp() });
        self.maybe_fire_load(page);
    }

    fn fire_dom_content_loaded(&mut self, page: FrameKey) {
        if self.document_aborted(page) {
            self.abort_document_load(page);
            return;
        }
        let Some(mut load) = self.load_mut(page) else { return };
        if load.dcl_fired {
            return;
        }
        load.dcl_fired = true;
        let loader_id = load.loader_id.clone();
        drop(load);
        let frame_id = self.doc(page).expect("page").main_frame.id.clone();
        self.doc_mut(page).expect("frame").main_frame.dom_content_loaded = true;
        self.sync_root(page.page);
        if let Some(dom) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
            // HTML "the end": the parser's task is over, so its microtask checkpoint delivers the
            // mutation records of the parser's insertions before the DOMContentLoaded task
            // (nothing is on the script stack here: the delivery the checkpoint queues runs at once).
            pyro_webapi::mutation_observer::checkpoint(&dom);
            pyro_webapi::lifecycle::dom_content_loaded(&dom, dom.document());
            // The document's content is parsed and its DOMContentLoaded handlers have run: the
            // load's fragment (text directive or element) can be scrolled to now.
            pyro_webapi::highlights::try_fragment_scroll(&dom, true);
        }
        self.emit(page.page, PageEvent::FrameDomContentLoaded { frame_id, loader_id, timestamp: self.timestamp() });
        self.maybe_fire_load(page);
    }

    pub(crate) fn maybe_fire_load(&mut self, page: FrameKey) {
        self.drain_dom_resources(page);
        self.fire_load_if_ready(page);
    }

    /// `maybe_fire_load` for a caller that has already drained DOM resources
    /// (the checkpoint drains once per page, then visits every frame).
    pub(crate) fn fire_load_if_ready(&mut self, page: FrameKey) {
        // Runs at every checkpoint: a loaded frame has nothing left to fire.
        if self.doc(page).is_none_or(|d| d.main_frame.loaded) {
            return;
        }
        if self.document_aborted(page) {
            self.abort_document_load(page);
            return;
        }
        // HTML "navigate" aborts the document a cross-document navigation
        // leaves: it does not fire `load` (nor does its container) while the
        // navigation is queued or fetching, and never if it commits; as in
        // Chrome. The frame's initial about:blank document is left alone.
        if self
            .doc(page)
            .is_some_and(|d| !d.nav.is_initial_blank() && (d.pending_loader.is_some() || d.nav.leaving_document()))
        {
            return;
        }
        // A `javascript:` URL navigation the document asked for runs before its `load`.
        if self.doc(page).is_some_and(|d| d.nav.javascript_urls_queued()) {
            return;
        }
        let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return };
        if host
            .child_keys(page)
            .iter()
            .any(|k| {
                self.doc(*k).is_some_and(|d| {
                    !d.lazy_navigation
                        && !d.unblocked_parent_load
                        && (!d.main_frame.loaded || d.pending_loader.is_some() || d.pending_frame_attributes > 0)
                })
            })
        {
            return;
        }
        let Some(mut state) = self.doc_mut(page) else { return };
        if state.main_frame.loaded
            || !state.main_frame.dom_content_loaded
            || state.stylesheets.pending() != 0
            || state.stylesheets.styles_pending()
            || state.preloads.pending_headers != 0
            || state.images.blocking_load() != 0
            || state.main_frame.page_dom.as_ref().is_some_and(|d| d.media_delays_load())
            || state.main_frame.page_dom.as_ref().is_some_and(|d| d.fonts_delay_load())
            || state.main_frame.page_dom.as_ref().is_some_and(|d| d.messages_delay_load())
        {
            return;
        }
        // pyro: the document's CSS images, once everything else is in (Chrome's style resolution
        // starts them before `load`, which waits for them).
        if let Some(page_dom) = state.main_frame.page_dom.clone() {
            if state.load.as_ref().is_none_or(|load| load.async_pending == 0 && load.dcl_fired) {
                drop(state);
                if page_dom.css_images_delay_load() {
                    return;
                }
                // pyro: the gate's layout pass may have made a pending face applicable for the
                // first time (a style change before load): fonts are checked again after it.
                if page_dom.fonts_delay_load() {
                    return;
                }
                let Some(new_state) = self.doc_mut(page) else { return };
                state = new_state;
            }
        }
        if let Some(load) = &mut state.load {
            if load.async_pending > 0 || !load.dcl_fired {
                return;
            }
            load.load_fired = true;
        }
        state.main_frame.loaded = true;
        let frame = state.main_frame.clone();
        drop(state);
        self.sync_root(page.page);
        // A frame's `pageshow` follows its container's `load` event (below), as in Chrome.
        let container_load = frame.parent.is_some() && frame.owner.is_some();
        if let Some(dom) = &frame.page_dom {
            if container_load {
                pyro_webapi::lifecycle::load_event(dom, dom.document());
                // (Counted as completely loaded for the container's `load` handler, as before.)
                dom.set_completely_loaded();
            } else {
                pyro_webapi::lifecycle::load(dom, dom.document());
            }
            // The attempt after `load` is the last one: a text not found falls back to the element.
            pyro_webapi::highlights::try_fragment_scroll(dom, false);
            // HTML "update the rendering" reveals a document at its first rendering opportunity;
            // one that requested no animation frame gets a frame now, so `pagereveal` fires.
            if pyro_webapi::lifecycle::reveal_pending(dom) {
                if let Some(realm) = frame.main_realm() {
                    crate::window::request_frame(realm);
                }
            }
        }
        if let Some(nav) = self.doc(page).map(|d| d.nav.clone()) {
            nav.notify_timeline("navigation");
        }
        // Compression dictionaries wait for `load` (as Chromium's idle-priority fetches).
        self.start_dictionary_fetches(page);
        // Lazy images deferred before `load` now have a completed document to intersect against.
        self.fetch_rendered_images(page);
        if !host.matches(page, &frame.loader_id) {
            if let (true, Some(dom)) = (container_load, &frame.page_dom) {
                pyro_webapi::lifecycle::finish_load(dom, dom.document());
            }
            return;
        }
        self.emit(
            page.page,
            PageEvent::FrameLoaded {
                frame_id: frame.id,
                loader_id: frame.loader_id.clone(),
                timestamp: self.timestamp(),
            },
        );
        self.start_pending_refresh(page, frame.loader_id.clone());
        self.watch_network_idle(page, frame.loader_id);
        let parent_key = frame.parent.as_ref().and_then(|id| host.key(id));
        if let Some(parent) = parent_key {
            if let Some(owner) = frame.owner {
                if let Some(dom) = host.frame(parent).and_then(|f| f.page_dom) {
                    if !dom.flush_nav_fallback_timing(&frame.url) {
                        let attr_url = {
                            let d = dom.dom.borrow();
                            let raw = d
                                .get_attribute(owner, "src")
                                .ok()
                                .flatten()
                                .or_else(|| d.get_attribute(owner, "data").ok().flatten());
                            raw.and_then(|v| {
                                node_base_url(&d, owner)
                                    .and_then(|b| url::Url::parse(&b).ok())
                                    .and_then(|b| b.join(v.trim()).ok())
                                    .or_else(|| url::Url::parse(v.trim()).ok())
                                    .map(|u| u.to_string())
                            })
                        };
                        if let Some(u) = attr_url {
                            dom.flush_nav_fallback_timing(&u);
                        }
                    }
                    let fire = || pyro_webapi::lifecycle::resource_loaded(&dom, owner, true);
                    match &frame.page_dom {
                        Some(child) => child.run_iframe_load(fire),
                        None => fire(),
                    }
                }
            }
        }
        if let (true, Some(dom)) = (container_load, &frame.page_dom) {
            self.flush_pending_shadow_adopted(page);
            pyro_webapi::lifecycle::finish_load(dom, dom.document());
        }
        if let Some(parent) = parent_key {
            self.maybe_fire_load(parent);
        }
    }

    /// A stylesheet completed or stopped blocking. Called from a later task,
    /// never recursively from the parser's resource-event drain.
    pub(crate) fn stylesheets_changed(&mut self, page: FrameKey) {
        self.drain_dom_resources(page);
        if !self.stylesheets_block_scripts(page) {
            if let Some(dom) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
                pyro_webapi::lifecycle::autofocus_unblocked(&dom);
            }
            let pending = self.load_mut(page).and_then(|mut l| l.stylesheet_blocked_script.take());
            if let Some((element, source, nonce)) = pending {
                if self.prerender_until_script_active(page) {
                    self.load_mut(page).expect("load").prerender_paused_script = Some((element, source, nonce));
                } else {
                    self.load_mut(page).expect("load").blocked = false;
                    self.prepare_script_with(page, element.node, source, nonce);
                    self.continue_parsing(page);
                }
            }
            self.run_deferred(page);
        }
        self.maybe_fire_load(page);
    }

    /// Whether `page` is a `prerender_until_script` prerender that has not yet
    /// been upgraded to a full prerender or activated.
    pub(crate) fn prerender_until_script_active(&self, page: FrameKey) -> bool {
        self.page(page.page)
            .and_then(|p| p.prerender.as_ref())
            .is_some_and(crate::prerender::PrerenderTag::is_until_script)
    }

    /// Resumes any scripts paused while `page` was a `prerender_until_script`
    /// prerender (upon upgrade to full `prerender` or activation).
    pub(crate) fn resume_prerender_until_script(&mut self, page: PageId) {
        let Some(host) = self.page(page).map(|p| p.frames.clone()) else { return };
        for key in host.keys() {
            let paused_async = self
                .load_mut(key)
                .map(|mut l| std::mem::take(&mut l.prerender_paused_async))
                .unwrap_or_default();
            for run in paused_async {
                run(self);
            }
            let pending = self.load_mut(key).and_then(|mut l| l.prerender_paused_script.take());
            if let Some((element, source, nonce)) = pending {
                if let Some(mut l) = self.load_mut(key) {
                    l.blocked = l.stylesheet_blocked_script.is_some();
                }
                if !self.stylesheets_block_scripts(key) {
                    self.prepare_script_with(key, element.node, source, nonce);
                    self.continue_parsing(key);
                }
            }
            self.run_deferred(key);
            self.maybe_fire_load(key);
        }
    }

    fn main_realm(&self, page: FrameKey) -> Option<Realm> {
        self.doc(page)?.main_frame.main_realm().cloned()
    }

    /// `line`: the line `text` starts at in its resource (an inline script's start line in its
    /// document, `ScriptInfo::start_line`; 1 for an external script).
    fn execute_classic(&mut self, page: FrameKey, text: &str, url: &str, line: u32, element: &ResourceNode) {
        self.flush_pending_import_maps(page);
        let Some(realm) = self.main_realm(page) else { return };
        let Ok(scope) = realm.scope() else { return };
        let bindings = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        // HTML "execute the script element": a script moved to another
        // document since it was prepared does not run.
        if let Some(dom) = &bindings {
            if dom.dom.borrow().node_document(element.node).ok() != Some(dom.document()) {
                return;
            }
        }
        // A redirected script is the response URL's (its base URL, for the `import()`s in it).
        let request_url = url;
        let redirected = self.doc(page).and_then(|p| p.preloads.script_response_url(url));
        let url = redirected.as_deref().unwrap_or(url);
        // HTML "create a classic script": a cross-origin no-cors classic script has a sanitized
        // (null) base URL for relative `import()`, while still muting uncaught errors.
        // An inline classic script with `crossorigin="use-credentials"` gets a distinct fragment on
        // its source URL so dynamic `import()` inside it inherits `Credentials::Include` without
        // affecting other inline scripts in the same document.
        let sanitized_url = bindings
            .as_ref()
            .filter(|dom| dom.script_url_muted_exact(url))
            .map(|dom| dom.register_sanitized_script_url(request_url))
            .or_else(|| {
                let info = element.dom.try_borrow().ok()?.script_info(element.node).ok()?;
                if info.src.is_some()
                    || !info.crossorigin.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("use-credentials"))
                {
                    return None;
                }
                let options = ScriptFetch::of(&info).module_options(bindings.as_deref());
                let tagged = format!(
                    "{}#pyro-inline-script-{}",
                    url.split('#').next().unwrap_or(url),
                    element.node.index()
                );
                if let Some(mut doc) = self.doc_mut(page) {
                    doc.preloads.set_module_options(tagged.clone(), options);
                }
                Some(tagged)
            });
        let eval_url = sanitized_url.as_deref().unwrap_or(url);
        let outer = bindings.as_ref().and_then(|dom| dom.current_script());
        if let Some(dom) = &bindings {
            dom.note_executed_script(url);
            dom.set_executing_classic_script(element.node);
            pyro_webapi::trusted_types::sync_compile_strings(&scope, dom);
        }
        // Long Animation Frames: the script is an entry point named by its URL.
        // Cross-origin no-cors classic scripts expose the pre-redirect request URL.
        let invoker_url = if bindings.as_ref().is_some_and(|dom| dom.script_url_muted_exact(url)) {
            if url != request_url {
                if let Some(dom) = &bindings {
                    dom.set_muted_script_redirect(url, request_url);
                }
            }
            request_url
        } else {
            url
        };
        let span = bindings.as_deref().map(|dom| {
            pyro_webapi::perf::script::ScriptSpan::begin(
                dom,
                &scope,
                pyro_webapi::perf::script::ScriptKind::ClassicScript,
                pyro_webapi::perf::script::Invoker::Url(invoker_url),
                None,
            )
        });
        let prev_amb = pyro_runtime::ambient();
        let node_amb = if prev_amb == 0 {
            bindings.as_ref().map(|d| d.node_ambient(element.node)).unwrap_or(0)
        } else {
            0
        };
        if node_amb != 0 {
            pyro_runtime::set_ambient(node_amb);
        }
        eval_and_report(&scope, text, eval_url, i32::try_from(line).unwrap_or(i32::MAX));
        if node_amb != 0 {
            pyro_runtime::set_ambient(prev_amb);
        }
        drop(span);
        if let Some(dom) = &bindings {
            dom.set_current_script(outer);
        }
    }

    /// Registers an import map; its problems go to the console or `error`
    /// reporting and leave the rest of the page unaffected.
    fn add_import_map(&mut self, page: FrameKey, info: &pyro_dom::script::ScriptInfo, base: &str) {
        if can_buffer_import_map(&info.inline_text) {
            if let Some(mut doc) = self.doc_mut(page) {
                doc.preloads.merge_import_map_integrity(&info.inline_text, base);
                doc.preloads.push_pending_import_map(info.inline_text.clone(), base.to_owned());
            }
            return;
        }
        self.flush_pending_import_maps(page);
        let Some(realm) = self.main_realm(page) else { return };
        let Ok(scope) = realm.scope() else { return };
        if register_import_map(&scope, info, base) {
            if let Some(mut doc) = self.doc_mut(page) {
                doc.preloads.merge_import_map_integrity(&info.inline_text, base);
            }
        }
    }

    fn flush_pending_import_maps(&mut self, page: FrameKey) {
        let pending = self
            .doc_mut(page)
            .map(|mut doc| doc.preloads.take_pending_import_maps())
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        let Some(realm) = self.main_realm(page) else { return };
        let Ok(scope) = realm.scope() else { return };
        let resolved = scope.resolved_modules();
        if pending.len() == 1 {
            let (source, base) = &pending[0];
            let filtered = preprocess_import_map(source, base, &resolved);
            register_import_map_str(&scope, filtered.as_deref().unwrap_or(source), base);
        } else if let Some((merged, base)) = merge_pending_import_maps(&pending, &resolved) {
            register_import_map_str(&scope, &merged, &base);
        } else {
            for (source, base) in &pending {
                let filtered = preprocess_import_map(source, base, &resolved);
                register_import_map_str(&scope, filtered.as_deref().unwrap_or(source), base);
            }
        }
    }

    /// Runs a script the network parser reached with the parser lent to the
    /// page, so `document.write` parses at the insertion point, then prepares
    /// the external and module scripts that markup contained.
    fn execute_at_insertion_point(&mut self, page: FrameKey, text: &str, url: &str, line: u32, element: &ResourceNode) {
        self.at_insertion_point(page, |b| b.execute_classic(page, text, url, line, element));
    }

    /// Runs `run` (a parser script's execution, or its `load`/`error`
    /// event) with the network parser lent to the page, so
    /// `document.write` parses at the insertion point, then prepares the
    /// external and module scripts the written markup contained.
    fn at_insertion_point(&mut self, page: FrameKey, run: impl FnOnce(&mut Browser)) {
        let bindings = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        let lent = self.load_mut(page).and_then(|mut l| {
            let parser = l.parser.take()?;
            Some((parser, l.loader_id.clone()))
        });
        let (Some(bindings), Some((parser, loader_id))) = (bindings, lent) else {
            run(self);
            return;
        };
        bindings.lend_network_parser(parser);
        run(self);
        let parser = bindings.reclaim_network_parser();
        // The script may have started another document's load.
        match self.load_mut(page) {
            Some(mut load) if load.loader_id == loader_id => load.parser = parser,
            _ => return,
        }
        for node in bindings.take_written_scripts() {
            self.parser_reached_script(page, node);
        }
        // Scripts this script inserted run before the parser resumes.
        self.drain_dom_resources(page);
    }

    /// Runs an external classic script outside the parser: it has no insertion
    /// point, so its `document.write`s are ignored.
    fn execute_external(&mut self, page: FrameKey, text: &str, url: &str, element: &ResourceNode) {
        match self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
            Some(bindings) => {
                bindings.with_destructive_writes_ignored(|| self.execute_classic(page, text, url, 1, element))
            }
            None => self.execute_classic(page, text, url, 1, element),
        }
    }

    /// External and module scripts reached in markup written to the
    /// script-created parser (`PageHooks::written_script_queued`). There may
    /// be no `DocumentLoad`: about:blank has none.
    pub(crate) fn prepare_written_scripts(&mut self, page: FrameKey) {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return };
        for node in bindings.take_written_scripts() {
            self.prepare_written_script(page, &bindings, node);
        }
    }

    /// Start the fetch at the script end tag. The stream schedules the ready
    /// script immediately, after a blocking predecessor, or after its own EOF.
    pub(crate) fn fetch_streamed_script(
        &mut self, page: FrameKey, node: NodeId, live: Rc<dyn Fn() -> bool>, ready: pyro_webapi::page::StreamScriptReady,
    ) {
        let empty = || Box::new(|done: Box<dyn FnOnce()>| done()) as pyro_webapi::page::StreamScriptJob;
        let Some(state) = self.doc(page) else { ready(empty()); return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { ready(empty()); return };
        if state.main_frame.sandbox.scripts_disabled { ready(empty()); return }
        let base = state.main_frame.base_url.clone();
        drop(state);
        let dom = bindings.dom.clone();
        let Ok(info) = dom.borrow().script_info(node) else { ready(empty()); return };
        if dom.borrow_mut().add_ref(node).is_err() { ready(empty()); return }
        let element = Rc::new(ResourceNode { dom, node });
        let module = info.kind == ScriptKind::Module;
        let external = info.src.is_some();
        let url = match info.src.as_deref() {
            Some(src) => (!src.is_empty()).then(|| resolve_url(node_base_str(&element.dom.borrow(), node).unwrap_or(&base), src)).flatten(),
            None if module => {
                let script_base = node_base_url(&element.dom.borrow(), node).unwrap_or_else(|| base.clone());
                Some(self.dynamic_inline_module_identity(page, &script_base))
            }
            None => None,
        };
        let Some(url) = url else { self.script_loaded(page, &element, false); ready(empty()); return };
        // CSP: an inline module runs only if `script-src-elem` allows it; skipped, with no event.
        if !external && !self.inline_script_allowed(page, &info, None) {
            ready(empty());
            return;
        }
        let source = url.clone();
        let on_fetched = move |browser: &mut Browser, result: Result<String, String>| {
            let scheduler = browser.scheduler();
            ready(Box::new(move |done| scheduler.post(TaskSource::Networking, move |browser| {
                if !live() || !browser.doc(page).and_then(|p| p.main_frame.page_dom.clone()).is_some_and(|p| Rc::ptr_eq(&bindings, &p)) {
                    done();
                    return;
                }
                if browser.script_moved(page, &element) {
                    done();
                    return;
                }
                match result {
                    Ok(text) if module => {
                        let once = std::cell::RefCell::new(Some(done));
                        let after: Rc<dyn Fn()> = Rc::new(move || {
                            if let Some(f) = once.borrow_mut().take() { f(); }
                        });
                        if !browser.execute_module_then(page, &text, &source, false, Some(element), external, Some(after.clone())) {
                            after();
                        }
                    }
                    Ok(text) => {
                        browser.execute_external(page, &text, &source, &element);
                        browser.script_loaded(page, &element, true);
                        done();
                    }
                    Err(e) => {
                        browser.report_load_error(page, &e);
                        browser.script_loaded(page, &element, false);
                        done();
                    }
                }
            })));
        };
        if external {
            let kind = if module { ResourceKind::ModuleScript } else { ResourceKind::Script };
            self.fetch_element_script(page, url, kind, ScriptFetch::of(&info), on_fetched);
        } else {
            on_fetched(self, Ok(info.inline_text));
        }
    }

    fn prepare_written_script(&mut self, page: FrameKey, bindings: &Rc<pyro_webapi::PageDom>, node: NodeId) {
        let dom = bindings.dom.clone();
        let info = {
            let mut d = dom.borrow_mut();
            let Ok(info) = d.script_info(node) else { return };
            let _ = d.mark_script_started(node);
            info
        };
        let base = self.doc(page).map(|p| p.main_frame.base_url.clone()).unwrap_or_default();
        let src_url = info
            .src
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|s| resolve_url(node_base_str(&dom.borrow(), node).unwrap_or(&base), s));
        let blocking = bindings.written_script_pending() == Some(node);
        let Some(url) = src_url else {
            if blocking {
                pyro_webapi::lifecycle::written_script_fetched(bindings, node, "", Err("invalid URL".into()));
                self.prepare_written_scripts(page);
            } else if info.src.is_none() && info.kind == ScriptKind::Module {
                let script_base = node_base_url(&dom.borrow(), node).unwrap_or_else(|| base.clone());
                let url = self.dynamic_inline_module_identity(page, &script_base);
                let element =
                    dom.borrow_mut().add_ref(node).ok().map(|_| Rc::new(ResourceNode { dom: dom.clone(), node }));
                self.execute_module(page, &at_start_line(&info.inline_text, info.start_line), &url, false, element, false);
            }
            return;
        };
        if blocking {
            let bindings = bindings.clone();
            let u = url.clone();
            self.fetch_script(page, url, ResourceKind::Script, ScriptFetch::of(&info), move |b, res| {
                pyro_webapi::lifecycle::written_script_fetched(&bindings, node, &u, res);
                b.prepare_written_scripts(page);
            });
            return;
        }
        if dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let element = Rc::new(ResourceNode { dom, node });
        let module = info.kind == ScriptKind::Module;
        let kind = if module { ResourceKind::ModuleScript } else { ResourceKind::Script };
        let defer = !info.async_ && (info.defer || module);
        let u = url.clone();
        let current = bindings.clone();
        if defer {
            let ty = if module { ScriptType::Module } else { ScriptType::Classic };
            let ps = Rc::new(RefCell::new(PendingScript { element, ty, url: u, source: None, external: true }));
            if let Some(mut state) = self.doc_mut(page) {
                state.written_deferred.push_back(ps.clone());
            }
            self.fetch_element_script(page, url, kind, ScriptFetch::of(&info), move |b, res| {
                if !b.doc(page).and_then(|p| p.main_frame.page_dom.clone()).is_some_and(|d| Rc::ptr_eq(&d, &current)) {
                    return;
                }
                ps.borrow_mut().source = Some(res);
                if b.doc(page).is_some_and(|p| p.written_closed) {
                    b.run_written_deferred(page);
                }
            });
            return;
        }
        self.fetch_element_script(page, url, kind, ScriptFetch::of(&info), move |b, res| {
            if !b.doc(page).and_then(|p| p.main_frame.page_dom.clone()).is_some_and(|d| Rc::ptr_eq(&d, &current)) {
                return;
            }
            match res {
                _ if b.script_moved(page, &element) => {}
                Ok(text) if module => {
                    b.execute_module(page, &text, &u, false, Some(element), true);
                }
                Ok(text) => {
                    b.execute_external(page, &text, &u, &element);
                    b.script_loaded(page, &element, true);
                }
                Err(e) => {
                    b.report_load_error(page, &e);
                    b.script_loaded(page, &element, false);
                }
            }
        });
    }

    /// Starts a module script; with `deferred`, parsing-completion work waits
    /// for it to run, otherwise the `load` event does. Returns whether such a
    /// wait was set up.
    ///
    /// HTML fetches the script's module graph, then runs it without awaiting
    /// its evaluation: a top-level await holds up neither the scripts after
    /// it nor DOMContentLoaded and load. With the engine's two steps
    /// ([`pyro_js::Scope::has_module_phases`]) the graph is fetched
    /// ([`pyro_js::Scope::load_module_graph`]), then linked and evaluated as
    /// soon as it is ready, after which the script has run. A fetch failure of the graph
    /// (the script's result is null) fires `error` at the element; anything
    /// else (a parse, link or evaluation error is reported) fires `load` at
    /// an `external` one and no event at an inline one.
    fn execute_module(
        &mut self,
        page: FrameKey,
        text: &str,
        url: &str,
        deferred: bool,
        element: Option<Rc<ResourceNode>>,
        external: bool,
    ) -> bool {
        self.execute_module_then(page, text, url, deferred, element, external, None)
    }

    fn execute_module_then(
        &mut self,
        page: FrameKey,
        text: &str,
        url: &str,
        deferred: bool,
        element: Option<Rc<ResourceNode>>,
        external: bool,
        after: Option<Rc<dyn Fn()>>,
    ) -> bool {
        // A redirected external module script's base URL is its response URL (HTML "fetch a single
        // module script"), so relative static/dynamic imports resolve against the redirect target.
        let redirected = external
            .then(|| self.doc(page).and_then(|p| p.preloads.script_response_url(url)))
            .flatten();
        let url = redirected.as_deref().unwrap_or(url);
        // The module script's `crossorigin` and `referrerpolicy` go to the modules it imports, by
        // its registry key (`url`: its URL, or an inline module script's identity).
        // Its element's nonce too (CSP), read from the element.
        let bindings = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        if external {
            if let Some(dom) = &bindings {
                dom.note_executed_script(url);
            }
        }
        let options = element.as_ref().and_then(|e| {
            let info = e.dom.try_borrow().ok()?.script_info(e.node).ok()?;
            Some(ScriptFetch::of(&info).module_options(bindings.as_deref()))
        });
        if let (Some(options), Some(mut doc)) = (options, self.doc_mut(page)) {
            if !external {
                // For an inline module script, dynamic `import()` reports the module's source URL
                // (not its `\u{1}inline-module-N ...` registry key) as the fetch referrer.
                if let Some((_, source_base)) = url.split_once(' ') {
                    if source_base.contains("#pyro-inline-script-") {
                        doc.preloads.set_module_options(source_base.to_owned(), options.clone());
                    }
                }
            }
            doc.preloads.set_module_options(url.to_owned(), options);
        }
        // An inline module's `import()` names the document: its nonce is the document's
        // inline nonce too.
        if let Some(e) = element.as_ref().filter(|_| !external) {
            self.note_inline_script_nonce(page, e.node, None);
        }
        self.flush_pending_import_maps(page);
        let Some(realm) = self.main_realm(page) else { return false };
        let Ok(scope) = realm.scope() else { return false };
        let loader_id = self.frame_loader(page);
        let sched = self.scheduler();
        let counted = self.load_mut(page).is_some();
        // Ends the script in a task, after it ran: the element's event
        // (`Some(true)` load, `Some(false)` error), then what waits for it.
        // The element's `load` is fired where the module's evaluation error was reported, in the
        // same turn (HTML "execute the script element": the event follows the run, nothing
        // between): the task below then finds it fired.
        let fired = Rc::new(std::cell::Cell::new(false));
        let finish = {
            let element = element.clone();
            let fired = fired.clone();
            Rc::new(move |event: Option<bool>| {
                let loader_id = loader_id.clone();
                let element = element.clone();
                let after = after.clone();
                let fired = fired.clone();
                sched.post(TaskSource::Networking, move |b| {
                    let complete = || {
                    if b.frame_loader(page) != loader_id {
                        return;
                    }
                    if let Some(element) = &element {
                        // The element's event fires once: whichever of this task and the
                        // evaluation's late rejection report gets there first fires it (a
                        // module awaiting at top level rejects long after this task).
                        let event = event.filter(|_| !fired.get());
                        if event.is_some() {
                            fired.set(true);
                        }
                        b.script_ran(page, element, event);
                    }
                    // The handler may have replaced the document.
                    if b.frame_loader(page) != loader_id {
                        return;
                    }
                    if counted {
                        if let Some(mut l) = b.load_mut(page) {
                            if deferred {
                                l.awaiting_module = false;
                            } else {
                                l.async_pending -= 1;
                            }
                        }
                    }
                    if deferred {
                        b.run_deferred(page);
                    } else {
                        b.maybe_fire_load(page);
                    }
                    };
                    let mut complete = complete;
                    complete();
                    if let Some(after) = after { after(); }
                });
            })
        };
        let ran = external.then_some(true);
        let fetcher = realm.module_fetcher();
        let fail_gen = fetcher.as_ref().map_or(0, |f| f.failed_fetches());
        let realm_weak = realm.downgrade();
        let started = match scope.load_module_graph(text, url) {
            Ok(Some(loaded)) => {
                let (fetched, failed) = (finish.clone(), finish.clone());
                let url = url.to_owned();
                let bindings = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
                // `load` at the element, right after the error report (see `fired`).
                let fire = {
                    let (element, bindings, fired) = (element.clone(), bindings.clone(), fired.clone());
                    Rc::new(move || {
                        if let (Some(element), Some(bindings)) = (&element, &bindings) {
                            if !fired.replace(true) {
                                bindings.unblock_rendering(element.node);
                                if let Some(ok) = ran {
                                    pyro_webapi::lifecycle::resource_loaded(bindings, element.node, ok);
                                }
                            }
                        }
                    })
                };
                let fire_parse_error = fire.clone();
                // The script runs as soon as its graph is ready, with no task
                // in between (one could deliver an event, an <object>'s load,
                // before the script's listener for it exists).
                let url_for_err = url.clone();
                let mod_amb = element.as_ref().zip(bindings.as_ref()).map(|(e, d)| d.node_ambient(e.node)).unwrap_or(0);
                scope.then(
                    loaded,
                    move |s, _v| {
                        let prev = pyro_runtime::ambient();
                        let set = prev == 0 && mod_amb != 0;
                        if set {
                            pyro_runtime::set_ambient(mod_amb);
                        }
                        run_module_graph(s, bindings.as_ref(), &url, fire);
                        if set {
                            pyro_runtime::set_ambient(prev);
                        }
                        fetched(ran)
                    },
                    move |s, e| {
                        // A graph that does not parse still runs: running it
                        // reports the error; one a fetch failed has no result.
                        // HTML "fetch the descendants of a module script": a network
                        // error has higher priority than a parse error, so wait for
                        // any in-flight descendant fetches to settle before reporting.
                        if module_graph_has_script(s, e) {
                            let finish_parse_error = {
                                let realm_weak = realm_weak.clone();
                                let url_for_err = url_for_err.clone();
                                let fire_parse_error = fire_parse_error.clone();
                                let failed = failed.clone();
                                let err = Persistent::new(s, e);
                                let fetcher = fetcher.clone();
                                move || {
                                    if fetcher.as_ref().is_some_and(|f| f.failed_fetches() != fail_gen) {
                                        failed(Some(false));
                                        return;
                                    }
                                    if let Some(r) = realm_weak.upgrade().filter(|r| !r.is_disposed()) {
                                        if let Ok(sc) = r.scope() {
                                            sc.report_module_exception(&JsError::thrown(err), &url_for_err);
                                        }
                                    }
                                    fire_parse_error();
                                    failed(ran);
                                }
                            };
                            if let Some(f) = fetcher.as_ref().filter(|f| f.busy() && f.failed_fetches() == fail_gen) {
                                f.when_idle(Box::new(finish_parse_error));
                            } else {
                                finish_parse_error();
                            }
                        } else {
                            failed(Some(false));
                        }
                    },
                )
            }
            Ok(None) => return self.execute_module_whole(page, text, url, deferred, element, ran, finish),
            Err(e) => Err(e),
        };
        if let Err(e) = started {
            scope.report_exception(&e);
            if let Some(element) = &element {
                self.script_ran(page, element, Some(false));
            }
            return false;
        }
        if let Some(mut l) = self.load_mut(page) {
            if deferred {
                l.awaiting_module = true;
            } else {
                l.async_pending += 1;
            }
        }
        true
    }

    /// `execute_module` without the engine's two steps (an older patched
    /// JavaScriptCore, the system framework): the graph's fetch and the
    /// evaluation are one promise. The script counts as run once the
    /// promise settles or, still pending, when no module fetch of the realm
    /// is in flight after a task (the engine requests imports from promise
    /// jobs, so then every import was loaded and the module evaluated up to
    /// its top-level await; an unrelated `import()` in flight delays it).
    /// The element gets `ran` on fulfillment and `error` on rejection.
    fn execute_module_whole(
        &mut self,
        page: FrameKey,
        text: &str,
        url: &str,
        deferred: bool,
        element: Option<Rc<ResourceNode>>,
        ran: Option<bool>,
        finish: Rc<dyn Fn(Option<bool>)>,
    ) -> bool {
        self.flush_pending_import_maps(page);
        let Some(realm) = self.main_realm(page) else { return false };
        let Ok(scope) = realm.scope() else { return false };
        let bindings = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        let prev_amb = pyro_runtime::ambient();
        let node_amb = if prev_amb == 0 {
            element.as_ref().zip(bindings.as_ref()).map(|(e, d)| d.node_ambient(e.node)).unwrap_or(0)
        } else {
            0
        };
        if node_amb != 0 {
            pyro_runtime::set_ambient(node_amb);
        }
        let evaluated = match &bindings {
            Some(dom) => dom.with_destructive_writes_ignored(|| scope.eval_module(text, url)),
            None => scope.eval_module(text, url),
        };
        if node_amb != 0 {
            pyro_runtime::set_ambient(prev_amb);
        }
        let promise = match evaluated {
            Ok(p) => p,
            Err(e) => {
                scope.report_exception(&e);
                if let Some(element) = &element {
                    self.script_ran(page, element, Some(false));
                }
                return false;
            }
        };
        let done = Rc::new(std::cell::Cell::new(false));
        let resume = {
            let done = done.clone();
            Rc::new(move |ok: bool| {
                if !done.replace(true) {
                    finish(if ok { ran } else { Some(false) });
                }
            })
        };
        let (ok, err) = (resume.clone(), resume.clone());
        let r = scope.then(
            promise,
            move |_s, _v| ok(true),
            move |s, e| {
                s.report_exception(&JsError::thrown(Persistent::new(s, e)));
                err(false)
            },
        );
        if let Err(e) = r {
            scope.report_exception(&e);
            return false;
        }
        if let Some(fetcher) = realm.module_fetcher() {
            graph_loaded(self.scheduler(), Rc::downgrade(&fetcher), done, Box::new(move || resume(true)));
        }
        if let Some(mut l) = self.load_mut(page) {
            if deferred {
                l.awaiting_module = true;
            } else {
                l.async_pending += 1;
            }
        }
        true
    }

    /// A script element has run (or failed): rendering is unblocked on it
    /// and it gets `event` (`Some(true)` load, `Some(false)` error).
    fn script_ran(&self, page: FrameKey, element: &ResourceNode, event: Option<bool>) {
        if let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
            bindings.unblock_rendering(element.node);
            if let Some(ok) = event {
                pyro_webapi::lifecycle::resource_loaded(&bindings, element.node, ok);
            }
        }
    }

    fn report_load_error(&mut self, page: FrameKey, error: &str) {
        let Some(realm) = self.main_realm(page) else { return };
        let Ok(scope) = realm.scope() else { return };
        pyro_webapi::lifecycle::report_diagnostic(
            &scope,
            &JsError::type_error(format!("Failed to load script: {error}")),
        );
    }

    /// A subresource failure the console reports (no `error` event at the Window).
    pub(crate) fn report_console_error(&mut self, page: FrameKey, error: &str) {
        let Some(realm) = self.main_realm(page) else { return };
        let Ok(scope) = realm.scope() else { return };
        pyro_webapi::lifecycle::report_diagnostic(&scope, &JsError::type_error(error.to_owned()));
    }
}

/// HTML "run a module script" for the graph `Browser::execute_module`
/// fetched for `url`: links and evaluates it (destructive writes ignored);
/// a link error and an evaluation error are reported upon the evaluation
/// promise's rejection, so after the microtasks the evaluation queued (it
/// runs inside a microtask, where they do not drain on return).
fn run_module_graph(scope: &pyro_js::Scope<'_>, bindings: Option<&Rc<pyro_webapi::PageDom>>, url: &str, reported_error: Rc<dyn Fn()>) {
    // Long Animation Frames: the module's evaluation (and the microtasks after it) settles on
    // the promise returned by `link_and_evaluate_module`, so finish the span when it settles.
    let span = Rc::new(RefCell::new(
        bindings.and_then(|dom| pyro_webapi::perf::script::OwnedModuleScriptSpan::begin(dom, url)),
    ));
    let evaluated = match bindings {
        Some(dom) => dom.with_destructive_writes_ignored(|| scope.link_and_evaluate_module(url)),
        None => scope.link_and_evaluate_module(url),
    };
    // `reported_error` (the script element's `load`) follows the report at once: another
    // script's report must not come between them.
    let thrown = reported_error.clone();
    let root_url_1 = url.to_owned();
    let root_url_2 = url.to_owned();
    let span_ok = span.clone();
    let span_err = span.clone();
    let report = move |s: &pyro_js::Scope<'_>, e: pyro_js::Value<'_>| {
        if let Some(sp) = span_err.borrow_mut().take() {
            sp.finish();
        }
        s.note_module_evaluation_error(e);
        s.report_module_exception(&JsError::thrown(Persistent::new(s, e)), &root_url_1);
        reported_error();
    };
    let reported = match evaluated {
        Ok(promise) => scope.then(
            promise,
            move |_s, _v| {
                if let Some(sp) = span_ok.borrow_mut().take() {
                    sp.finish();
                }
            },
            report,
        ),
        Err(JsError::Thrown(error)) => {
            // A microtask later, as a rejection would be reported.
            let span_thrown = span.clone();
            scope.then(
                scope.undefined(),
                move |s, _v| {
                    if let Some(sp) = span_thrown.borrow_mut().take() {
                        sp.finish();
                    }
                    s.note_module_evaluation_error(error.get(s));
                    s.report_module_exception(&JsError::Thrown(error), &root_url_2);
                    thrown();
                },
                |_s, _v| {},
            )
        }
        Err(e) => {
            if let Some(sp) = span.borrow_mut().take() {
                sp.finish();
            }
            Err(e)
        }
    };
    if let Err(e) = reported {
        scope.report_exception(&e);
    }
}

/// Whether a module graph whose load rejected with `error` still has a module
/// script, which runs and reports the error (HTML: the script's "error to
/// rethrow"), rather than none (a fetch failed: the element gets `error`):
/// a parse error; a module specifier that does not resolve; and the cached
/// evaluation error of a module an earlier script's evaluation reached
/// (`Scope::note_module_evaluation_error`), which the engine rejects with
/// again. A fetch failure is always a TypeError object, so any other thrown
/// value is an evaluation error too.
fn module_graph_has_script(scope: &pyro_js::Scope<'_>, error: pyro_js::Value<'_>) -> bool {
    let Some(object) = error.as_object() else { return true };
    if scope.is_module_evaluation_error(error) {
        return true;
    }
    let name = object.get_atom("name").ok().and_then(|n| n.as_string());
    match name.as_deref() {
        Some("SyntaxError") => true,
        Some("TypeError") => object
            .get_atom("message")
            .ok()
            .and_then(|m| m.as_string())
            // JavaScriptCore's resolution errors: a bare specifier without an import-map hit
            // (`Module specifier: x does not start with "/", "./", or "../".`) and an unknown
            // `with { type }` (`Import attribute type "x" is not valid`) both reject the graph
            // although no fetch failed: the module script reports them and then fires `load`.
            .is_some_and(|m| {
                m.starts_with("Failed to resolve module specifier")
                    || m.starts_with("Module specifier: ")
                    || m.starts_with("Import attribute type ")
            }),
        _ => false,
    }
}

/// Calls `then` in a later task in which `fetcher` has no fetch in flight,
/// unless `done` is set by then (see `Browser::execute_module`).
fn graph_loaded(
    sched: pyro_runtime::Scheduler<Browser>,
    fetcher: std::rc::Weak<dyn ModuleFetcher>,
    done: Rc<std::cell::Cell<bool>>,
    then: Box<dyn FnOnce()>,
) {
    let again = sched.clone();
    sched.post(TaskSource::Networking, move |_b| {
        let Some(f) = fetcher.upgrade() else { return };
        if done.get() {
            return;
        }
        if !f.busy() {
            then();
            return;
        }
        let weak = fetcher.clone();
        f.when_idle(Box::new(move || graph_loaded(again, weak, done, then)));
    });
}

/// Registers the import map of the script `info` in `scope`'s realm (HTML "register an import
/// map"); its problems go to the console or `error` reporting.
fn register_import_map(scope: &pyro_js::Scope<'_>, info: &pyro_dom::script::ScriptInfo, base: &str) -> bool {
    // (An import map with a `src` never gets here: `external_import_map_error` fires its `error`.)
    let resolved = scope.resolved_modules();
    let filtered = preprocess_import_map(&info.inline_text, base, &resolved);
    register_import_map_str(scope, filtered.as_deref().unwrap_or(&info.inline_text), base)
}

fn register_import_map_str(scope: &pyro_js::Scope<'_>, source: &str, base: &str) -> bool {
    match scope.add_import_map(source, base) {
        Ok(warnings) => {
            if let Ok(page) = pyro_webapi::target::page_of(scope) {
                pyro_webapi::css_modules::record_import_map(&page, source, base);
            }
            warnings.iter().for_each(|w| scope.console_warn(&format!("Import map: {w}")));
            true
        }
        Err(JsError::Unsupported(what)) => {
            if let Ok(page) = pyro_webapi::target::page_of(scope) {
                pyro_webapi::css_modules::record_import_map(&page, source, base);
            }
            scope.console_warn(&format!("Ignored <script type=\"importmap\">: {what}"));
            false
        }
        Err(e) => {
            scope.report_exception(&e);
            false
        }
    }
}

impl Browser {
    pub(crate) fn flush_pending_shadow_adopted(&mut self, page: FrameKey) {
        if self
            .doc(page)
            .is_some_and(|d| d.main_frame.page_dom.as_ref().is_some_and(|dom| dom.dom.borrow().has_pending_shadow_adopted()))
        {
            self.flush_pending_import_maps(page);
            if let Some(dom) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) {
                pyro_webapi::css_modules::drain_shadow_adopted(&dom);
            }
        }
    }

    pub(crate) fn fetch_css_module_for_shadow(&mut self, page: FrameKey, url: String) {
        let Some((bindings, loader_id, base)) = self.doc(page).and_then(|d| {
            let p = d.main_frame.page_dom.clone()?;
            Some((p, d.main_frame.loader_id.clone(), d.main_frame.base_url.clone()))
        }) else {
            return;
        };
        if bindings.is_disposed() || pyro_webapi::css_modules::has_css_module(&bindings, &url) {
            return;
        }
        let doc_id = bindings.document();
        let opts = ScriptFetch {
            module: Some(ModuleType::Css),
            referrer: Some(base),
            ..ScriptFetch::default()
        };
        let fetch_url = url.clone();
        self.fetch_imported_module(
            page,
            url,
            opts,
            Box::new(move |b, res| {
                if b.doc(page).is_none_or(|d| d.main_frame.loader_id != loader_id)
                    || bindings.is_disposed()
                    || bindings.document() != doc_id
                {
                    return;
                }
                match res {
                    Ok(text) => {
                        let response_base = b
                            .doc(page)
                            .and_then(|p| p.preloads.script_response_url(&fetch_url))
                            .unwrap_or_else(|| fetch_url.clone());
                        pyro_webapi::css_modules::complete_css_module(
                            &bindings,
                            &fetch_url,
                            &text,
                            Some(&response_base),
                        );
                    }
                    Err(_) => {
                        pyro_webapi::css_modules::fail_css_module(&bindings, &fetch_url);
                    }
                }
            }),
        );
    }
}

fn normalize_import_map_specifier(spec: &str, base: &url::Url) -> String {
    if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
        base.join(spec).map(|u| u.to_string()).unwrap_or_else(|_| spec.to_owned())
    } else if let Ok(u) = url::Url::parse(spec) {
        u.to_string()
    } else {
        spec.to_owned()
    }
}

/// Extracts static URL-like `import` / `export ... from` specifiers from an inline module script
/// and records their resolved URLs in the realm's resolved-module set.
fn record_inline_module_static_imports(scope: &pyro_js::Scope<'_>, source: &str, base: &str) {
    let Ok(base_url) = url::Url::parse(base) else { return };
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        // Skip comments.
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Look for `import` or `from` keyword followed by whitespace and a string literal.
        let kw_len = if bytes[i..].starts_with(b"import")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_' && bytes[i - 1] != b'$')
            && (i + 6 < len && (bytes[i + 6].is_ascii_whitespace() || bytes[i + 6] == b'\'' || bytes[i + 6] == b'"'))
        {
            6
        } else if bytes[i..].starts_with(b"from")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_' && bytes[i - 1] != b'$')
            && (i + 4 < len && (bytes[i + 4].is_ascii_whitespace() || bytes[i + 4] == b'\'' || bytes[i + 4] == b'"'))
        {
            4
        } else {
            i += 1;
            continue;
        };
        let mut j = i + kw_len;
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < len && (bytes[j] == b'\'' || bytes[j] == b'"') {
            let quote = bytes[j];
            j += 1;
            let start = j;
            while j < len && bytes[j] != quote && bytes[j] != b'\n' {
                if bytes[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            if j < len && bytes[j] == quote {
                let spec = &source[start..j];
                if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
                    if let Ok(resolved) = base_url.join(spec) {
                        scope.record_resolved_module(base.to_owned(), resolved.to_string());
                    }
                } else if let Ok(resolved) = url::Url::parse(spec) {
                    scope.record_resolved_module(base.to_owned(), resolved.to_string());
                }
                i = j + 1;
                continue;
            }
        }
        i += kw_len;
    }
}

fn import_map_key_matches_resolved(normalized_key: &str, resolved_url: &str) -> bool {
    normalized_key == resolved_url
        || (normalized_key.ends_with('/') && resolved_url.starts_with(normalized_key))
}

fn import_map_scope_matches_base(normalized_scope: &str, base_url: &str) -> bool {
    normalized_scope == base_url
        || (normalized_scope.ends_with('/') && base_url.starts_with(normalized_scope))
}

/// Returns true when `source` is a well-formed JSON object whose top-level `imports`/`scopes`
/// (if present) are objects, safe to coalesce with adjacent parser-inserted import maps.
fn can_buffer_import_map(source: &str) -> bool {
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(source) else {
        return false;
    };
    if let Some(imports) = root.get("imports") {
        let Some(map) = imports.as_object() else { return false };
        if !map.values().all(|v| v.is_string()) {
            return false;
        }
    }
    if let Some(scopes) = root.get("scopes") {
        let Some(map) = scopes.as_object() else { return false };
        for v in map.values() {
            let Some(inner) = v.as_object() else { return false };
            if !inner.values().all(|iv| iv.is_string()) {
                return false;
            }
        }
    }
    true
}

fn filter_import_map_object(
    root: &mut serde_json::Map<String, serde_json::Value>,
    base_url: &url::Url,
    resolved: &[(String, String)],
) -> bool {
    let mut changed = false;

    if !resolved.is_empty() {
        if let Some(serde_json::Value::Object(imports)) = root.get_mut("imports") {
            let before = imports.len();
            imports.retain(|k, _| {
                let norm = normalize_import_map_specifier(k, base_url);
                !resolved.iter().any(|(_, res_spec)| import_map_key_matches_resolved(&norm, res_spec))
            });
            if imports.len() != before {
                changed = true;
            }
        }
    }

    if let Some(serde_json::Value::Object(scopes)) = root.get_mut("scopes") {
        let before_scopes = scopes.len();
        scopes.retain(|scope_key, scope_val| {
            let Some(scope_map) = scope_val.as_object_mut() else {
                return true;
            };
            if !resolved.is_empty() {
                if let Ok(norm_scope) = base_url.join(scope_key).map(|u| u.to_string()) {
                    let before = scope_map.len();
                    scope_map.retain(|k, _| {
                        let norm = normalize_import_map_specifier(k, base_url);
                        !resolved.iter().any(|(res_base, res_spec)| {
                            import_map_scope_matches_base(&norm_scope, res_base)
                                && import_map_key_matches_resolved(&norm, res_spec)
                        })
                    });
                    if scope_map.len() != before {
                        changed = true;
                    }
                }
            }
            !scope_map.is_empty()
        });
        if scopes.len() != before_scopes {
            changed = true;
        }
    }

    changed
}

/// Preprocesses an import map JSON string before passing it to JSC:
/// 1. Drops rules that would override entries already in `resolved_modules` (HTML "merge existing
///    and new import maps", covering modules resolved before the first import map).
/// 2. Strips empty `{}` scopes so JSC's scope sort cannot misorder nested scopes.
fn preprocess_import_map(source: &str, base: &str, resolved: &[(String, String)]) -> Option<String> {
    let mut root = match serde_json::from_str::<serde_json::Value>(source) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => return None,
    };
    let base_url = url::Url::parse(base).ok()?;
    if !filter_import_map_object(&mut root, &base_url, resolved) {
        return None;
    }
    serde_json::to_string(&serde_json::Value::Object(root)).ok()
}

/// Merges multiple buffered import maps into a single import map JSON object so JSC sorts all
/// scopes in one pass (earlier maps' entries take precedence on conflict).
fn merge_pending_import_maps(
    pending: &[(String, String)],
    resolved: &[(String, String)],
) -> Option<(String, String)> {
    let mut merged_imports = serde_json::Map::new();
    let mut merged_scopes: std::collections::BTreeMap<String, serde_json::Map<String, serde_json::Value>> =
        std::collections::BTreeMap::new();
    let last_base = pending.last()?.1.clone();

    for (source, base) in pending {
        let base_url = url::Url::parse(base).ok()?;
        let serde_json::Value::Object(mut root) = serde_json::from_str::<serde_json::Value>(source).ok()? else {
            return None;
        };
        let _ = filter_import_map_object(&mut root, &base_url, resolved);
        if let Some(serde_json::Value::Object(imports)) = root.get("imports") {
            for (k, v) in imports {
                let norm_k = normalize_import_map_specifier(k, &base_url);
                let norm_v = v
                    .as_str()
                    .and_then(|s| {
                        if s.starts_with('/') || s.starts_with("./") || s.starts_with("../") {
                            base_url.join(s).ok().map(|u| serde_json::Value::String(u.to_string()))
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| v.clone());
                merged_imports.entry(norm_k).or_insert(norm_v);
            }
        }
        if let Some(serde_json::Value::Object(scopes)) = root.get("scopes") {
            for (scope_k, scope_v) in scopes {
                let Some(scope_map) = scope_v.as_object() else { continue };
                if scope_map.is_empty() {
                    continue;
                }
                let Ok(norm_scope) = base_url.join(scope_k).map(|u| u.to_string()) else {
                    continue;
                };
                let entry = merged_scopes.entry(norm_scope).or_default();
                for (k, v) in scope_map {
                    let norm_k = normalize_import_map_specifier(k, &base_url);
                    let norm_v = v
                        .as_str()
                        .and_then(|s| {
                            if s.starts_with('/') || s.starts_with("./") || s.starts_with("../") {
                                base_url.join(s).ok().map(|u| serde_json::Value::String(u.to_string()))
                            } else {
                                None
                            }
                        })
                        .unwrap_or_else(|| v.clone());
                    entry.entry(norm_k).or_insert(norm_v);
                }
            }
        }
    }

    let mut out = serde_json::Map::new();
    if !merged_imports.is_empty() {
        out.insert("imports".to_owned(), serde_json::Value::Object(merged_imports));
    }
    if !merged_scopes.is_empty() {
        let mut scopes_obj = serde_json::Map::new();
        for (k, v) in merged_scopes {
            if !v.is_empty() {
                scopes_obj.insert(k, serde_json::Value::Object(v));
            }
        }
        if !scopes_obj.is_empty() {
            out.insert("scopes".to_owned(), serde_json::Value::Object(scopes_obj));
        }
    }
    Some((serde_json::to_string(&serde_json::Value::Object(out)).ok()?, last_base))
}

/// "Prepare the script element" for a script the parser did not insert
/// (`PageHooks::script_connected`, a post-connection step), before the DOM
/// call that connected it (or gave it its text or `src`) returns: an inline
/// classic script executes here. External scripts, modules and import maps
/// need the loader: they are prepared here too (already started, with what
/// prepare saw stashed in the DOM) and their `ResourceKind::Script` resource
/// event has `Browser::script_event` start them, so a script removed, moved
/// or stripped of its `src` by the inserting script still runs as prepared.
pub(crate) fn prepare_inserted_script(
    frame: &crate::Frame,
    frame_key: FrameKey,
    node: NodeId,
    sched: &pyro_runtime::Scheduler<Browser>,
) {
    if frame.sandbox.scripts_disabled {
        return;
    }
    let (Some(bindings), Some(realm)) = (frame.page_dom.clone(), frame.main_realm().cloned()) else { return };
    // What prepare does with the script, unless it returns first.
    let eligible = |dom: &pyro_dom::Dom| -> Option<pyro_dom::script::ScriptInfo> {
        let info = dom.script_info(node).ok()?;
        if info.already_started || info.parser_inserted || !dom.is_connected(node).unwrap_or(false) {
            return None;
        }
        // (An empty inline script is dropped below, after Trusted Types' "prepare the script
        // text": the default policy may make it non-empty.)
        if info.kind == ScriptKind::Data {
            return None;
        }
        Some(info)
    };
    // Script never runs under a DOM borrow: a held one defers to the drain.
    let Some(mut info) = bindings.dom.try_borrow().ok().and_then(|dom| eligible(&dom)) else { return };
    // Trusted Types "prepare the script text": a source text that is not the script's
    // [[ScriptText]] goes through the default policy, which may run script (no DOM borrow).
    if pyro_webapi::trusted_types::script_source_unverified(&bindings, node, &info.inline_text) {
        let checked = std::mem::take(&mut info.inline_text);
        let source =
            realm.scope().ok().and_then(|scope| pyro_webapi::trusted_types::script_source(&scope, &bindings, node, &checked));
        let Ok(mut dom) = bindings.dom.try_borrow_mut() else { return };
        // What the policy changed counts: the script is taken as it is now.
        let Some(fresh) = eligible(&dom) else { return };
        if fresh.inline_text != checked {
            // Its text changed while the policy ran: that change prepares it again.
            return;
        }
        match source {
            Some(source) => {
                info = fresh;
                info.inline_text = source;
                // The policy made it empty: prepare returns on an empty source text BEFORE it sets
                // "already started", so a later text set can still run the script. Stashed as a
                // data block, as the rejection below, so the resource event its insertion queued
                // does not ask the policy again.
                if info.src.is_none() && info.inline_text.is_empty() {
                    info.kind = ScriptKind::Data;
                    let _ = dom.stash_prepared_script(node, info, bindings.document());
                    return;
                }
            }
            None => {
                // Not prepared (nor started). The resource event its insertion queued finds it
                // stashed as a data block, so `Browser::script_event` does not ask the policy
                // (and report the violation) again.
                let mut rejected = fresh;
                rejected.kind = ScriptKind::Data;
                let _ = dom.stash_prepared_script(node, rejected, bindings.document());
                return;
            }
        }
    }
    // Prepare: no `src` and an empty source text (the default policy did not run for it).
    if info.src.is_none() && info.inline_text.is_empty() {
        return;
    }
    let (text, line, base_url) = {
        let Ok(mut dom) = bindings.dom.try_borrow_mut() else { return };
        let _ = dom.mark_script_started(node);
        let base = dom
            .node_document(node)
            .ok()
            .and_then(|doc| dom.document_base_url(doc).ok().map(str::to_owned))
            .unwrap_or_else(|| frame.base_url.clone());
        // An inline import map is registered as the script is prepared, before the inserting call
        // returns (HTML "prepare the script element": "register an import map"): an `import()`
        // right after the insertion already sees it. Its CSP inline check is the other scripts'.
        if info.src.is_none() && info.kind == ScriptKind::ImportMap {
            drop(dom);
            let nonce = pyro_webapi::csp::element_nonce(&bindings, node);
            if !pyro_webapi::csp::inserted_script_allowed(&bindings, &nonce, &info.inline_text, node) {
                return;
            }
            if let Ok(scope) = realm.scope() {
                if register_import_map(&scope, &info, &base) {
                    let key = frame_key;
                    let text = info.inline_text.clone();
                    sched.post(TaskSource::Networking, move |b| {
                        if let Some(mut doc) = b.doc_mut(key) {
                            doc.preloads.merge_import_map_integrity(&text, &base);
                        }
                    });
                }
            }
            return;
        }
        if info.src.is_some() || info.kind != ScriptKind::Classic || info.nomodule {
            let empty_src = info
                .src
                .as_deref()
                .is_some_and(|s| s.is_empty());
            if empty_src
                && matches!(info.kind, ScriptKind::Classic | ScriptKind::Module | ScriptKind::ImportMap)
                && !info.nomodule
            {
                let _ = dom.add_ref(node);
                drop(dom);
                let b = bindings.clone();
                sched.post(TaskSource::DomManipulation, move |_| {
                    pyro_webapi::lifecycle::resource_loaded(&b, node, false);
                    let _ = b.dom.borrow_mut().release(node);
                });
                return;
            }
            let document = bindings.document();
            let _ = dom.stash_prepared_script(node, info, document);
            return;
        }
        (info.inline_text, i32::try_from(info.start_line).unwrap_or(i32::MAX), base)
    };
    // CSP `script-src-elem` (its nonce, a hash of its text, 'unsafe-inline'; 'strict-dynamic'
    // trusts a script-inserted script): blocked, it does not run (no event; the violation at the
    // element).
    let nonce = pyro_webapi::csp::element_nonce(&bindings, node);
    if !pyro_webapi::csp::inserted_script_allowed(&bindings, &nonce, &text, node) {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    let outer = bindings.current_script();
    bindings.set_executing_classic_script(node);
    pyro_webapi::trusted_types::sync_compile_strings(&scope, &bindings);
    let span = pyro_webapi::perf::script::ScriptSpan::begin(
        &bindings,
        &scope,
        pyro_webapi::perf::script::ScriptKind::ClassicScript,
        pyro_webapi::perf::script::Invoker::Url(&frame.base_url),
        None,
    );
    realm.reenter_native_callback_hook(|| {
        if let Err(e) = scope.eval(&text, Some(&base_url), line) {
            scope.report_exception_with_source(&e, Some(&base_url), Some(line.max(1) as u32));
        }
    });
    drop(span);
    bindings.set_current_script(outer);
}

impl Browser {
    /// Registry identity of an inline module script whose base URL is `base`,
    /// the document base URL when it was prepared (`pyro_js`
    /// `Scope::inline_module_identity`): its `import.meta.url` and the
    /// referrer of its imports are `base`, fragment and all.
    fn inline_module_identity(&self, page: FrameKey, base: &str, tag: &str) -> String {
        let realm = self.main_realm(page);
        match realm.as_ref().and_then(|r| r.scope().ok()) {
            Some(scope) => scope.inline_module_identity(base, tag),
            None => format!("{}#inline-module-{tag}", base.split('#').next().unwrap_or(base)),
        }
    }

    /// [`Browser::inline_module_identity`] for an inline module the parser
    /// did not reach (script-inserted or written). Node indices are reused
    /// after DOM garbage collection, so the tag is a process-wide sequence
    /// under a prefix the parser's tags (`N`) never use.
    fn dynamic_inline_module_identity(&self, page: FrameKey, base: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        self.inline_module_identity(page, base, &format!("dyn-{n}"))
    }
}

pub(crate) fn install_module_fetcher(sched: pyro_runtime::Scheduler<Browser>, page: FrameKey, realm: &Realm) {
    realm.set_module_fetcher(Some(Rc::new(PageModuleFetcher {
        page,
        sched,
        fetches: Rc::default(),
        worklet_credentials: None,
        worklet_referrer_policy: None,
        worklet_modules: None,
        typed_in_flight: Rc::default(),
    })));
}

/// The download's file name: the `download` attribute without path
/// separators, else the URL's last path segment, else "download".
fn suggested_filename(attribute: &str, url: &str) -> String {
    let clean = |name: &str| -> String {
        let name: String = name.chars().map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c }).collect();
        let name = name.trim().trim_matches('.').to_owned();
        name
    };
    let from_attribute = clean(attribute);
    if !from_attribute.is_empty() {
        return from_attribute;
    }
    if !url.starts_with("blob:") && !url.starts_with("data:") {
        if let Some(segment) = url::Url::parse(url).ok().and_then(|u| u.path_segments()?.next_back().map(str::to_owned))
        {
            let segment = clean(&segment);
            if !segment.is_empty() {
                return segment;
            }
        }
    }
    "download".into()
}

/// Whether a Content-Disposition value has the `attachment` type.
/// HTML "run a classic script" for a script the parser or the loader runs: the exception is
/// reported (step 7.3, the `error` event) BEFORE "clean up after running script" (step 7.2's
/// microtask checkpoint). JavaScriptCore checkpoints when the outermost call returns, so the
/// evaluation and the report share one script frame ([`pyro_js::Scope::in_script_frame`]); a
/// microtask the script queued then runs after the `error` listeners. WPT
/// html/semantics/scripting-1/the-script-element/microtasks/evaluation-order-1.
fn eval_and_report(scope: &pyro_js::Scope<'_>, text: &str, url: &str, line: i32) {
    let (source, name) = (text.to_owned(), url.to_owned());
    let fallback_line = Some(line.max(1) as u32);
    let ran = scope.in_script_frame(move |s| {
        if let Err(e) = s.eval(&source, Some(&name), line) {
            s.report_exception_with_source(&e, Some(&name), fallback_line);
        }
    });
    if ran.is_err() {
        if let Err(e) = scope.eval(text, Some(url), line) {
            scope.report_exception_with_source(&e, Some(url), fallback_line);
        }
    }
}

/// An inline module script's source text placed at its document line: the engine numbers a module's
/// lines from 1, so the lines before the script's own are blank ones (columns are kept; WPT
/// html/semantics/scripting-1/the-script-element/module/evaluation-error-5 reports the document line).
/// The engine puts its `import.meta.url = ...;` line ahead of the text
/// (`pyro_js::realm::module_prefix`, one line of its own), which is line 1 of what it numbers:
/// that line stands for one of the blank ones. A script on the document's first line has none to
/// give up and is numbered one line late.
fn at_start_line(text: &str, start_line: u32) -> String {
    // (The padding is marked, so that the CDP Debugger shows the script's own text.)
    pyro_js::pad_inline_module(text, start_line.saturating_sub(2).min(1_000_000) as usize)
}

fn is_attachment(value: &str) -> bool {
    value.split(';').next().is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"))
}

/// The file name of a Content-Disposition value (RFC 6266): `filename*`
/// (RFC 8187 `charset'lang'pct-encoded`, UTF-8 or ISO-8859-1) wins over
/// `filename` (token or quoted-string).
fn disposition_filename(value: &str) -> Option<String> {
    let mut plain = None;
    let mut extended = None;
    let mut rest = value.split_once(';').map(|(_, r)| r)?;
    while !rest.trim().is_empty() {
        let (name, after) = rest.split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        let after = after.trim_start();
        let (val, next) = if let Some(quoted) = after.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = quoted.char_indices();
            let mut end = quoted.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, n)) = chars.next() {
                            out.push(n);
                        }
                    }
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    c => out.push(c),
                }
            }
            let next = quoted[end..].split_once(';').map_or("", |(_, r)| r);
            (out, next)
        } else {
            let (v, next) = after.split_once(';').unwrap_or((after, ""));
            (v.trim().to_owned(), next)
        };
        match name.as_str() {
            "filename*" => {
                let mut parts = val.splitn(3, '\'');
                if let (Some(charset), Some(_lang), Some(encoded)) = (parts.next(), parts.next(), parts.next()) {
                    let bytes: Vec<u8> = percent_encoding::percent_decode_str(encoded).collect();
                    extended = if charset.eq_ignore_ascii_case("utf-8") {
                        String::from_utf8(bytes).ok()
                    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
                        Some(bytes.iter().map(|&b| b as char).collect())
                    } else {
                        None
                    };
                }
            }
            "filename" => plain = Some(val),
            _ => {}
        }
        rest = next;
    }
    extended.or(plain).filter(|n| !n.is_empty())
}

#[cfg(test)]
mod inline_module_line_tests {
    use super::at_start_line;

    /// The engine's `import.meta.url = ...;` line is line 1 of an inline module, so the text of a
    /// script on document line N follows N - 2 blank lines (the first script line is then line N).
    #[test]
    fn an_inline_module_is_numbered_at_its_document_line() {
        let padded = at_start_line("a", 16);
        assert_eq!(padded.matches('\n').count(), 14);
        assert!(padded.ends_with("\na"));
        assert_eq!(&padded[pyro_js::inline_module_padding(&padded)..], "a");
        assert_eq!(at_start_line("a", 2), "a");
        assert_eq!(at_start_line("a", 1), "a");
        assert_eq!(at_start_line("a", 0), "a");
    }
}

#[cfg(test)]
mod disposition_tests {
    /// `X-Frame-Options` value lists (WPT x-frame-options/{multiple,get-decode-split,invalid}.html).
    #[test]
    fn x_frame_options_values() {
        use super::{frame_options, FrameOptions::*};
        assert_eq!(frame_options("DENY"), Deny);
        assert_eq!(frame_options("  denY "), Deny);
        assert_eq!(frame_options("sameOriGin"), SameOrigin);
        assert_eq!(frame_options("SAMEORIGIN, sameorigin"), SameOrigin);
        assert_eq!(frame_options("SAMEORIGIN, DENY"), Deny);
        assert_eq!(frame_options("SAMEORIGIN, "), Deny);
        assert_eq!(frame_options(",SAMEORIGIN,,DENY,"), Deny);
        assert_eq!(frame_options("ALLOWALL, INVALID"), Deny);
        assert_eq!(frame_options("INVALID, INVALID"), Allow);
        assert_eq!(frame_options("INVALID, "), Allow);
        assert_eq!(frame_options("ALLOWALL"), Allow);
        assert_eq!(frame_options("\"DENY\""), Allow);
        assert_eq!(frame_options("ALLOW-FROM https://example.com/"), Allow);
        assert_eq!(frame_options("\u{b}DENY"), Allow);
    }

    /// The decision of `X-Frame-Options` over the frame chain (reviewer findings: substring match of
    /// `frame-ancestors`, a truncated chain, an unparsable URL).
    #[test]
    fn x_frame_options_decision() {
        fn blocks(value: &str, url: &str, csp: Option<&str>, chain: Option<Vec<Option<url::Url>>>) -> bool {
            super::x_frame_options_blocks(value, url, csp, chain.as_deref())
        }
        let u = |s: &str| Some(url::Url::parse(s).unwrap());
        let a = "http://a.test:8000/p";
        // DENY with a CSP that only MENTIONS frame-ancestors (report-uri path, a host) still blocks;
        // a real enforced directive supersedes it; a report-only one does not.
        assert!(blocks("DENY", a, Some("report-uri /frame-ancestors-report\n"), Some(vec![u("http://a.test:8000/")])));
        assert!(blocks("DENY", a, Some("connect-src https://frame-ancestors.example\n"), Some(vec![])));
        assert!(!blocks("DENY", a, Some("frame-ancestors 'self'\n"), Some(vec![])));
        assert!(!blocks("DENY", a, Some("default-src 'none', Frame-Ancestors *\n"), Some(vec![])));
        assert!(blocks("DENY", a, Some("\nframe-ancestors *"), Some(vec![])));
        // SAMEORIGIN: every ancestor up to the top must be the response's origin.
        let same = || Some(vec![u("http://a.test:8000/"), u("http://a.test:8000/")]);
        assert!(!blocks("SAMEORIGIN", a, None, same()));
        // A -> B -> A: the middle ancestor differs from the response's origin.
        assert!(blocks("SAMEORIGIN", a, None, Some(vec![u("http://b.test:8000/"), u("http://a.test:8000/")])));
        // An opaque (sandboxed) parent, an unreadable chain and an unparsable response URL block.
        assert!(blocks("SAMEORIGIN", a, None, Some(vec![None])));
        assert!(blocks("SAMEORIGIN", a, None, None));
        assert!(blocks("SAMEORIGIN", "not a url", None, same()));
        assert!(blocks("DENY", "not a url", None, same()));
        // No header value that restricts: nothing blocks, whatever the chain.
        assert!(!blocks("ALLOWALL", "not a url", None, None));
        // Local-scheme responses are not governed.
        assert!(!blocks("DENY", "data:text/html,x", None, Some(vec![])));
    }

    /// Subresource Integrity refuses an opaque response (a no-cors request whose redirect chain
    /// went through another origin) though it ends at the document's own origin and its digest
    /// matches: opacity was read off the final URL.
    #[test]
    fn integrity_refuses_an_opaque_response_that_ends_at_the_documents_origin() {
        let body = b"body".to_vec();
        let integrity = pyro_webapi::sri::sha256_expression(&body);
        use super::{integrity_error, Resource};
        let resource = |opaque| Resource {
            url: "http://site.test/a.js".into(),
            status: 200,
            mime: "text/javascript".into(),
            charset: None,
            multipart_boundary: None,
            body: body.clone().into(),
            immutable_local: false,
            content_disposition: None,
            header_csp: None,
            allow_csp_from: None,
            refresh: None,
            content_language: None, content_dpr: None,
            last_modified: None,
            reporting_endpoints: None, permissions_policy: None,
            connection_allowlist: None,
            link_fetches: Vec::new(),
            integrity_headers: None, integrity_policy: None,
            x_frame_options: None,
            allow_connection_allowlist_from: None,
            dictionary_links: Vec::new(),
            speculation_rules: Vec::new(),
            no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
            referrer_policy: None,
            origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
            embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
            embedder_reporting: Default::default(),
            coop: Vec::new(),
            sent_referrer: None,
            timing: None,
            partial: None,
            nosniff: false,
            opaque,
            cors_same_origin: false,
        };
        assert!(integrity_error(&resource(false), Some(&integrity), false, "http://site.test").is_none());
        assert!(integrity_error(&resource(true), Some(&integrity), false, "http://site.test").is_some());
    }

    /// A response whose CSP `sandbox` has no `allow-same-origin` is a document of an opaque origin:
    /// it matches no origin for COOP, so it leaves the group of a same-origin opener.
    #[test]
    fn coop_response_of_a_csp_sandboxed_document_is_opaque() {
        use super::{coop_requires_switch, coop_response, CoopValue};
        let url = pyro_net::Url::parse("https://a.test/x").unwrap();
        let mut headers = pyro_net::http::HeaderMap::new();
        headers.insert("cross-origin-opener-policy", "same-origin".parse().unwrap());
        let plain = coop_response(&headers, &url, false);
        assert_eq!(plain.origin, "https://a.test");
        headers.insert("content-security-policy", "sandbox allow-scripts".parse().unwrap());
        let sandboxed = coop_response(&headers, &url, false);
        assert_eq!(sandboxed.origin, "null");
        assert!(!coop_requires_switch(false, CoopValue::SameOrigin, "https://a.test", plain.enforced.value, &plain.origin));
        assert!(coop_requires_switch(false, CoopValue::SameOrigin, "https://a.test", sandboxed.enforced.value, &sandboxed.origin));
        headers.insert("content-security-policy", "sandbox allow-scripts allow-same-origin".parse().unwrap());
        assert_eq!(coop_response(&headers, &url, false).origin, "https://a.test");
    }

    use super::{disposition_filename, is_attachment, suggested_filename};

    #[test]
    fn content_disposition_names() {
        assert!(is_attachment("attachment"));
        assert!(is_attachment(" Attachment ; filename=a.txt"));
        assert!(!is_attachment("inline; filename=a.txt"));
        assert_eq!(disposition_filename("attachment"), None);
        assert_eq!(disposition_filename("attachment; filename=plain.csv").as_deref(), Some("plain.csv"));
        assert_eq!(
            disposition_filename(r#"attachment; filename="a \"q\" b;c.txt"; size=3"#).as_deref(),
            Some(r#"a "q" b;c.txt"#)
        );
        // filename* wins regardless of order.
        assert_eq!(
            disposition_filename("attachment; filename*=UTF-8''r%C3%A9port.xlsx; filename=\"report.xlsx\"").as_deref(),
            Some("réport.xlsx")
        );
        assert_eq!(disposition_filename("attachment; filename*=iso-8859-1'en'%E9t%E9.txt").as_deref(), Some("été.txt"));
        // Unknown charset: fall back to filename.
        assert_eq!(disposition_filename("attachment; filename*=x-weird''a; filename=b").as_deref(), Some("b"));
        assert_eq!(suggested_filename("../../etc/passwd", "http://h/x"), "_.._etc_passwd");
        assert_eq!(suggested_filename("", "http://h/dir/file.pdf?x=1"), "file.pdf");
        assert_eq!(suggested_filename("", "blob:http://h/uuid"), "download");
    }
}

/// A local-scheme URL for CSP inheritance (CSP3 § 4.2.1): `blob:`, `data:`, about:blank, about:srcdoc.
pub(crate) fn is_local_scheme(url: &str) -> bool {
    let bare = url.split(['?', '#']).next().unwrap_or(url);
    let scheme = bare.split(':').next().unwrap_or("").to_ascii_lowercase();
    matches!(scheme.as_str(), "blob" | "data") || bare.eq_ignore_ascii_case("about:blank") || bare.eq_ignore_ascii_case("about:srcdoc")
}

#[cfg(test)]
mod js_profiling_policy_tests {
    use super::js_profiling_policy;

    fn allowed_in(lines: &[&str]) -> bool {
        let mut headers = http::HeaderMap::new();
        for line in lines {
            headers.append("document-policy", line.parse().unwrap());
        }
        js_profiling_policy(&headers)
    }

    fn allowed(value: &str) -> bool {
        allowed_in(&[value])
    }

    #[test]
    fn document_policy_js_profiling() {
        assert!(!js_profiling_policy(&http::HeaderMap::new()));
        assert!(allowed("js-profiling"));
        assert!(allowed("js-profiling=?1"));
        assert!(allowed("force-load-at-top, js-profiling"));
        assert!(allowed("js-profiling;report-to=x"));
        assert!(!allowed("js-profiling=?0"));
        assert!(!allowed("no-js-profiling"));
        assert!(!allowed("force-load-at-top"));
        assert!(!allowed(""));
    }

    #[test]
    fn a_value_of_another_type_invalidates_the_header() {
        assert!(!allowed("js-profiling=garbage"));
        assert!(!allowed("js-profiling=1"));
        assert!(!allowed("js-profiling=\"?1\""));
        assert!(!allowed("js-profiling, js-profiling=garbage"));
        assert!(!allowed("no-js-profiling=?1"));
        // The configuration point: eager and lazy are valid and allow profiling, anything else is not.
        assert!(allowed("js-profiling-mode=eager"));
        assert!(allowed("js-profiling-mode=lazy"));
        assert!(!allowed("js-profiling-mode=unknown"));
        assert!(!allowed("js-profiling-mode=\"eager\""));
        assert!(!allowed("js-profiling, js-profiling-mode=unknown"));
    }

    #[test]
    fn splits_members_outside_quoted_strings() {
        // The comma and the key-like text belong to another feature's string, not to the dictionary.
        assert!(allowed("other=\"a, js-profiling=?0\", js-profiling"));
        assert!(!allowed("other=\"a, js-profiling\""));
        assert!(allowed("other=\"say \\\"hi, there\\\"\", js-profiling"));
        // An unterminated string, an empty member and a key in capitals do not parse: nothing is allowed.
        assert!(!allowed("other=\"x, js-profiling"));
        assert!(!allowed("js-profiling,, other"));
        assert!(!allowed("JS-Profiling"));
    }

    #[test]
    fn header_lines_are_one_dictionary_and_the_later_member_wins() {
        assert!(allowed_in(&["force-load-at-top", "js-profiling"]));
        assert!(!allowed_in(&["js-profiling", "js-profiling=?0"]));
        assert!(allowed_in(&["js-profiling=?0", "js-profiling"]));
        // One bad line spoils the lot.
        assert!(!allowed_in(&["js-profiling", "js-profiling-mode=unknown"]));
        assert!(!allowed_in(&["js-profiling", "x=\"unterminated"]));
    }
}

#[cfg(test)]
mod view_transition_chain_tests {
    use super::{view_transition_chain_allowed, CoopResponse};

    fn hop(origin: &str) -> CoopResponse {
        CoopResponse { origin: origin.into(), ..Default::default() }
    }

    #[test]
    fn empty_hop_list_is_no_evidence_of_a_same_origin_chain() {
        assert!(!view_transition_chain_allowed(&[], "http://a.test", false));
    }

    #[test]
    fn a_chain_that_left_the_origin_hands_nothing_over() {
        let chain = [hop("http://a.test"), hop("http://b.test"), hop("http://a.test")];
        assert!(!view_transition_chain_allowed(&chain, "http://a.test", false));
        assert!(view_transition_chain_allowed(&[hop("http://a.test"), hop("http://a.test")], "http://a.test", false));
    }

    #[test]
    fn a_browsing_context_group_switch_hands_nothing_over() {
        assert!(!view_transition_chain_allowed(&[hop("http://a.test")], "http://a.test", true));
    }
}
