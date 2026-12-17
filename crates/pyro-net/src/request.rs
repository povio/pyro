//! Request/response data model shared by the loader, fetch/XHR bindings and
//! the CDP Network/Fetch domains.

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use url::Url;

/// Request id, unique per `NetClient` (each context client counts from 1). Also used as CDP `Network.requestId` and as
/// `Fetch.requestPaused.networkId`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub u64);

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Fetch "destination" / CDP resource type.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    Document,
    Iframe,
    Script,
    /// A dedicated worker's main script.
    Worker,
    /// A shared worker's main script.
    SharedWorker,
    /// A service worker's script (registration and update).
    ServiceWorker,
    Style,
    /// A JSON module script (`import ... with { type: "json" }`).
    Json,
    /// A text module script (`import ... with { type: "text" }`).
    Text,
    Image,
    /// An `<audio>` element's resource.
    Audio,
    /// A `<video>` element's resource.
    Video,
    Track,
    Font,
    Xhr,
    Fetch,
    EventSource,
    WebSocket,
    /// `navigator.sendBeacon`.
    Beacon,
    /// `<link rel=compression-dictionary>` (`Sec-Fetch-Dest: empty`).
    CompressionDictionary,
    /// A `Speculation-Rules` header's rule set (`Sec-Fetch-Dest: speculationrules`, CORS mode).
    SpeculationRules,
    /// A `<script type="webbundle">` bundle fetch (`Sec-Fetch-Dest: webbundle`, CORS mode).
    WebBundle,
    /// `<link rel=prefetch>` (sends the navigation `Accept` header).
    Prefetch,
    /// An `<object>` element's resource, or the document it shows (`Sec-Fetch-Dest: object`, and
    /// `Sec-Fetch-Mode: navigate`: Chrome treats it as a navigation of a nested context).
    Object,
    /// An `<embed>` element's resource (`Sec-Fetch-Dest: embed`, mode `navigate`).
    Embed,
    /// A CSP or Reporting API report (`Sec-Fetch-Dest: report`).
    Report,
    /// `audioWorklet.addModule()` (`Sec-Fetch-Dest: audioworklet`, CORS mode).
    AudioWorklet,
    /// `CSS.paintWorklet.addModule()` (`Sec-Fetch-Dest: paintworklet`, CORS mode).
    PaintWorklet,
    /// A FedCM request the browser makes for an identity provider (`Sec-Fetch-Dest: webidentity`): the
    /// well-known file, config, accounts, client metadata, ID assertion and disconnect endpoints.
    WebIdentity,
    Other,
}

impl Destination {
    /// Fetch "script-like" (the destinations Pyro has of it): a response to
    /// one is blocked by nosniff or an audio/image/video/CSV MIME type.
    pub fn is_script_like(self) -> bool {
        matches!(
            self,
            Destination::Script | Destination::Worker | Destination::SharedWorker | Destination::ServiceWorker
        )
    }

    /// The destinations whose opaque (`no-cors`, cross-origin) responses are subject to Opaque
    /// Response Blocking (`crate::orb`): what a page consumes as a script, style sheet, image,
    /// media element, `<link rel=prefetch>`, and a `no-cors` `fetch()` (its blocked response is an
    /// opaque one with an empty body, not an error: see `client::orb_neuters`). Not navigations,
    /// workers' own scripts, beacons and reports (their response is never observable).
    pub fn is_orb_checked(self) -> bool {
        matches!(
            self,
            Destination::Script
                | Destination::Style
                | Destination::Image
                | Destination::Audio
                | Destination::Video
                | Destination::Fetch
                | Destination::Prefetch
        )
    }

    /// CDP `Network.ResourceType` name.
    pub fn cdp_type(self) -> &'static str {
        match self {
            Destination::Document | Destination::Iframe => "Document",
            // A JSON module script is still a script resource.
            Destination::Script
            | Destination::Worker
            | Destination::SharedWorker
            | Destination::ServiceWorker
            | Destination::Json
            | Destination::Text => "Script",
            Destination::Style => "Stylesheet",
            Destination::Image => "Image",
            Destination::Audio | Destination::Video => "Media",
            Destination::Track => "TextTrack",
            Destination::Font => "Font",
            Destination::Xhr => "XHR",
            Destination::Fetch => "Fetch",
            Destination::EventSource => "EventSource",
            Destination::WebSocket => "WebSocket",
            Destination::Beacon | Destination::Report => "Ping",
            Destination::WebIdentity => "FedCM",
            Destination::CompressionDictionary
            | Destination::SpeculationRules
            | Destination::WebBundle
            | Destination::Object
            | Destination::Embed
            | Destination::AudioWorklet
            | Destination::PaintWorklet
            | Destination::Prefetch
            | Destination::Other => "Other",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RequestMode {
    Navigate,
    SameOrigin,
    NoCors,
    Cors,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Credentials {
    Omit,
    SameOrigin,
    Include,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RedirectMode {
    Follow,
    Error,
    Manual,
}

/// Mixed Content / Upgrade Insecure Requests state of the requesting context, checked by the client on every hop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InsecurePolicy {
    /// Mixed Content "prohibits mixed security contexts": an `https:` origin (the context's, or for an opaque one its nearest ancestor/creator with a tuple origin). As Chrome: an `http://localhost` page is a secure context but does not prohibit.
    pub prohibits_mixed: bool,
    /// Upgrade Insecure Requests: an enforced CSP of the context has `upgrade-insecure-requests`.
    pub upgrade: bool,
}

/// The value of a context's cross-origin embedder policy (HTML § 7.1.4): what its `no-cors` requests
/// must be allowed to load (`require-corp`: only a response with a `Cross-Origin-Resource-Policy`
/// that admits the requester; `credentialless`: any, but fetched without credentials).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmbedderPolicy {
    #[default]
    UnsafeNone,
    RequireCorp,
    Credentialless,
}

/// The reporting parts of a response's embedder policies (HTML "embedder policy": `report-to` of
/// `Cross-Origin-Embedder-Policy`, and the whole `Cross-Origin-Embedder-Policy-Report-Only`):
/// what a document keeps next to its enforced [`EmbedderPolicy`] to report what the policy blocks
/// or, for the report-only value, would block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbedderReporting {
    /// The enforced policy's `report-to` endpoint name (only when that parameter is a string).
    pub report_to: Option<String>,
    /// The enforced policy is a `Document-Isolation-Policy`'s (no COEP of its own): its reports have
    /// the type `dip`, and it constrains subresources, not nested navigations.
    pub dip: bool,
    /// The report-only policy's value.
    pub report_only: EmbedderPolicy,
    /// The report-only policy's `report-to` endpoint name.
    pub report_only_report_to: Option<String>,
    /// The report-only policy is a `Document-Isolation-Policy-Report-Only`'s.
    pub report_only_dip: bool,
    /// Document-Isolation-Policy headers retained alongside a primary COEP policy so CORP checks
    /// report both `"coep"` and `"dip"` violations independently.
    pub extra_dip: EmbedderPolicy,
    pub extra_dip_report_to: Option<String>,
    pub extra_dip_report_only: EmbedderPolicy,
    pub extra_dip_report_only_report_to: Option<String>,
}

/// What a context's Cross-Origin Resource Policy check reports (HTML § 7.1.4 "queue a cross-origin
/// embedder policy CORP violation report" and "navigation"), handed to [`CorpReport::sink`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpViolation {
    /// The report body's `type`: `"corp"` for a blocked response, `"worker initialization"` for a
    /// worker script the owner's policy refuses (made by the worker's thread).
    pub kind: &'static str,
    /// The request's URL (the first of a redirect chain: Chrome names that one), not yet stripped.
    pub blocked_url: String,
    /// The request's Fetch destination (`""` for `fetch()`, `"script"`, `"iframe"`, ...); none for a
    /// report that has no destination (a worker's initialization).
    pub destination: Option<&'static str>,
    /// `true`: the report-only policy would have blocked the response (`disposition: "reporting"`);
    /// `false`: the enforced policy blocked it.
    pub report_only: bool,
    /// `true`: emitted for Document-Isolation-Policy (`report.type == "dip"`), else `"coep"`.
    pub dip: bool,
}

/// The reporting half of a context's embedder policy, for the network thread: the
/// `Cross-Origin-Embedder-Policy-Report-Only` value the client checks next to the enforced one,
/// and where a violation goes (a closure that posts it to the context's own thread).
#[derive(Clone)]
pub struct CorpReport {
    pub report_only: EmbedderPolicy,
    pub dip: bool,
    pub report_only_dip: bool,
    /// Secondary DIP `(enforced, report_only)` checked independently when COEP is primary.
    pub secondary_dip: Option<(EmbedderPolicy, EmbedderPolicy)>,
    pub sink: std::sync::Arc<dyn Fn(CorpViolation) + Send + Sync>,
    /// The URL the request was made for, set by the client when it starts the request: a blocked
    /// redirect target is reported under it.
    pub first_url: Option<Url>,
}

impl std::fmt::Debug for CorpReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CorpReport").field("report_only", &self.report_only).finish_non_exhaustive()
    }
}

/// Browser/page defaults, distinct from author headers for CORS preflight.
/// Cloned into a request so later page changes do not alter an in-flight hop.
#[derive(Clone, Debug, Default)]
pub struct RequestDefaults {
    pub user_agent: Option<HeaderValue>,
    pub accept_language: Option<HeaderValue>,
    /// Page-scoped extra headers (CDP `Network.setExtraHTTPHeaders` on a page
    /// session). Applied after the client's context-wide `NetSettings`
    /// extra headers, so a page value replaces a context value of the same name.
    pub extra_headers: HeaderMap,
    /// Page-scoped HTTP cache bypass (CDP `Network.setCacheDisabled` on a page
    /// session): no cache lookup or store for this request, plus `Pragma:
    /// no-cache` / `Cache-Control: no-cache` like DevTools. Sibling pages in the
    /// same context keep using the context cache.
    pub cache_disabled: bool,
    /// Low-entropy User-Agent client hints (`Sec-CH-UA`, `-Mobile`,
    /// `-Platform`) of a page whose agent override carries metadata. Sent
    /// only to potentially trustworthy origins, never over request headers.
    pub client_hints: Option<std::sync::Arc<Vec<(http::HeaderName, HeaderValue)>>>,
    /// Mixed Content blocking and Upgrade Insecure Requests of the requesting context.
    pub insecure: InsecurePolicy,
    /// Cross-origin embedder policy of the requesting context (the embedding document's for a
    /// nested navigation): the client's Cross-Origin Resource Policy check and credential rules.
    pub embedder_policy: EmbedderPolicy,
    /// For a nested navigation (`Destination::Iframe`): the serialized origin of the embedding
    /// document, which its `embedder_policy`'s Cross-Origin Resource Policy check on the response
    /// protects (the request itself has no `origin`: it is not a requester's fetch).
    pub embedder_origin: Option<String>,
    /// The requesting document's third-party cookie decision, when its browser context has storage
    /// access rules (`Browser.setStorageAccess`): a request to a URL it blocks sends no cookies and
    /// stores none. `None` (every context without rules): cookies as the SameSite rules say.
    pub cookie_blocking: Option<std::sync::Arc<crate::cookies::CookieBlocking>>,
    /// Where the Cross-Origin Resource Policy check reports its violations, and the report-only
    /// policy it checks. `None` for a context with neither a policy nor a report-only policy.
    pub corp_report: Option<CorpReport>,
    /// The requesting context is credentialless (an anonymous iframe tree): cookies are read from
    /// and stored in this jar instead of the client's.
    pub ephemeral_cookies: Option<crate::cookies::EphemeralCookies>,
    /// A service worker's own requests: the `Accept-CH` hints of an origin are not added to them
    /// (Client Hints infrastructure: a request a worker makes of its own is not the document's;
    /// a request it passes on from a `FetchEvent` has them in its headers).
    pub no_accept_ch: bool,
    /// The Permissions Policy features of the requesting document that refuse client hints
    /// (`ch-device-memory`, ...) to its own origin: the `Accept-CH` hints they name are left off
    /// its same-origin requests (Client Hints: a hint goes only where its `ch-*` feature allows).
    pub ch_denied: Option<std::sync::Arc<Vec<String>>>,
    /// The requesting document's `<meta http-equiv="Accept-CH">` / `"Delegate-CH"` elements (its parser's):
    /// the hints they enable for this request (`None`: the document has none).
    pub ch_meta: Option<std::sync::Arc<crate::client_hints::ClientHintsMeta>>,
    /// The requesting top-level document's `Permissions-Policy` delegation of client hints to other
    /// origins (`ch-device-memory=*`); `None`: its header names none.
    pub ch_delegation: Option<std::sync::Arc<crate::client_hints::HintDelegation>>,
    /// For a nested navigation: the serialized origin of the page's main frame (`None`: opaque or unknown),
    /// whose persisted hints its frames may draw on.
    pub ch_top_origin: Option<String>,
    /// The requesting document's viewport `(width, height)` in CSS pixels, for `Sec-CH-Viewport-Width`/`Height`.
    pub ch_viewport: Option<(u32, u32)>,
    /// Resource width hint in physical pixels (`ceil(source_size * dpr)`), for `Sec-CH-Width`/`Width`.
    pub ch_width: Option<u32>,
    /// Active `<script type="webbundle">` rules on the requesting document.
    pub web_bundles: Option<std::sync::Arc<crate::web_bundle::WebBundleStore>>,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    /// The spelling the author gave a header name in (`THIS-is-A-test`; the first one wins when the
    /// name is set again), for HTTP/1 where Chrome writes a name as it was given. `HeaderMap`
    /// lowercases every name. A name without an entry goes out Title-Case. The client uses an entry
    /// only when it is the name in other ASCII letter case, so it cannot add bytes to a head.
    pub header_case: Vec<(http::HeaderName, Bytes)>,
    pub defaults: RequestDefaults,
    pub body: Option<Bytes>,
    pub destination: Destination,
    pub mode: RequestMode,
    pub credentials: Credentials,
    pub redirect: RedirectMode,
    /// Serialized origin of the requesting document ("null" for opaque);
    /// None for browser-initiated navigations.
    pub origin: Option<String>,
    /// Trusted outermost document's schemeful site, used for CHIPS on
    /// subresource/iframe requests. Unknown contexts cannot select a partition.
    pub top_level_site: Option<String>,
    /// Network partition key for socket connection pooling: `top_level_site` when non-opaque,
    /// or an `"opaque:<id>"` key per opaque top-level document so sandboxed / opaque popups
    /// never share sockets without polluting CHIPS `top_level_site`.
    pub pool_partition: Option<String>,
    /// The initiator is nested below a cross-site ancestor, independently
    /// of its own origin's equality with the outermost site's key.
    pub cross_site_ancestor: bool,
    /// Resource Timing: the serialized origin of the document that gets this
    /// fetch's entry, for the TAO check, when it is not `origin` (an iframe's
    /// navigation: its parent's). None: `origin`.
    pub timing_origin: Option<String>,
    /// The referrer source (document or init URL) before its policy, which
    /// the client applies per hop; a navigation with none is browser-initiated.
    pub referrer: Option<Url>,
    /// Updated by a redirect's `Referrer-Policy` header.
    pub referrer_policy: crate::referrer::ReferrerPolicy,
    /// Frame / loader identifiers for CDP correlation.
    pub frame_id: Option<String>,
    pub loader_id: Option<String>,
    /// Service Worker `FetchEvent.clientId` for navigation requests (`None` when browser-initiated).
    pub client_id: Option<String>,
    pub parser_priority: bool,
    /// Upper bound on the decoded body; exceeded => `NetError::TooLarge`.
    pub max_body: Option<usize>,
    /// Fetch "cache mode" for the context's HTTP cache.
    pub cache: CacheMode,
    /// Never offered to the [`crate::Interceptor`]: the caller's thread, which
    /// answers interception decisions, is blocked on this request (sync XHR).
    pub skip_interception: bool,
    /// The object behind a `blob:` URL, looked up by the caller in its
    /// document's blob URL store (the client has no access to it). A `blob:`
    /// request without one fails as for a revoked URL.
    pub blob: Option<BlobBody>,
    /// The body came from a `ReadableStream` (Fetch: its body's source is null), so it cannot
    /// be sent again: a redirect other than 303 and a credentialed 401 are network errors.
    pub body_from_stream: bool,
    /// The initiating context's Content Security Policy for this request: the client checks
    /// every redirect target against it before following it, and fails the request with
    /// [`crate::csp::BLOCKED_BY_CSP`] when an enforced policy blocks the hop. `None`: no policy.
    pub csp: Option<std::sync::Arc<crate::csp::RequestCsp>>,
    /// A speculation-rules prefetch of another site than its initiator (nav-speculation
    /// "prefetch"; Chrome fetches it in an isolated context): it sends no cookies and no
    /// non-default client hints, and the cookies its response sets are not stored: they are
    /// handed to `deferred_cookies` (without one, dropped).
    pub cross_site_prefetch: bool,
    /// Where a `cross_site_prefetch` request's `Set-Cookie` headers go instead of the jar: the
    /// prefetch's owner applies them (`NetClient::apply_deferred_cookies`) when a navigation uses
    /// the response, as Chrome copies its isolated context's cookies on activation.
    pub deferred_cookies: Option<std::sync::Arc<DeferredCookies>>,
    /// A speculation-rules prefetch whose redirects may not enter a service worker's scope: the
    /// prefetch fails (as a network error) at a redirect to such a URL, as a service worker
    /// cannot see the hops of a prefetch (Chrome fails these prefetches too).
    pub prefetch_redirect_stop: Option<std::sync::Arc<PrefetchRedirectStop>>,
    /// The request's integrity metadata (`Request.integrity`), as the page gave it: the network
    /// layer does not check it (the page's fetch holds the response until it has), a service worker's
    /// `FetchEvent.request` shows it.
    pub integrity: String,
    /// The serialized origin ("null" when opaque) of the document that started a navigation
    /// (`Document` or `Iframe`), which has no `origin` of its own. `None`: nobody did (a typed or
    /// automated navigation); Device Bound Session Credentials treat a nested navigation without one
    /// as opaque and only a top-level one as the browser's.
    pub initiator_origin: Option<String>,
    /// The request's keepalive flag (`Request.keepalive`), for a service worker's `FetchEvent.request`.
    pub keepalive: bool,
    /// True when a `Destination::Iframe` navigation was initiated by a `<frame>` element (`"frame"`).
    pub is_frame_element: bool,
    /// True when a `<link rel="prefetch" as="fetch">` set `destination` to `Destination::Fetch`
    /// (`Sec-Fetch-Dest: fetch` rather than `"empty"` as for `fetch()` / `<link rel="preload" as="fetch">`).
    pub is_prefetch_as_fetch: bool,
    /// True when a `Destination::Image` request has the `"imageset"` initiator (`<img srcset>` or
    /// `<picture>`), which Mixed Content §4.1 treats as blockable rather than auto-upgradeable.
    pub is_imageset: bool,
    /// True for a reload navigation (`Request.isReloadNavigation`).
    pub is_reload_navigation: bool,
    /// True for a history traversal navigation (`Request.isHistoryNavigation`).
    pub is_history_navigation: bool,
    /// True for a user-activated document navigation (`Sec-Fetch-User: ?1`).
    pub user_activated: bool,
    /// True once a cross-origin redirect tainted `Origin` to serialize as `"null"`.
    pub origin_tainted: bool,
    /// True when a service worker's `fetch(event.request)` relays a top-level document
    /// navigation (`Sec-Fetch-Dest: empty`, but SameSite cookies still treat it as top-level).
    pub is_top_level_navigation: bool,
    /// Cumulative `Sec-Fetch-Site` floor carried across external navigation hops (service worker
    /// routing splits hops across `NetClient::fetch` calls).
    pub initial_site: crate::referrer::FetchSite,
    /// True once any hop in a multi-hop navigation redirect chain crossed sites.
    pub cross_site_redirect: bool,
    /// Active `<script type="webbundle">` rule ID pinned when this request was constructed.
    pub web_bundle_pin: Option<u64>,
    /// Unparsed `data:` URL preserving ASCII tabs/newlines inside the payload (for HTML container
    /// navigations where WHATWG URL canonicalization would otherwise strip them before decoding).
    pub raw_data_url: Option<String>,
}

/// One `Set-Cookie` header a cross-site prefetch's response carried, with what storing it needs.
#[derive(Clone, Debug)]
pub struct DeferredCookie {
    pub url: Url,
    pub header: String,
    pub partition: Option<String>,
    pub site: crate::cookies::SiteContext,
}

/// The `Set-Cookie` headers of a cross-site prefetch's responses (every hop), in order. Equal and
/// hashed by identity: it is a shared sink, not a value.
#[derive(Debug, Default)]
pub struct DeferredCookies {
    items: std::sync::Mutex<Vec<DeferredCookie>>,
}

impl DeferredCookies {
    pub(crate) fn push(&self, cookie: DeferredCookie) {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).push(cookie);
    }

    /// Everything kept so far (the sink is left empty).
    pub fn take(&self) -> Vec<DeferredCookie> {
        std::mem::take(&mut *self.items.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl PartialEq for DeferredCookies {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for DeferredCookies {}

impl std::hash::Hash for DeferredCookies {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(self, state);
    }
}

/// The service worker scopes (with the cookie partition key their registrations have) a
/// prefetch's redirects must not enter: see [`Request::prefetch_redirect_stop`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrefetchRedirectStop {
    pub scopes: Vec<(Option<String>, String)>,
    /// A navigation's, not a prefetch's: the hop into a scope is not an error but ends the
    /// request with the redirect response as an opaque-redirect one (as a `manual` redirect
    /// mode does), and the caller follows it through the scope's service worker.
    pub navigation: bool,
    /// A prefetch's: no redirect hop may go to a site other than the previous hop's, nor (for a
    /// same-site prefetch, which sets `initiator_site`, as `cookies::partition_key` spells it) the
    /// initiator's. The
    /// prefetch's cookies and credentials were decided for its first URL only, so a hop that left
    /// the site would be an authenticated, side-effecting request nobody activated: the prefetch
    /// fails instead, before that hop is sent (the navigation fetches normally later).
    pub site_bound: bool,
    pub initiator_site: Option<String>,
    /// The original `Sec-Speculation-Tags` header value for a speculation prefetch, restored on
    /// redirect hops that land back on `initiator_site` and stripped on cross-site hops.
    pub speculation_tags: Option<String>,
    /// A prerender's: no redirect hop may leave this origin (serialized), a stricter bound than
    /// the site: its document runs with the user's credentials for the initiator's origin only.
    pub initiator_origin: Option<String>,
}

impl PrefetchRedirectStop {
    /// Whether a `site_bound` prefetch may not follow the redirect from `from` to `target`: the
    /// target is cross-site to the initiator or to the hop that redirected.
    pub fn crosses_site(&self, from: &Url, target: &Url) -> bool {
        if self.initiator_origin.as_deref().is_some_and(|o| target.origin().ascii_serialization() != o) {
            return true;
        }
        if !self.site_bound {
            return false;
        }
        let site = crate::cookies::partition_key(target);
        site != crate::cookies::partition_key(from) || self.initiator_site.as_ref().is_some_and(|initiator| site.as_ref() != Some(initiator))
    }

    /// Whether a navigation to `target` would go through a worker of one of the scopes.
    pub fn stops_at(&self, target: &Url) -> bool {
        let text = target.as_str().split('#').next().unwrap_or("");
        if self.navigation {
            // Navigation hops return to the browser thread where `service_worker_route`
            // performs the exact partition/site/scope match (cross-site iframes use the
            // top-level partition, which differs from `partition_key(target)`).
            return self.scopes.iter().any(|(_, scope)| text.starts_with(scope.as_str()));
        }
        let partition = crate::cookies::partition_key(target);
        self.scopes.iter().any(|(p, scope)| *p == partition && text.starts_with(scope.as_str()))
    }
}

/// A `Blob` served for a `blob:` URL: its bytes and its `type`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobBody {
    pub bytes: Bytes,
    pub mime: String,
}

/// Fetch request cache mode (WHATWG Fetch, "cache mode"), applied to the
/// context's private HTTP cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheMode {
    /// Use fresh entries, revalidate stale ones that have validators, store.
    #[default]
    Default,
    /// Bypass the cache entirely: no lookup, no store.
    NoStore,
    /// No lookup, but store the response.
    Reload,
    /// Revalidate any matching entry (conditional request), store.
    NoCache,
    /// Use any matching entry, even stale, without revalidation; else network.
    ForceCache,
    /// Use any matching entry, even stale; else a network error.
    OnlyIfCached,
}

/// Fetch "potentially dangling markup": `true` when `url` is `http:`/`https:` and its unparsed
/// HTML attribute string `raw` contained both an ASCII tab/newline (which WHATWG URL parsing strips)
/// and `<`. HTML element/navigation URLs containing potentially dangling markup are blocked, while
/// JS APIs such as `fetch()` / `XMLHttpRequest` / `WebSocket` allow them.
pub fn is_potentially_dangling_markup(raw: &str, url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && raw.contains(['\n', '\r', '\t']) && raw.contains('<')
}

impl Request {
    /// The credentials mode a hop is sent with: a `no-cors` request of a `credentialless` context
    /// carries none to another origin (HTML "credentialless": its response tainting is not basic).
    pub(crate) fn hop_credentials(&self, basic_tainting: bool) -> Credentials {
        if self.defaults.embedder_policy == EmbedderPolicy::Credentialless && self.mode == RequestMode::NoCors && !basic_tainting {
            Credentials::Omit
        } else {
            self.credentials
        }
    }

    pub fn get(url: Url, destination: Destination) -> Self {
        let mode = match destination {
            Destination::Document | Destination::Iframe => RequestMode::Navigate,
            Destination::Xhr | Destination::Fetch | Destination::EventSource => RequestMode::Cors,
            _ => RequestMode::NoCors,
        };
        Request {
            method: Method::GET,
            url,
            headers: HeaderMap::new(),
            header_case: Vec::new(),
            defaults: RequestDefaults::default(),
            body: None,
            destination,
            mode,
            credentials: if mode == RequestMode::Navigate { Credentials::Include } else { Credentials::SameOrigin },
            redirect: RedirectMode::Follow,
            origin: None,
            top_level_site: None,
            pool_partition: None,
            cross_site_ancestor: false,
            timing_origin: None,
            referrer: None,
            referrer_policy: Default::default(),
            frame_id: None,
            loader_id: None,
            client_id: None,
            parser_priority: false,
            max_body: None,
            cache: CacheMode::Default,
            skip_interception: false,
            blob: None,
            body_from_stream: false,
            csp: None,
            cross_site_prefetch: false,
            deferred_cookies: None,
            prefetch_redirect_stop: None,
            integrity: String::new(),
            keepalive: false,
            initiator_origin: None,
            is_frame_element: false,
            is_prefetch_as_fetch: false,
            is_imageset: false,
            is_reload_navigation: false,
            is_history_navigation: false,
            user_activated: false,
            origin_tainted: false,
            is_top_level_navigation: false,
            initial_site: crate::referrer::FetchSite::None,
            cross_site_redirect: false,
            web_bundle_pin: None,
            raw_data_url: None,
        }
    }

    /// Computes this hop's `Sec-Fetch-Site` from `origin` / `referrer` / `initiator_origin`.
    pub fn hop_site(&self) -> crate::referrer::FetchSite {
        if (self.destination == Destination::WebIdentity && self.cross_site_ancestor) || self.cross_site_redirect {
            return crate::referrer::FetchSite::CrossSite;
        }
        match (&self.origin, &self.referrer, &self.initiator_origin) {
            (Some(origin), _, _) => {
                let origin_url = Url::parse(origin).ok();
                crate::referrer::FetchSite::of(origin_url.as_ref(), &self.url)
            }
            (None, _, Some(init)) => {
                let init_url = Url::parse(init).ok();
                crate::referrer::FetchSite::of(init_url.as_ref(), &self.url)
            }
            (None, Some(referrer), None) => crate::referrer::FetchSite::of(Some(referrer), &self.url),
            (None, None, None) => crate::referrer::FetchSite::None,
        }
    }

    /// Records the current hop's `FetchSite` into `initial_site` before updating `url`/`referrer`
    /// for a redirect hop.
    pub fn record_hop_site(&mut self) {
        self.initial_site = self.initial_site.max(self.hop_site());
    }
}

#[derive(Clone, Debug)]
pub struct ResponseHead {
    /// Final URL after redirects.
    pub url: Url,
    pub status: StatusCode,
    pub status_text: String,
    pub headers: HeaderMap,
    /// Lowercased essence of Content-Type, e.g. "text/html".
    pub mime: String,
    pub charset: Option<String>,
    /// `boundary=...` parameter of a `multipart/*` Content-Type (kept separately so opaque
    /// responses with filtered headers still know their multipart delimiter).
    pub multipart_boundary: Option<String>,
    pub redirected: bool,
    pub from_cache: bool,
    /// A navigation's response came from a speculation-rules prefetch (CDP
    /// `Network.Response.fromPrefetchCache`): no network request was made for it.
    pub from_prefetch_cache: bool,
    /// Response tainting for fetch: basic/cors/opaque/opaqueredirect.
    pub kind: ResponseKind,
    /// Remote address "ip:port" when known (CDP remoteIPAddress).
    pub remote_addr: Option<String>,
    /// HTTP version of the response (CDP `protocol`).
    pub protocol: http::Version,
    /// When the fetch's phases happened (Resource Timing).
    pub timing: crate::timing::NetTiming,
}

impl ResponseHead {
    /// This head as sent over `protocol`. HTTP/2 has no reason phrase.
    pub(crate) fn over(mut self, protocol: http::Version) -> Self {
        self.protocol = protocol;
        if protocol == http::Version::HTTP_2 {
            self.status_text.clear();
        }
        self
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ResponseKind {
    Basic,
    Cors,
    Opaque,
    OpaqueRedirect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetError {
    /// CDP errorText "net::ERR_ABORTED".
    Aborted,
    Timeout,
    ConnectionRefused,
    NameNotResolved,
    InvalidUrl,
    UnsupportedScheme(String),
    TooManyRedirects,
    RedirectNotAllowed,
    /// CORS check failed; message is diagnostic only.
    Cors(String),
    TooLarge,
    Decode(String),
    /// Body ended early (e.g. truncated before `Content-Length`): carries the wire and decoded
    /// byte counts received so Resource Timing still reports them.
    Incomplete { encoded: u64, decoded: u64, message: String },
    /// Request blocked or failed by CDP Fetch.failRequest.
    Blocked(String),
    /// The server certificate did not verify; message is diagnostic only.
    Certificate(String),
    /// The proxy failed: its CDP errorText (net::ERR_PROXY_CONNECTION_FAILED,
    /// net::ERR_TUNNEL_CONNECTION_FAILED).
    Proxy(&'static str),
    Other(String),
}

impl NetError {
    /// Chromium-style net error text used in CDP `loadingFailed.errorText`.
    pub fn error_text(&self) -> &str {
        match self {
            NetError::Aborted => "net::ERR_ABORTED",
            NetError::Timeout => "net::ERR_TIMED_OUT",
            NetError::ConnectionRefused => "net::ERR_CONNECTION_REFUSED",
            NetError::NameNotResolved => "net::ERR_NAME_NOT_RESOLVED",
            NetError::InvalidUrl => "net::ERR_INVALID_URL",
            NetError::UnsupportedScheme(_) => "net::ERR_UNKNOWN_URL_SCHEME",
            NetError::TooManyRedirects => "net::ERR_TOO_MANY_REDIRECTS",
            NetError::RedirectNotAllowed => "net::ERR_FAILED",
            NetError::Cors(_) => "net::ERR_FAILED",
            NetError::TooLarge => "net::ERR_INSUFFICIENT_RESOURCES",
            NetError::Decode(_) => "net::ERR_CONTENT_DECODING_FAILED",
            NetError::Incomplete { .. } => "net::ERR_CONTENT_LENGTH_MISMATCH",
            NetError::Blocked(r) => r,
            NetError::Certificate(_) => "net::ERR_CERT_AUTHORITY_INVALID",
            NetError::Proxy(text) => text,
            NetError::Other(_) => "net::ERR_FAILED",
        }
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Cors(m)
            | NetError::Decode(m)
            | NetError::Incomplete { message: m, .. }
            | NetError::Certificate(m)
            | NetError::Other(m) => {
                write!(f, "{}: {m}", self.error_text())
            }
            NetError::UnsupportedScheme(s) => write!(f, "{}: {s}", self.error_text()),
            _ => f.write_str(self.error_text()),
        }
    }
}

impl std::error::Error for NetError {}

/// Cumulative transport progress exposed by a response consumer on its owner
/// thread. Bytes count decoded transport data, even when the consumer discards
/// it. `terminal` means an observed transport Finished/Failed, never a local
/// abort, disposal or consumer quota error. Request IDs are context-local.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkDelivery {
    pub response: bool,
    pub data_bytes: u64,
    pub terminal: bool,
}

/// Events delivered to the request's consumer, in order:
/// `Redirect*`, `Response`, `Data*`, then exactly one of `Finished`/`Failed`
/// (`Failed` may also occur before `Response`).
#[derive(Clone, Debug)]
pub enum ResponseEvent {
    Redirect {
        from: Url,
        to: Url,
        status: StatusCode,
        headers: HeaderMap,
    },
    /// An HTTP 103 Early Hints informational response arrived before the final response headers.
    EarlyHints {
        url: Url,
        headers: HeaderMap,
    },
    Response(ResponseHead),
    /// Decoded body chunk. `Bytes` is refcounted: forwarding it to consumers
    /// and the CDP body store does not copy.
    Data(Bytes),
    Finished {
        encoded_len: u64,
        decoded_len: u64,
    },
    Failed(NetError),
}

/// Parses `Content-Type` into (essence, charset).
pub fn parse_content_type(v: &str) -> (String, Option<String>) {
    let mut parts = v.split(';');
    let essence = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let charset = parts.find_map(|p| {
        let (k, val) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| val.trim().trim_matches('"').to_ascii_lowercase())
    });
    (essence, charset)
}

/// Extracts the `boundary` parameter (unquoted, preserving case) from a `Content-Type` header.
pub fn parse_content_type_boundary(v: &str) -> Option<String> {
    v.split(';').skip(1).find_map(|p| {
        let (k, val) = p.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        let val = val.trim().trim_matches('"');
        (!val.is_empty()).then(|| val.to_owned())
    })
}

/// Extracts the last `Content-Type` `boundary` parameter from `headers`, if any.
pub fn extract_mime_boundary(headers: &http::HeaderMap) -> Option<String> {
    headers
        .get_all(http::header::CONTENT_TYPE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(parse_content_type_boundary)
        .last()
}

/// Extracts `(essence, charset, boundary)` from `Content-Type` headers in a single pass.
pub fn extract_mime_info(headers: &http::HeaderMap) -> (String, Option<String>, Option<String>) {
    let mut lines = headers.get_all(http::header::CONTENT_TYPE).iter();
    let Some(first) = lines.next() else {
        return (String::new(), None, None);
    };
    let second = lines.next();
    // Fast path: single ASCII Content-Type header with no comma (nearly every HTTP response).
    if second.is_none() {
        if let Ok(s) = first.to_str() {
            if !s.contains(',') {
                let boundary = if s.contains(';') { parse_content_type_boundary(s) } else { None };
                let (mime, charset) = match parse_mime_type(s) {
                    Some((e, c)) if e != "*/*" => (e, c),
                    _ => (String::new(), None),
                };
                return (mime, charset, boundary);
            }
        }
    }
    let mut combined = String::with_capacity(first.len());
    let mut boundary: Option<String> = None;
    for line in std::iter::once(first).chain(second).chain(lines) {
        if !combined.is_empty() {
            combined.push_str(", ");
        }
        if let Ok(s) = line.to_str() {
            combined.push_str(s);
            if let Some(b) = parse_content_type_boundary(s) {
                boundary = Some(b);
            }
        } else {
            for &b in line.as_bytes() {
                combined.push(b as char);
            }
        }
    }
    if combined.is_empty() {
        return (String::new(), None, None);
    }
    let (mime, charset) = extract_mime_type_from_combined(&combined);
    (mime, charset, boundary)
}

/// Fetch "extract a MIME type" from a response's header list, as (essence, charset): every
/// `Content-Type` value split at commas outside quoted strings, the last one that parses
/// winning, with a charset kept from an earlier value of the same essence; ("", None) when none
/// parses.
pub fn extract_mime_type(headers: &http::HeaderMap) -> (String, Option<String>) {
    // Fetch "get, decode, and split": combine all Content-Type header values with ", " first
    // so an unclosed quoted string in one header spans into the next.
    let mut combined = String::new();
    for line in headers.get_all(http::header::CONTENT_TYPE) {
        if !combined.is_empty() {
            combined.push_str(", ");
        }
        for &b in line.as_bytes() {
            combined.push(b as char);
        }
    }
    if combined.is_empty() {
        return Default::default();
    }
    extract_mime_type_from_combined(&combined)
}

fn extract_mime_type_from_combined(combined: &str) -> (String, Option<String>) {
    let mut essence: Option<String> = None;
    let mut charset: Option<String> = None;
    let mut found: Option<(String, Option<String>)> = None;
    for value in split_header_value(combined) {
        let Some((value_essence, value_charset)) = parse_mime_type(value) else { continue };
        if value_essence == "*/*" {
            continue;
        }
        if essence.as_deref() != Some(value_essence.as_str()) {
            charset = value_charset.clone();
            essence = Some(value_essence.clone());
            found = Some((value_essence, value_charset));
        } else {
            let kept = value_charset.or_else(|| charset.clone());
            found = Some((value_essence, kept));
        }
    }
    found.unwrap_or_default()
}

/// Fetch "get, decode, and split": `value` split at commas outside double-quoted strings
/// (backslash escapes inside them), each piece stripped of HTTP tab and space.
fn split_header_value(value: &str) -> Vec<&str> {
    let (mut out, mut start, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (i, c) in value.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
        } else if c == '"' {
            quoted = true;
        } else if c == ',' {
            out.push(value[start..i].trim_matches([' ', '\t']));
            start = i + 1;
        }
    }
    out.push(value[start..].trim_matches([' ', '\t']));
    out
}

/// MIME Sniffing "parse a MIME type", as (lowercased essence, lowercased charset parameter);
/// None on failure (a type or subtype that is not an HTTP token).
pub(crate) fn parse_mime_type(input: &str) -> Option<(String, Option<String>)> {
    let token = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    let ws = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
    let input = input.trim_matches(ws);
    let (ty, rest) = input.split_once('/')?;
    let (subtype, mut params) = rest.split_once(';').map_or((rest, ""), |(s, p)| (s, p));
    let subtype = subtype.trim_end_matches(ws);
    if !token(ty) || !token(subtype) {
        return None;
    }
    let essence = if ty.bytes().any(|b| b.is_ascii_uppercase()) || subtype.bytes().any(|b| b.is_ascii_uppercase()) {
        let mut s = String::with_capacity(ty.len() + 1 + subtype.len());
        s.push_str(&ty.to_ascii_lowercase());
        s.push('/');
        s.push_str(&subtype.to_ascii_lowercase());
        s
    } else {
        let mut s = String::with_capacity(ty.len() + 1 + subtype.len());
        s.push_str(ty);
        s.push('/');
        s.push_str(subtype);
        s
    };
    let mut charset = None;
    loop {
        params = params.trim_start_matches(ws);
        if params.is_empty() {
            break;
        }
        let end = params.find([';', '=']).unwrap_or(params.len());
        let name = &params[..end];
        params = &params[end..];
        if let Some(rest) = params.strip_prefix(';') {
            params = rest;
            continue;
        }
        let Some(rest) = params.strip_prefix('=') else { break };
        params = rest;
        let is_charset = charset.is_none() && name.eq_ignore_ascii_case("charset");
        if let Some(rest) = params.strip_prefix('"') {
            // A quoted string: backslash escapes, up to the closing quote, then to the next `;`.
            let mut value = if is_charset { String::new() } else { String::new() };
            let mut chars = rest.char_indices();
            let mut close = rest.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => match chars.next() {
                        Some((_, e)) => {
                            if is_charset {
                                value.push(e);
                            }
                        }
                        None => {
                            if is_charset {
                                value.push('\\');
                            }
                        }
                    },
                    '"' => {
                        close = i + 1;
                        break;
                    }
                    _ => {
                        if is_charset {
                            value.push(c);
                        }
                    }
                }
            }
            let after = &rest[close.min(rest.len())..];
            params = after.find(';').map_or("", |i| &after[i + 1..]);
            if is_charset && value.chars().all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}')) {
                charset = Some(value.to_ascii_lowercase());
            }
        } else {
            let end = params.find(';').unwrap_or(params.len());
            let value = params[..end].trim_end_matches(ws);
            params = params.get(end + 1..).unwrap_or("");
            if !value.is_empty()
                && is_charset
                && value.chars().all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}'))
            {
                charset = Some(value.to_ascii_lowercase());
            }
        };
    }
    Some((essence, charset))
}

/// MIME Sniffing "JavaScript MIME type essence match" for a lowercased
/// essence (as [`parse_content_type`] returns it).
pub fn is_javascript_mime(essence: &str) -> bool {
    matches!(
        essence,
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

/// Fetch "determine nosniff": the first value of the combined
/// `X-Content-Type-Options` header list is `nosniff`, ASCII
/// case-insensitively, once HTTP tab and space are stripped.
pub fn is_nosniff(headers: &HeaderMap) -> bool {
    // The first header line's first comma-separated value is the combined
    // list's first value.
    headers
        .get("x-content-type-options")
        .and_then(|v| v.as_bytes().split(|&b| b == b',').next())
        .is_some_and(|t| trim_tab_space(t).eq_ignore_ascii_case(b"nosniff"))
}

/// `v` without HTTP tab or space (not every ASCII whitespace) at either end.
fn trim_tab_space(v: &[u8]) -> &[u8] {
    let ws = |b: &u8| *b == b' ' || *b == b'\t';
    let start = v.iter().position(|b| !ws(b)).unwrap_or(v.len());
    let end = v.iter().rposition(|b| !ws(b)).map_or(start, |e| e + 1);
    &v[start..end]
}

/// Fetch's checks of a response to a script-like request (a classic
/// script, a worker's script, `importScripts`): "should response to request
/// be blocked due to nosniff?" (a JavaScript MIME type is required) and
/// "... due to its MIME type?" (`audio/*`, `image/*`, `video/*`,
/// `text/csv`). `essence` is lowercased, as [`parse_content_type`] returns
/// it; empty when there is no Content-Type.
pub fn script_response_blocked(essence: &str, nosniff: bool) -> bool {
    (nosniff && !is_javascript_mime(essence))
        || essence.starts_with("audio/")
        || essence.starts_with("image/")
        || essence.starts_with("video/")
        || essence == "text/csv"
}

/// MIME Sniffing "JSON MIME type" for a lowercased essence: a valid MIME type
/// whose essence is `application/json` or `text/json`, or whose subtype ends
/// in `+json`.
pub fn is_json_mime(essence: &str) -> bool {
    // HTTP token code points (RFC 9110 tchar).
    let token =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    let Some((ty, subtype)) = essence.split_once('/') else { return false };
    if !token(ty) || !token(subtype) {
        return false;
    }
    essence == "application/json" || essence == "text/json" || subtype.ends_with("+json")
}

/// [`decode_text`] with the first of `labels` that names an encoding, else
/// UTF-8 (a classic script: its response's charset, then its element's
/// `charset`, then its document's encoding). A byte order mark wins.
pub fn decode_text_first<'a>(body: &'a [u8], labels: &[Option<&str>]) -> std::borrow::Cow<'a, str> {
    let enc = labels
        .iter()
        .flatten()
        .find_map(|c| encoding_rs::Encoding::for_label(c.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = enc.decode(body);
    text
}

/// Decodes a body to UTF-8 using the response charset (BOM wins), falling
/// back to UTF-8 with replacement. Borrowed when no transcoding is needed.
pub fn decode_text<'a>(body: &'a [u8], charset: Option<&str>) -> std::borrow::Cow<'a, str> {
    let enc = charset.and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes())).unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = enc.decode(body);
    text
}

#[cfg(test)]
mod mime_tests {
    use super::{is_javascript_mime, is_json_mime, parse_content_type};

    fn essence(content_type: &str) -> String {
        parse_content_type(content_type).0
    }

    #[test]
    fn json_mime_types_follow_mime_sniffing() {
        for ok in ["application/json", "text/json", "application/vnd.api+json", "Application/LD+JSON; charset=utf-8"] {
            assert!(is_json_mime(&essence(ok)), "{ok}");
        }
        for bad in [
            "application/json+protobuf",
            "text/x-json",
            "image/json",
            "text+json",
            "json+json",
            "text/json/json+json",
            "text/html;+json",
            "applic ation/vnd.api+json",
            "applic\"ation/vnd.api+json",
            "application/vnd.api\u{2122}+json",
            "/vnd.api+json",
            "",
            "text/javascript",
        ] {
            assert!(!is_json_mime(&essence(bad)), "{bad:?}");
        }
    }

    #[test]
    fn javascript_mime_types_are_the_mime_sniffing_list() {
        assert!(is_javascript_mime(&essence("text/javascript; charset=utf-8")));
        assert!(is_javascript_mime(&essence("Application/X-JavaScript")));
        for bad in ["", "text/plain", "application/json", "text/css", "text/javascript2"] {
            assert!(!is_javascript_mime(&essence(bad)), "{bad}");
        }
    }
}
