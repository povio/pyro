//! HTTP client on a dedicated I/O thread (tokio current-thread runtime +
//! hyper). The browser thread submits requests through a channel and
//! receives ordered `ResponseEvent`s through the per-request sink, which the
//! browser wraps to post onto its event loop. No JS or DOM state is touched
//! here.
//!
//! Body chunks are `Bytes` (refcounted) end to end: the consumer, observers
//! and CDP body retention share the same allocation instead of upstream's
//! 2-3 copies per body (HttpClient.zig:4241 -> Fetch.zig:302 / captured
//! responses).

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::{Bytes, BytesMut};
use http::{header, HeaderMap, HeaderValue, Method, StatusCode, Version};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tokio::sync::{mpsc, oneshot, Semaphore};
use url::Url;

use crate::auth::auth_challenge;
use crate::cookies::{site_context, CookieJar, SiteContext};
use crate::cors::{self, PreflightCache};
use crate::h2_probe::{H2Sessions, ProbeConnector};
use crate::inflate::{Format as InflateFormat, Inflater};
use crate::proxy::{basic_authorization, ProxyConfig, ProxyConnector, ProxyError, ProxyState};
use crate::referrer::FetchSite;
use crate::request::*;
use crate::subscription::{
    flush_deferred_wakes, DeferredWakes, NetSubscription, NetWake, SubscriptionLimits, Subscriptions,
};
use crate::zstd::Zstd;

#[path = "websocket.rs"]
pub mod websocket;
#[path = "webtransport.rs"]
pub mod webtransport;
// Device Bound Session Credentials' requests (registration, refresh); the state is `crate::dbsc`.
#[path = "dbsc_io.rs"]
mod dbsc_io;

/// Consumer of one request's events; wrap it to post to the browser loop.
///
/// Guarantees: every sink passed to [`NetClient::fetch`] receives exactly one
/// terminal event (`Finished` or `Failed`), after which it is dropped.
/// Events normally arrive on the I/O thread. If the I/O thread has already
/// stopped, `fetch` calls the sink synchronously on the caller's thread with
/// `Failed(Other("network thread stopped"))`. When the last `NetClient`
/// clone is dropped, in-flight requests receive `Failed(Aborted)` on the I/O
/// thread before it exits.
pub type ResponseSink = Box<dyn FnMut(ResponseEvent) + Send>;

#[derive(Clone, Debug)]
pub struct NetConfig {
    pub user_agent: String,
    pub accept_language: String,
    pub max_redirects: u32,
    pub connect_timeout: Duration,
    /// Default decoded-body cap when the request sets none.
    pub max_body: usize,
    /// Enforce CORS for cross-origin `cors`-mode requests (upstream: the
    /// `--experimental-features cors` flag, which TOS enables).
    pub enforce_cors: bool,
    /// Concurrent connections per origin (Chromium uses 6).
    pub max_per_origin: usize,
    /// Concurrent requests per origin once it has answered over HTTP/2, on
    /// its shared connection (Chromium's default stream limit is 100 too).
    pub max_per_h2_origin: usize,
    /// Maximum credential submissions for one HTTP hop. No unbounded auth loops.
    pub max_auth_retries: u32,
    /// Private in-memory HTTP cache budget for this client (one browser
    /// context), in logical bytes. 0 disables the cache.
    pub http_cache_max_bytes: usize,
    /// Largest single response body the HTTP cache stores.
    pub http_cache_max_entry_bytes: usize,
    /// Opt-in cross-context cache of public static assets (one handle per
    /// browser process). `None` (the default unless `PYRO_SHARED_ASSET_CACHE_MB`
    /// is set) keeps every context fully isolated.
    pub shared_asset_cache: Option<crate::cache::SharedAssetCache>,
    /// Directories answering GET/HEAD requests for whole origins from disk
    /// (`serve --static ORIGIN=DIR`); empty by default.
    pub static_files: crate::static_files::StaticFiles,
    /// Let embedders answer `static_files` hits on their own thread from the
    /// preloaded bytes (`NetClient::report_local`) instead of sending the
    /// request through the I/O thread. Default true; `PYRO_STATIC_DIRECT=0`
    /// turns it off (benchmark comparison).
    pub static_direct: bool,
    /// HTTP forward proxy for this client's requests (`serve --proxy`,
    /// `Target.createBrowserContext proxyServer`).
    pub proxy: Option<ProxyConfig>,
    /// Serve `file:` URLs from the local filesystem (navigations and the
    /// subresources of `file:` documents), as Chrome does. Default true;
    /// `PYRO_FILE_URLS=0` turns it off (`file:` then fails with
    /// `net::ERR_UNKNOWN_URL_SCHEME`).
    pub file_urls: bool,
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig {
            user_agent: format!("Mozilla/5.0 (compatible; pyro/{})", env!("CARGO_PKG_VERSION")),
            accept_language: "en-US,en;q=0.9".into(),
            max_redirects: 20,
            connect_timeout: Duration::from_secs(10),
            max_body: 256 * 1024 * 1024,
            enforce_cors: true,
            max_per_origin: 6,
            max_per_h2_origin: 100,
            max_auth_retries: 3,
            http_cache_max_bytes: 64 * 1024 * 1024,
            http_cache_max_entry_bytes: 8 * 1024 * 1024,
            shared_asset_cache: crate::cache::SharedAssetCache::from_env(),
            static_files: Default::default(),
            static_direct: std::env::var("PYRO_STATIC_DIRECT").map_or(true, |v| v != "0"),
            proxy: None,
            file_urls: std::env::var("PYRO_FILE_URLS").map_or(true, |v| v != "0"),
        }
    }
}

/// Mutable network conditions set via CDP.
#[derive(Clone, Debug, Default)]
pub struct NetSettings {
    /// Network.setExtraHTTPHeaders.
    pub extra_headers: HeaderMap,
    /// Network.emulateNetworkConditions({offline}).
    pub offline: bool,
    /// Network.setUserAgentOverride / Emulation.setUserAgentOverride.
    pub user_agent: Option<String>,
    pub accept_language: Option<String>,
    /// Context-wide HTTP cache bypass (no lookup, no store; sends
    /// `Pragma: no-cache` / `Cache-Control: no-cache`, like DevTools). CDP
    /// `Network.setCacheDisabled` is page-scoped and uses
    /// `RequestDefaults::cache_disabled` instead; this is for embedders that
    /// want the whole context uncached.
    pub cache_disabled: bool,
}

/// Snapshot of a request as sent (after cookies and extra headers).
#[derive(Clone, Debug)]
pub struct RequestInfo {
    pub url: Url,
    pub method: Method,
    pub headers: HeaderMap,
    pub post_data: Option<Bytes>,
    pub destination: Destination,
    pub frame_id: Option<String>,
    pub loader_id: Option<String>,
}

/// Events for CDP Network.* (owned by the automation layer).
#[derive(Clone, Debug)]
pub enum NetEvent {
    RequestWillBeSent {
        id: RequestId,
        request: Box<RequestInfo>,
        redirect_response: Option<Box<ResponseHead>>,
        timestamp: f64,
        wall_time: f64,
    },
    ResponseReceived {
        id: RequestId,
        head: Box<ResponseHead>,
        destination: Destination,
        frame_id: Option<String>,
        loader_id: Option<String>,
        timestamp: f64,
    },
    DataReceived {
        id: RequestId,
        data: Bytes,
        timestamp: f64,
    },
    LoadingFinished {
        id: RequestId,
        encoded_len: u64,
        timestamp: f64,
    },
    LoadingFailed {
        id: RequestId,
        error: NetError,
        canceled: bool,
        destination: Destination,
        timestamp: f64,
    },
    /// A WebSocket connection's progress (`Network.webSocket*`).
    WebSocket {
        id: RequestId,
        /// Boxed: `NetEvent`s of every request stay their size.
        activity: Box<websocket::WebSocketActivity>,
        timestamp: f64,
    },
}

/// A request paused for CDP Fetch interception (request stage).
#[derive(Clone, Debug)]
pub struct PausedRequest {
    pub id: RequestId,
    pub request: RequestInfo,
}

/// A 401/407 challenge. Callbacks run on the I/O thread and must not block.
#[derive(Clone, Debug)]
pub struct AuthChallenge {
    pub id: RequestId,
    pub request: RequestInfo,
    pub origin: String,
    pub scheme: String,
    pub realm: String,
    pub proxy: bool,
}

/// Basic credentials use UTF-8; other schemes return explicit errors. Proxy
/// credentials answered once are kept for the context, like a browser's; there
/// is no server credential cache.
#[derive(Clone)]
pub enum AuthDecision {
    /// Return the challenge response; this headless client has no credential
    /// cache or interactive authentication prompt.
    Default,
    /// Decline credentials and deliver the original 401/407 response.
    CancelAuth,
    ProvideCredentials {
        username: String,
        password: String,
    },
}

#[derive(Clone, Debug)]
pub enum InterceptDecision {
    Continue {
        url: Option<Url>,
        method: Option<Method>,
        headers: Option<HeaderMap>,
        body: Option<Bytes>,
    },
    Fulfill {
        status: u16,
        headers: HeaderMap,
        body: Bytes,
    },
    /// CDP `Network.ErrorReason`, e.g. "Failed", "Aborted", "BlockedByClient".
    Fail(String),
    /// Continue unmodified, then pause the final response (after redirects,
    /// with its whole decoded body) at [`Interceptor::response`] before
    /// anything of it is delivered or observed. Such a response is not cached.
    PauseResponse,
}

/// A response paused at [`Interceptor::response`]: the real status, headers
/// and decoded body of the request's final hop.
#[derive(Clone, Debug)]
pub struct PausedResponse {
    pub id: RequestId,
    pub request: RequestInfo,
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Clone, Debug)]
pub enum ResponseDecision {
    /// Deliver the real response.
    Continue,
    /// Deliver this instead (with the response kind the real one had).
    Fulfill { status: u16, headers: HeaderMap, body: Bytes },
    /// CDP `Network.ErrorReason`.
    Fail(String),
}

/// Fetch-domain interception. `paused` must not block; answer through
/// `reply` whenever the CDP decision arrives. Dropping `reply` fails the
/// request with net::ERR_FAILED.
///
/// Authentication is opt-in. Request cancellation or client shutdown closes
/// pending reply receivers and emits exactly one terminal event. Replacing the
/// interceptor affects subsequent hops; embedders must resolve/cancel already
/// paused requests when disabling interception. Never retain a NetClient clone
/// inside its interceptor (that would prevent last-client shutdown).
pub trait Interceptor: Send + Sync {
    fn paused(&self, req: PausedRequest, reply: oneshot::Sender<InterceptDecision>);
    /// The response of a request `paused` answered with
    /// [`InterceptDecision::PauseResponse`]. Must not block; dropping `reply`
    /// fails the request.
    fn response(&self, _resp: PausedResponse, reply: oneshot::Sender<ResponseDecision>) {
        let _ = reply.send(ResponseDecision::Continue);
    }
    fn handles_auth(&self) -> bool {
        false
    }
    /// Opt-in: `paused` may be called for a request's first hop on the
    /// thread that starts the request, and the thread that answers then
    /// delivers a `Fulfill` or a failure itself (no I/O thread, no async
    /// runtime around either call). Asked once per request.
    fn pauses_on_caller(&self) -> bool {
        false
    }
    fn auth_required(&self, _challenge: AuthChallenge, reply: oneshot::Sender<AuthDecision>) {
        let _ = reply.send(AuthDecision::Default);
    }
}

enum Cmd {
    /// The request, its sink, when the caller started it, and what the
    /// caller's thread already did of its first hop ([`Staged`]).
    Fetch(RequestId, Box<Request>, ResponseSink, Instant, Option<Staged>),
    Preconnect(Box<Request>),
    Cancel(RequestId),
    WebSocket(Box<websocket::Start>),
    WebTransport(Box<webtransport::Start>),
}

struct IoChannel {
    sender: mpsc::UnboundedSender<Cmd>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Allowed to spawn the I/O thread on demand (initially true, cleared while
    /// suspended for fork or dropped, restored by [`resume_after_fork`]).
    can_spawn: bool,
    shared: Arc<Shared>,
    cookies: Arc<Mutex<CookieJar>>,
}

impl IoChannel {
    fn ensure_io_thread(&mut self) -> std::io::Result<()> {
        if self.thread.is_some() {
            return Ok(());
        }
        if !self.can_spawn || self.shared.suspending.load(Ordering::Acquire) {
            return Err(std::io::Error::other("network thread stopped"));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let (s2, c2) = (self.shared.clone(), self.cookies.clone());
        let live = LiveIoThread::enter();
        let thread = std::thread::Builder::new().name("pyro-net-io".into()).spawn(move || io_main(rx, s2, c2, live))?;
        self.sender = tx;
        self.thread = Some(thread);
        self.can_spawn = false;
        Ok(())
    }

    fn send(&mut self, cmd: Cmd) -> Result<(), mpsc::error::SendError<Cmd>> {
        if matches!(cmd, Cmd::Cancel(_)) && self.thread.is_none() {
            return Ok(());
        }
        if self.ensure_io_thread().is_err() {
            return Err(mpsc::error::SendError(cmd));
        }
        self.sender.send(cmd)
    }
}

struct Inner {
    /// Channel and lazily-spawned I/O thread handle (`ensure_io_thread`).
    tx: Mutex<IoChannel>,
    next_id: AtomicU64,
    cookies: Arc<Mutex<CookieJar>>,
    shared: Arc<Shared>,
    activity: Arc<Mutex<ActivityMap>>,
    /// Requests paused at the request stage off the I/O thread
    /// ([`LocalPause`]), until their decision arrives.
    local: Mutex<HashMap<RequestId, Arc<LocalPause>>>,
    /// Hooks of requests something other than the network answers (a service worker streaming a
    /// response): [`NetClient::cancel`] runs the request's, so the answerer learns that the
    /// consumer is gone.
    cancel_hooks: Mutex<HashMap<RequestId, Box<dyn FnOnce() + Send>>>,
}

/// Request activity of one loader (document) on this client: requests started
/// with that `Request::loader_id` and not yet terminal. Lets the browser detect
/// network idleness without racing the I/O thread's event publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetActivity {
    pub inflight: usize,
    /// Established successful text/event-stream responses that remain in flight.
    pub event_streams: usize,
    /// When `inflight` last reached 0, if it is 0 now.
    pub idle_since: Option<Instant>,
    /// When `inflight` last reached at most 2, if it is at most 2 now.
    pub almost_idle_since: Option<Instant>,
}

#[derive(Default)]
struct ActivityMap {
    loaders: HashMap<String, LoaderActivity>,
    generation: u64,
    /// Requests tracked so far, over every loader. Each takes the count as
    /// its `order`, so one reading splits the requests in flight into those
    /// started before it and those started after ([`NetClient::request_mark`]).
    started: u64,
    /// Invoked outside the lock when a loader's `inflight` count drops to 0.
    on_idle: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct LoaderActivity {
    /// Tells this entry from an earlier one of the same loader that was
    /// forgotten: that one's requests must not touch it.
    generation: u64,
    counts: NetActivity,
    inflight: Vec<InFlight>,
}

/// A request in flight for a loader.
struct InFlight {
    id: RequestId,
    /// Its place among the requests the client tracked ([`ActivityMap::started`]).
    order: u64,
    /// An established event stream.
    stream: bool,
}

/// Decrements its loader's activity exactly once, when pyro-net drops the
/// request's sink after the terminal event (finished, failed, canceled, aborted
/// or shutdown). A forgotten loader's late terminals do not touch a newer entry.
struct ActivityGuard {
    event_stream: bool,
    map: Arc<Mutex<ActivityMap>>,
    loader: String,
    generation: u64,
    order: u64,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        let wake = {
            let mut map = self.map.lock().unwrap();
            let mut became_idle = false;
            if let Some(l) = map.loaders.get_mut(&self.loader) {
                if l.generation == self.generation {
                    l.inflight.retain(|r| r.order != self.order);
                    let a = &mut l.counts;
                    a.inflight = a.inflight.saturating_sub(1);
                    if self.event_stream {
                        a.event_streams = a.event_streams.saturating_sub(1);
                    }
                    let now = Instant::now();
                    if a.inflight == 0 && a.idle_since.is_none() {
                        a.idle_since = Some(now);
                        became_idle = true;
                    }
                    if a.inflight <= 2 && a.almost_idle_since.is_none() {
                        a.almost_idle_since = Some(now);
                    }
                }
            }
            if became_idle { map.on_idle.clone() } else { None }
        };
        if let Some(wake) = wake {
            wake();
        }
    }
}

struct Shared {
    /// The I/O thread is stopping for a fork, not for good: keep observers open.
    suspending: std::sync::atomic::AtomicBool,
    config: NetConfig,
    settings: Mutex<NetSettings>,
    observers: Subscriptions,
    interceptor: Mutex<Option<Arc<dyn Interceptor>>>,
    cache: Mutex<crate::cache::HttpCache>,
    /// Compression dictionaries (RFC 9842) responses registered.
    dictionaries: Mutex<crate::dictionary::Dictionaries>,
    /// The session's HTTP Basic credentials (`Authorization` values the servers' realms accepted).
    basic_auth: Mutex<crate::auth::BasicSessions>,
    /// Set once any Basic credentials were stored: until then requests skip the lock.
    basic_auth_stored: std::sync::atomic::AtomicBool,
    /// `Accept-CH`: the client hints each origin asked for, for the session.
    client_hints: Mutex<crate::client_hints::Store>,
    /// `Clear-Site-Data` that named the prefetch cache (`"prefetchCache"`, `"cache"`, `"*"`): the
    /// serialized origin of the response and when it arrived (the newest 64).
    prefetch_clears: Mutex<Vec<(String, Instant)>>,
    /// `Clear-Site-Data` that named `"cache"` or `"*"`: `(origin, top_level_site, timestamp)` for
    /// partitioning-aware BFCache eviction.
    bfcache_clears: Mutex<Vec<(String, Option<String>, Instant)>>,
    /// Where `Clear-Site-Data: "storage"` goes (called on the network thread with the serialized origin of the
    /// response; the embedder posts the clearing to wherever the storage lives).
    clear_storage: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    /// Where `Clear-Site-Data: "cookies"` goes (called on the network thread with the serialized origin).
    clear_cookies: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    /// Where cross-site partitioned `Clear-Site-Data: "storage"` goes (`origin^top-level-site`).
    clear_storage_partition: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    /// Where `Clear-Site-Data: "executionContexts"` goes (called on the network thread with the serialized origin).
    clear_execution_contexts: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    /// Device Bound Session Credentials: this context's sessions and the key maker.
    dbsc: Mutex<crate::dbsc::State>,
    /// Whether `dbsc` holds a session: until then no request looks at it.
    dbsc_active: std::sync::atomic::AtomicBool,
    /// Called when a DBSC registration stores a session (`DeviceBoundSessionRegistrationObserver`).
    dbsc_observer: Mutex<Option<Arc<dyn Fn(crate::dbsc::DbscObservedSession) + Send + Sync>>>,
    epoch: Instant,
    /// `Security.setIgnoreCertificateErrors`: HTTPS requests skip certificate
    /// verification (handshake signatures are still checked).
    ignore_certificate_errors: std::sync::atomic::AtomicBool,
    /// Woken when `settings` or the interceptor change: WebTransport sessions, which the interceptor cannot see, close
    /// when the context goes offline or gets an interceptor.
    network_changed: tokio::sync::Notify,
    proxy: Option<Arc<ProxyState>>,
    /// The configured `User-Agent` and `Accept-Language` as header values,
    /// built once (a request without overrides sends them as they are).
    default_user_agent: Option<HeaderValue>,
    default_accept_language: Option<HeaderValue>,
    /// Network Error Logging policies and where `Report-To` headers and reports go (`crate::nel`).
    nel: crate::nel::Nel,
    /// Opaque Response Blocking: the URLs this context's responses sniffed as media (`crate::orb`).
    orb_media: Arc<crate::orb::MediaSeen>,
    /// The TLS settings and sessions of this context's connections (see [`ContextTls`]).
    tls: ContextTls,
    /// Shared DNS resolver (in-flight dedup + short-TTL cache) across all pooled clients and WebSockets.
    resolver: crate::timing::TimedResolver,
    /// Fast-path atomic flags to skip mutex locks on empty/unset hot paths.
    has_interceptor: std::sync::atomic::AtomicBool,
    has_client_hints: std::sync::atomic::AtomicBool,
    has_dictionaries: std::sync::atomic::AtomicBool,
    offline: std::sync::atomic::AtomicBool,
    cache_disabled: std::sync::atomic::AtomicBool,
    settings_default: std::sync::atomic::AtomicBool,
}

impl Shared {
    fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }
    fn emit(&self, ev: NetEvent) {
        self.observers.emit(ev);
    }
    fn emit_with(&self, f: impl FnOnce() -> NetEvent) {
        if self.observers.observed() {
            self.observers.emit(f());
        }
    }
    fn observed(&self) -> bool {
        self.observers.observed()
    }

    /// A whole response at once: its events to the observers and to `sink`.
    fn deliver_body(
        &self,
        id: RequestId,
        req: &Request,
        head: ResponseHead,
        body: Bytes,
        sink: &mut dyn FnMut(ResponseEvent),
    ) -> Result<(), NetError> {
        if body.len() > req.max_body.unwrap_or(self.config.max_body) {
            return Err(NetError::TooLarge);
        }
        // Opaque Response Blocking of a response held whole (an interceptor's, a static file's).
        let body = if orb_check_whole(&self.orb_media, req, &head, &body)? { Bytes::new() } else { body };
        let observed = self.observed();
        if observed {
            self.emit(NetEvent::ResponseReceived {
                id,
                head: Box::new(head.clone()),
                destination: req.destination,
                frame_id: req.frame_id.clone(),
                loader_id: req.loader_id.clone(),
                timestamp: self.now(),
            });
        }
        sink(ResponseEvent::Response(head));
        let len = body.len() as u64;
        if !body.is_empty() {
            if observed {
                self.emit(NetEvent::DataReceived { id, data: body.clone(), timestamp: self.now() });
            }
            sink(ResponseEvent::Data(body));
        }
        if observed {
            self.emit(NetEvent::LoadingFinished { id, encoded_len: len, timestamp: self.now() });
        }
        sink(ResponseEvent::Finished { encoded_len: len, decoded_len: len });
        Ok(())
    }

    /// An interceptor's `Fulfill`: the response it gave, served as it is.
    fn fulfill(
        &self,
        id: RequestId,
        req: &Request,
        status: u16,
        headers: HeaderMap,
        body: Bytes,
        sink: &mut dyn FnMut(ResponseEvent),
    ) -> Result<(), NetError> {
        let status = StatusCode::from_u16(status).map_err(|_| NetError::Other("invalid status".into()))?;
        crate::timing::served_locally();
        let head = response_head(&req.url, status, headers, ResponseKind::Basic, false);
        self.deliver_body(id, req, head, body, sink)
    }

    /// The request headers of one hop; `site` is its `Sec-Fetch-Site`,
    /// `same_origin` whether the hop is same-origin to the requester.
    fn build_headers(
        &self,
        cookies: &Mutex<CookieJar>,
        req: &Request,
        referrer: Option<&Url>,
        origin_url: Option<&Url>,
        cors_cross: bool,
        site: FetchSite,
        // pyro: the hop is same-origin and the response's tainting is "basic" (no hop of a no-cors
        // request went to another origin): Fetch includes credentials for "same-origin" then only.
        same_origin: bool,
        origin_tainted: bool,
        redirected: bool,
    ) -> HeaderMap {
        // Fast path: when no runtime settings override is active, avoid locking `self.settings`.
        let settings_guard = if self.settings_default.load(Ordering::Acquire) {
            None
        } else {
            Some(self.settings.lock().unwrap())
        };
        let mut h = if req.headers.is_empty() {
            HeaderMap::with_capacity(14)
        } else {
            let mut m = req.headers.clone();
            m.reserve(14);
            m
        };
        // `Sec-Speculation-Tags` of a speculation-rules prefetch goes to same-site hops only (per
        // hop: a redirect to the initiator's site has it again, one to another site has not).
        if h.contains_key(SEC_SPECULATION_TAGS)
            && !req.referrer.as_ref().is_some_and(|r| crate::cookies::partition_key_eq(r, &req.url))
        {
            h.remove(SEC_SPECULATION_TAGS);
        }
        let settings_ua = settings_guard.as_ref().and_then(|s| s.user_agent.as_deref());
        let ua = match settings_ua {
            Some(ua) => HeaderValue::from_str(ua).ok(),
            None => self.default_user_agent.clone(),
        };
        if let Some(v) = req.defaults.user_agent.clone().or(ua) {
            h.entry(header::USER_AGENT).or_insert(v);
        }
        h.entry(header::ACCEPT).or_insert(HeaderValue::from_static(default_accept(req.destination)));
        let lang = match settings_guard.as_ref().and_then(|s| s.accept_language.as_deref()) {
            Some(lang) => HeaderValue::from_str(lang).ok(),
            None => self.default_accept_language.clone(),
        };
        if let Some(v) = req.defaults.accept_language.clone().or(lang) {
            h.entry(header::ACCEPT_LANGUAGE).or_insert(v);
        }
        let trustworthy = crate::cookies::is_trustworthy(&req.url);
        if trustworthy {
            if let Some(hints) = &req.defaults.client_hints {
                for (name, value) in hints.iter() {
                    h.entry(name.clone()).or_insert_with(|| value.clone());
                }
            }
            // UA Client Hints: the low-entropy ones go to every potentially trustworthy request of an agent
            // that is not overridden (an override without metadata sends none, as Chrome); `Accept-CH`
            // adds what the origin asked for to its own requests (a navigation's, or a same-origin context's).
            let default_agent = req.defaults.user_agent.is_none() && settings_ua.is_none() && req.defaults.client_hints.is_none();
            if default_agent {
                for (name, value) in crate::client_hints::low_entropy() {
                    h.entry(name).or_insert(value);
                }
            }
            let has_stored_hints = self.has_client_hints.load(Ordering::Acquire);
            if has_stored_hints || req.defaults.ch_meta.is_some() {
                // A nested navigation has no origin of its own to be "same-origin" to: the target's persisted set (it
                // is keyed by origin only, and may hold what the target stored as a top-level site) must not
                // follow a third-party embed. The main frame's origin speaks for its frames: its own set goes to a
                // frame of that origin embedded by a document of it, anything else only by delegation below.
                let framed = matches!(req.destination, Destination::Iframe | Destination::Object | Destination::Embed);
                let target_origin_cell = std::cell::OnceCell::new();
                let target_origin = || -> &str {
                    target_origin_cell.get_or_init(|| req.url.origin().ascii_serialization()).as_str()
                };
                if has_stored_hints && !req.cross_site_prefetch && !req.defaults.no_accept_ch {
                    let own_set_allowed = if framed {
                        let target = target_origin();
                        req.defaults.ch_top_origin.as_deref() == Some(target) && req.defaults.embedder_origin.as_deref() == Some(target)
                    } else {
                        req.destination == Destination::Document || same_origin
                    };
                    if own_set_allowed {
                        let denied = req.defaults.ch_denied.as_deref().map_or(&[][..], |v| v.as_slice());
                        self.client_hints.lock().unwrap().add_to_unless(&req.url, default_agent, denied, req.defaults.ch_viewport, req.defaults.ch_width, &mut h);
                    }
                    // Another origin's request: the hints the requesting top-level document's own `Permissions-Policy`
                    // header delegates to it (a document that names no `ch-*` feature delegates nothing).
                    if let Some(delegation) = req.defaults.ch_delegation.as_deref() {
                        if (!same_origin || framed || delegation.top_origin != target_origin())
                            && req.destination != Destination::Document
                        {
                            self.client_hints.lock().unwrap().add_delegated(&req.url, delegation, same_origin && !framed, default_agent, req.defaults.ch_viewport, req.defaults.ch_width, &mut h);
                        }
                    }
                }
                // The document's own `<meta http-equiv="Accept-CH">` / `"Delegate-CH"` elements: its requests, not a
                // navigation's, which a meta cannot reach.
                if let Some(meta) = req.defaults.ch_meta.as_deref() {
                    if req.destination != Destination::Document && !req.cross_site_prefetch && !req.defaults.no_accept_ch {
                        let denied = req.defaults.ch_denied.as_deref().map_or(&[][..], |v| v.as_slice());
                        // The requesting document: for a nested navigation the embedding one (the request itself has no
                        // origin), else the request's own; with neither, the request is the browser's own to its origin.
                        let doc_origin = if framed { req.defaults.embedder_origin.as_deref() } else { req.origin.as_deref() };
                        let target = target_origin();
                        let doc_origin = doc_origin.or_else(|| (!framed && same_origin).then_some(target));
                        let to_own_origin = doc_origin == Some(target);
                        meta.add_to(&req.url, doc_origin, to_own_origin, framed, default_agent, denied, req.defaults.ch_viewport, req.defaults.ch_width, &mut h);
                    }
                }
            }
        }
        // Fetch: a ranged request asks for the bytes as stored.
        let ranged = req.headers.contains_key(header::RANGE);
        // RFC 9842: a same-origin or CORS request to a potentially
        // trustworthy URL offers its best dictionary.
        h.remove(crate::dictionary::AVAILABLE_DICTIONARY);
        h.remove(crate::dictionary::DICTIONARY_ID);
        let mut offered = false;
        if !ranged
            && trustworthy
            && (same_origin || cors_cross)
            && self.has_dictionaries.load(Ordering::Acquire)
        {
            // `match-dest` names Fetch destinations: "" for none, and a dictionary's own.
            let dest = match (req.destination, crate::referrer::fetch_dest(req.destination)) {
                (Destination::CompressionDictionary, _) => "compression-dictionary",
                (_, "empty") => "",
                (_, dest) => dest,
            };
            let dictionaries = self.dictionaries.lock().unwrap();
            if let Some((dict, id)) = dictionaries.best(req.top_level_site.as_deref(), &req.url, dest, wall_time()) {
                h.insert(crate::dictionary::AVAILABLE_DICTIONARY, dict.hash_header.clone());
                offered = true;
                if let Some(v) = id.and_then(crate::dictionary::id_header) {
                    h.insert(crate::dictionary::DICTIONARY_ID, v);
                }
            }
        }
        let encodings = if ranged {
            "identity"
        } else if offered {
            "gzip, deflate, br, zstd, dcb, dcz"
        } else {
            "gzip, deflate, br, zstd"
        };
        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(encodings));
        if req.body.as_ref().is_none_or(Bytes::is_empty) && matches!(req.method, Method::POST | Method::PUT) {
            h.entry(header::CONTENT_LENGTH).or_insert(HeaderValue::from_static("0"));
        }
        if let Some(origin) = &req.origin {
            if cors_cross || !matches!(req.method, Method::GET | Method::HEAD) {
                let value = if origin_tainted
                    || (req.mode != RequestMode::Cors
                        && (req.referrer_policy == crate::referrer::ReferrerPolicy::NoReferrer
                            || (req.referrer_policy == crate::referrer::ReferrerPolicy::SameOrigin
                                && !same_origin)))
                {
                    "null"
                } else {
                    origin.as_str()
                };
                if let Ok(v) = HeaderValue::from_str(value) {
                    h.insert(header::ORIGIN, v);
                }
            }
        }
        if let Some(r) = referrer {
            // A serialized URL is ASCII: borrow when no stripping was needed, else take the owned buffer.
            if let Some(v) = crate::referrer::referrer_for_cow(r, &req.url, req.referrer_policy).and_then(|v| match v {
                Cow::Borrowed(s) => HeaderValue::from_str(s).ok(),
                Cow::Owned(s) => HeaderValue::from_maybe_shared(Bytes::from(s)).ok(),
            }) {
                h.entry(header::REFERER).or_insert(v);
            }
        }
        // Fetch Metadata, to potentially trustworthy URLs as in Chrome.
        if trustworthy {
            h.insert(SEC_FETCH_SITE, HeaderValue::from_static(site.as_str()));
            h.insert(SEC_FETCH_MODE, HeaderValue::from_static(crate::referrer::fetch_mode(req.mode, req.destination)));
            let dest = if req.is_prefetch_as_fetch {
                "fetch"
            } else if req.destination == Destination::Iframe && req.is_frame_element {
                "frame"
            } else {
                crate::referrer::fetch_dest(req.destination)
            };
            h.insert(SEC_FETCH_DEST, HeaderValue::from_static(dest));
            // (A prefetch is not a user's navigation: no `Sec-Fetch-User`.)
            if ((req.user_activated && matches!(req.destination, Destination::Document | Destination::Iframe))
                || (site == FetchSite::None && !req.is_history_navigation && req.destination == Destination::Document))
                && !h.contains_key(SEC_PURPOSE)
            {
                h.insert(SEC_FETCH_USER, HeaderValue::from_static("?1"));
            }
            // Storage Access API: a cross-site request (not a top-level navigation) that carries credentials says whether its
            // document has storage access for the target's site.
            if site == FetchSite::CrossSite
                && req.destination != Destination::Document
                && includes_credentials(req.hop_credentials(same_origin), same_origin) {
                let access = req.defaults.cookie_blocking.as_ref().map_or("none", |b| b.storage_access(&req.url));
                h.insert(SEC_FETCH_STORAGE_ACCESS, HeaderValue::from_static(access));
            }
        }
        // Cookies.
        // (`same_origin` is the hop's response tainting being "basic": `includes_credentials`.)
        let send_cookies = includes_credentials(req.hop_credentials(same_origin), same_origin);
        if send_cookies && !req.cross_site_prefetch && !h.contains_key(header::COOKIE) && !cookies_blocked(req, &req.url) {
            let cookie = {
                let mut jar = jar_of(req, cookies).lock().unwrap();
                if jar.is_empty() {
                    None
                } else {
                    let (ctx, ancestor) = cookie_site_context(req, origin_url, site, redirected);
                    let partition = request_cookie_partition(req, &req.url);
                    jar.header_value_for_context(&req.url, ctx, crate::cookies::now_secs(), partition.as_deref(), ancestor)
                }
            };
            if let Some(c) = cookie {
                h.insert(header::COOKIE, c);
            }
        }
        if let Some(settings) = &settings_guard {
            for (k, v) in settings.extra_headers.iter() {
                h.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in req.defaults.extra_headers.iter() {
            h.insert(k.clone(), v.clone());
        }
        h
    }

    /// Effective cache mode, applying the Fetch "HTTP-network-or-cache fetch"
    /// request header rules and Network.setCacheDisabled.
    fn cache_mode(&self, req: &Request, headers: &mut HeaderMap) -> CacheMode {
        let disabled = req.defaults.cache_disabled || self.cache_disabled.load(Ordering::Acquire);
        let mut mode = if disabled { CacheMode::NoStore } else { req.cache };
        let conditional = [
            header::IF_MODIFIED_SINCE,
            header::IF_NONE_MATCH,
            header::IF_UNMODIFIED_SINCE,
            header::IF_MATCH,
            header::IF_RANGE,
        ];
        if mode == CacheMode::Default && conditional.iter().any(|h| headers.contains_key(h)) {
            mode = CacheMode::NoStore; // the page's own conditional request passes through untouched
        }
        if mode == CacheMode::NoCache && !headers.contains_key(header::CACHE_CONTROL) {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=0"));
        }
        if matches!(mode, CacheMode::NoStore | CacheMode::Reload) && (disabled || req.cache != CacheMode::Default) {
            headers.entry(header::PRAGMA).or_insert(HeaderValue::from_static("no-cache"));
            headers.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-cache"));
        }
        mode
    }
}

// Each top-level navigation hop selects the destination's partition. An
// iframe or subresource retains the outermost document's site on redirects.
fn request_cookie_partition<'a>(request: &'a Request, url: &Url) -> Option<Cow<'a, str>> {
    if is_top_level_cookie_request(request) {
        crate::cookies::partition_key(url).map(Cow::Owned)
    } else {
        request.top_level_site.as_deref().map(Cow::Borrowed)
    }
}

/// Stack-backed cache partition key (`"{top}\n{frame}[\nx]"`): avoids a heap `String`
/// allocation on every fetch/cache lookup while falling back to `Heap` for >256-byte keys.
enum CachePartition {
    Stack { buf: [u8; 256], len: usize },
    Heap(String),
}

impl std::ops::Deref for CachePartition {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        match self {
            CachePartition::Stack { buf, len } => {
                // SAFETY: `buf[..*len]` is assembled exclusively from valid UTF-8 `&str` slices.
                unsafe { std::str::from_utf8_unchecked(&buf[..*len]) }
            }
            CachePartition::Heap(s) => s.as_str(),
        }
    }
}

/// Fetch "HTTP cache partitions" key of a hop to `url`: the top-level site and the site of the frame
/// that makes the request (Chrome's network isolation key), so that a cross-site iframe's loads of
/// its own URLs are not the embedder's (an embedder could probe what its frame loaded). A
/// navigation's frame site is its target's. `None` when either is unknown (an opaque-origin
/// document, a document the loader could not find): such a request is not cached.
///
/// `initiator_site`: the site of the request's origin as it was handed in (a CORS redirect to another
/// origin taints `request.origin` to "null" for the later hops, which are still the same frame's).
fn cache_partition(request: &Request, url: &Url, initiator_site: Option<&str>) -> Option<CachePartition> {
    let top = request_cookie_partition(request, url)?;
    let is_nav = request.mode == RequestMode::Navigate;
    let frame: Cow<'_, str> = match request.destination {
        Destination::Document | Destination::Iframe if is_nav => Cow::Owned(crate::cookies::partition_key(url)?),
        _ => Cow::Borrowed(initiator_site?),
    };
    let top_nav = request.destination == Destination::Document && is_nav;
    let cross_ancestor = request.cross_site_ancestor || (!top_nav && top.as_ref() != frame.as_ref());
    let extra = if cross_ancestor { 3 } else { 1 };
    let total = top.len() + frame.len() + extra;
    if total <= 256 {
        let mut buf = [0u8; 256];
        let mut pos = 0;
        buf[pos..pos + top.len()].copy_from_slice(top.as_bytes());
        pos += top.len();
        buf[pos] = b'\n';
        pos += 1;
        buf[pos..pos + frame.len()].copy_from_slice(frame.as_bytes());
        pos += frame.len();
        if cross_ancestor {
            buf[pos..pos + 2].copy_from_slice(b"\nx");
            pos += 2;
        }
        Some(CachePartition::Stack { buf, len: pos })
    } else {
        let mut out = String::with_capacity(total);
        out.push_str(&top);
        out.push('\n');
        out.push_str(&frame);
        if cross_ancestor {
            out.push_str("\nx");
        }
        Some(CachePartition::Heap(out))
    }
}

/// The jar a request reads its cookies from and stores them in: the ephemeral one of a credentialless
/// context (`RequestDefaults::ephemeral_cookies`), else the client's.
fn jar_of<'a>(req: &'a Request, client: &'a Mutex<CookieJar>) -> &'a Mutex<CookieJar> {
    req.defaults.ephemeral_cookies.as_ref().map_or(client, |ephemeral| &*ephemeral.0)
}

/// The requesting document's storage access rules refuse `url` its unpartitioned cookies (a third
/// party the document has no access to). Free for a request without a `CookieBlocking`, which is
/// every request of a context that set no rule.
fn cookies_blocked(request: &Request, url: &Url) -> bool {
    request.defaults.cookie_blocking.as_ref().is_some_and(|b| b.blocks(url))
}

/// The SameSite context a request's cookies are chosen in, and whether it runs below a cross-site
/// ancestor (the partition test): shared by the `Cookie` header and Device Bound Session
/// Credentials' "is a bound cookie missing from this request".
fn is_top_level_cookie_request(req: &Request) -> bool {
    (req.destination == Destination::Document && req.mode == RequestMode::Navigate) || req.is_top_level_navigation
}

fn cookie_site_context(req: &Request, origin_url: Option<&Url>, site: FetchSite, redirected: bool) -> (SiteContext, bool) {
    let top = is_top_level_cookie_request(req);
    let safe = matches!(req.method, Method::GET | Method::HEAD);
    let ancestor = cookie_partition_cross_site(req, &req.url);
    let ctx = if !top && (req.cross_site_ancestor || req.destination == Destination::Iframe && ancestor) {
        SiteContext::CrossSite
    } else if top && req.is_reload_navigation && !redirected {
        SiteContext::SameSite
    } else if site == FetchSite::CrossSite {
        if top && safe {
            SiteContext::CrossSiteTopLevelSafe
        } else {
            SiteContext::CrossSite
        }
    } else if req.origin.is_some() && origin_url.is_none() {
        if top && safe {
            SiteContext::CrossSiteTopLevelSafe
        } else {
            SiteContext::CrossSite
        }
    } else {
        site_context(origin_url, &req.url, top, safe)
    };
    (ctx, ancestor)
}

fn cookie_partition_cross_site(request: &Request, url: &Url) -> bool {
    !is_top_level_cookie_request(request)
        && (request.cross_site_ancestor || request.top_level_site.as_deref().is_some_and(|top| {
            !crate::cookies::partition_key_matches(url, top)
        }))
}

/// RFC 6265bis allows a top-level navigation to set any SameSite cookie,
/// even when initiated cross-site and using an unsafe method. Subresource
/// responses remain subject to the request's site-for-cookies.
fn response_cookie_site(request: &Request, url: &Url) -> SiteContext {
    if is_top_level_cookie_request(request) {
        return SiteContext::SameSite;
    }
    if cookie_partition_cross_site(request, url) {
        return SiteContext::CrossSite;
    }
    match request.origin.as_deref().or(request.initiator_origin.as_deref()) {
        Some(origin) => Url::parse(origin).map_or(SiteContext::CrossSite, |origin| site_context(Some(&origin), url, false, false)),
        None => SiteContext::SameSite,
    }
}

/// A response's headers with the values in one allocation of their own.
/// hyper's HTTP/1 parser hands out values that are slices of the connection's
/// read buffer, which grows to 400 KB on a busy connection: a head that is
/// kept (by Cache Storage, by a `Response` a script holds, by the HTTP cache,
/// by the protocol's body store) would keep the buffer it arrived in.
fn own_headers(mut headers: HeaderMap) -> HeaderMap {
    if headers.is_empty() {
        return headers;
    }
    let total: usize = headers.values().map(HeaderValue::len).sum();
    let mut all = Vec::with_capacity(total);
    for value in headers.values() {
        all.extend_from_slice(value.as_bytes());
    }
    let all = Bytes::from(all);
    let mut at = 0;
    for value in headers.values_mut() {
        let len = value.len();
        let own = all.slice(at..at + len);
        at += len;
        // SAFETY: `own` holds the exact bytes of `value`, which hyper built from a parsed header (no NUL, CR or LF;
        // vendor/httparse also lets other C0 controls through, which `HeaderValue::from_bytes` would refuse).
        let mut own = unsafe { HeaderValue::from_maybe_shared_unchecked(own) };
        own.set_sensitive(value.is_sensitive());
        *value = own;
    }
    headers
}

/// A response head as the current request task times it ([`crate::timing`]).
fn response_head(
    url: &Url,
    status: StatusCode,
    headers: HeaderMap,
    kind: ResponseKind,
    redirected: bool,
) -> ResponseHead {
    let (mime, charset, multipart_boundary) = crate::request::extract_mime_info(&headers);
    ResponseHead {
        url: url.clone(),
        status,
        status_text: status.canonical_reason().unwrap_or("").to_owned(),
        headers,
        mime,
        charset,
        multipart_boundary,
        redirected,
        from_cache: false,
        from_prefetch_cache: false,
        kind,
        remote_addr: None,
        protocol: Version::HTTP_11,
        timing: crate::timing::current(),
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.abort_local();
        // Closing the channel stops the I/O loop, which fails in-flight
        // requests with `Aborted` before exiting.
        let thread = {
            let io = self.tx.get_mut().unwrap_or_else(|e| e.into_inner());
            io.can_spawn = false;
            if !io.sender.is_closed() {
                let (dead, _) = mpsc::unbounded_channel();
                io.sender = dead;
            }
            io.thread.take()
        };
        if let Some(t) = thread {
            // The last handle may go on the I/O thread itself (a sink or an
            // upgraded `RequestCanceller` there owned it). A thread cannot
            // join itself: record it so `suspend_for_fork` still waits for it
            // to exit before `fork()`.
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            } else {
                let mut detached = DETACHED_THREADS.lock().unwrap_or_else(|e| e.into_inner());
                detached.retain(|h| !h.is_finished());
                detached.push(t);
            }
        } else {
            // No live I/O thread ran `CloseObservers`, so close observers now.
            self.shared.observers.close();
        }
    }
}

/// Handle to one network context (cookie jar + connection pool + I/O
/// thread). Cheap to clone and `Send`; one per browser context.
#[derive(Clone)]
pub struct NetClient {
    inner: Arc<Inner>,
}

/// Cancels a client's requests without keeping the client alive. For what a
/// request's sink owns: the I/O thread holds a sink until its request ends,
/// so a [`NetClient`] in it would keep that thread, and every request of the
/// client, running after the last handle elsewhere is gone.
#[derive(Clone)]
pub struct RequestCanceller {
    inner: std::sync::Weak<Inner>,
}

impl RequestCanceller {
    /// Upgrades to a [`NetClient`] if the client is still alive (do not store the returned
    /// handle inside a request sink closure).
    pub fn upgrade(&self) -> Option<NetClient> {
        self.inner.upgrade().map(|inner| NetClient { inner })
    }

    /// [`NetClient::cancel`]. Nothing once the client is gone: its requests
    /// failed with `Aborted` then.
    pub fn cancel(&self, id: RequestId) {
        if let Some(inner) = self.inner.upgrade() {
            NetClient { inner }.cancel(id);
        }
    }
}

impl NetClient {
    pub fn new(config: NetConfig) -> std::io::Result<Self> {
        let (dead, _) = mpsc::unbounded_channel();
        let cache = crate::cache::HttpCache::new(config.http_cache_max_bytes, config.http_cache_max_entry_bytes);
        let proxy = config.proxy.clone().map(|p| Arc::new(ProxyState::new(p)));
        let shared = Arc::new(Shared {
            default_user_agent: HeaderValue::from_str(&config.user_agent).ok(),
            default_accept_language: HeaderValue::from_str(&config.accept_language).ok(),
            suspending: std::sync::atomic::AtomicBool::new(false),
            config,
            settings: Mutex::new(NetSettings::default()),
            observers: Subscriptions::default(),
            interceptor: Mutex::new(None),
            cache: Mutex::new(cache),
            dictionaries: Mutex::default(),
            basic_auth: Mutex::default(),
            basic_auth_stored: std::sync::atomic::AtomicBool::new(false),
            client_hints: Mutex::default(),
            prefetch_clears: Mutex::default(),
            bfcache_clears: Mutex::default(),
            clear_storage: Mutex::default(),
            clear_cookies: Mutex::default(),
            clear_storage_partition: Mutex::default(),
            clear_execution_contexts: Mutex::default(),
            dbsc: Mutex::default(),
            dbsc_active: std::sync::atomic::AtomicBool::new(false),
            dbsc_observer: Mutex::default(),
            epoch: Instant::now(),
            ignore_certificate_errors: std::sync::atomic::AtomicBool::new(false),
            network_changed: tokio::sync::Notify::new(),
            proxy,
            nel: Default::default(),
            orb_media: Default::default(),
            tls: ContextTls::new(),
            resolver: crate::timing::TimedResolver::new(),
            has_interceptor: std::sync::atomic::AtomicBool::new(false),
            has_client_hints: std::sync::atomic::AtomicBool::new(false),
            has_dictionaries: std::sync::atomic::AtomicBool::new(false),
            offline: std::sync::atomic::AtomicBool::new(false),
            cache_disabled: std::sync::atomic::AtomicBool::new(false),
            settings_default: std::sync::atomic::AtomicBool::new(true),
        });
        let cookies = Arc::new(Mutex::new(CookieJar::new()));
        let inner = Arc::new(Inner {
            tx: Mutex::new(IoChannel {
                sender: dead,
                thread: None,
                can_spawn: true,
                shared: shared.clone(),
                cookies: cookies.clone(),
            }),
            next_id: AtomicU64::new(1),
            cookies,
            shared,
            activity: Arc::default(),
            local: Mutex::default(),
            cancel_hooks: Mutex::default(),
        });
        let mut clients = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
        clients.retain(|c| c.strong_count() > 0);
        clients.push(Arc::downgrade(&inner));
        Ok(NetClient { inner })
    }

    pub fn cookies(&self) -> &Arc<Mutex<CookieJar>> {
        &self.inner.cookies
    }

    /// Whether a response of `origin` (serialized) named the prefetch cache in `Clear-Site-Data`
    /// (`"prefetchCache"`, `"cache"` or `"*"`) after `since`: the speculation-rules prefetches of
    /// that origin started before then are gone.
    pub fn prefetch_cache_cleared_since(&self, origin: &str, since: Instant) -> bool {
        self.inner.shared.prefetch_clears.lock().unwrap().iter().any(|(o, at)| o == origin && *at >= since)
    }
    /// Whether `Clear-Site-Data: "cache"` cleared `origin` under `top_level_site` after `since`.
    pub fn bfcache_cleared_since(&self, origin: &str, top_level_site: Option<&str>, since: Instant) -> bool {
        self.inner
            .shared
            .bfcache_clears
            .lock()
            .unwrap()
            .iter()
            .any(|(o, top, at)| o == origin && top.as_deref() == top_level_site && *at >= since)
    }
    /// Whether the jar holds a cookie that a navigation to `url` could send, whatever its
    /// `SameSite` (an inclusive check: Chrome refuses a cross-site speculation-rules prefetch of a
    /// URL the user has any cookie for, as its credential-less response would stand in for the
    /// logged-in page).
    pub fn has_cookies_for(&self, url: &Url) -> bool {
        // Stored Basic credentials for the URL count as well: a navigation would send them, so a
        // credential-less response must not stand in for it.
        if self.inner.shared.basic_auth_stored.load(std::sync::atomic::Ordering::Relaxed)
            && self.inner.shared.basic_auth.lock().unwrap().knows(url)
        {
            return true;
        }
        let mut jar = self.inner.cookies.lock().unwrap();
        if jar.is_empty() {
            return false;
        }
        let partition = crate::cookies::partition_key(url);
        jar.header_for_context(url, SiteContext::SameSite, crate::cookies::now_secs(), partition.as_deref(), false).is_some()
    }
    /// The `Cookie` header a same-site navigation to `url` would send now (`None`: none): what a
    /// prerender is compared against at activation, so a cookie added, changed or removed since
    /// (a logout elsewhere, `Clear-Site-Data: "cookies"`) is seen whatever its attributes.
    pub fn cookie_fingerprint(&self, url: &Url) -> Option<String> {
        let mut jar = self.inner.cookies.lock().unwrap();
        let partition = crate::cookies::partition_key(url);
        jar.header_for_context(url, SiteContext::SameSite, crate::cookies::now_secs(), partition.as_deref(), false)
    }
    /// Snapshots the cookie values for `names` that a same-site navigation to `url` would send now.
    pub fn cookie_indices_values(&self, url: &Url, names: &[String]) -> Vec<(String, Option<String>)> {
        let mut jar = self.inner.cookies.lock().unwrap();
        let partition = crate::cookies::partition_key(url);
        jar.cookie_values_for(url, names, SiteContext::SameSite, crate::cookies::now_secs(), partition.as_deref(), false)
    }
    /// Stores the cookies a cross-site prefetch's responses carried (`Request::deferred_cookies`),
    /// as the responses' own hops would have: a navigation uses the prefetch.
    pub fn apply_deferred_cookies(&self, cookies: &[crate::DeferredCookie]) {
        if cookies.is_empty() {
            return;
        }
        let now = crate::cookies::now_secs();
        let mut jar = self.inner.cookies.lock().unwrap();
        for c in cookies {
            jar.set_from_header_in(&c.url, &c.header, crate::cookies::Access::Http, now, c.partition.as_deref(), c.site);
        }
    }
    /// Applies a prerendered top-level document's `Accept-CH` header to the global client hints
    /// cache upon activation.
    pub fn apply_accept_ch(&self, url: &Url, accept_ch: &str) {
        let mut headers = HeaderMap::new();
        if let Ok(val) = HeaderValue::from_str(accept_ch) {
            headers.insert(http::header::HeaderName::from_static("accept-ch"), val);
            let mut store = self.inner.shared.client_hints.lock().unwrap();
            store.response(url, &headers, true, true);
            self.inner.shared.has_client_hints.store(!store.is_empty(), Ordering::Release);
        }
    }
    /// Whether something changes the requests this client sends or answers them itself: an
    /// interceptor (CDP `Fetch`, mocks), offline, a context-wide cache bypass, a user agent,
    /// language or extra headers override. A stored response (a speculation-rules prefetch's)
    /// must not stand in for a request while it is so: the interceptor, the cache setting and
    /// the overrides would not apply to it.
    pub fn alters_requests(&self) -> bool {
        self.inner.shared.has_interceptor.load(Ordering::Acquire)
            || !self.inner.shared.settings_default.load(Ordering::Acquire)
    }
    pub fn config(&self) -> &NetConfig {
        &self.inner.shared.config
    }
    /// Current network settings snapshot.
    pub fn settings(&self) -> NetSettings {
        self.inner.shared.settings.lock().unwrap().clone()
    }
    /// Effective User-Agent (override or configured default).
    pub fn user_agent(&self) -> String {
        let s = self.inner.shared.settings.lock().unwrap();
        s.user_agent.clone().unwrap_or_else(|| self.inner.shared.config.user_agent.clone())
    }
    pub fn update_settings(&self, f: impl FnOnce(&mut NetSettings)) {
        let mut s = self.inner.shared.settings.lock().unwrap();
        f(&mut s);
        self.inner.shared.offline.store(s.offline, Ordering::Release);
        self.inner.shared.cache_disabled.store(s.cache_disabled, Ordering::Release);
        let is_default = !s.offline
            && !s.cache_disabled
            && s.user_agent.is_none()
            && s.accept_language.is_none()
            && s.extra_headers.is_empty();
        self.inner.shared.settings_default.store(is_default, Ordering::Release);
        drop(s);
        self.inner.shared.resolver.clear_cache();
        self.inner.shared.network_changed.notify_waiters();
    }
    /// Accepts any server certificate on later HTTPS connections (CDP
    /// `Security.setIgnoreCertificateErrors`). Connections opened while it
    /// was off stay pooled for requests made while it is off.
    pub fn set_ignore_certificate_errors(&self, ignore: bool) {
        self.inner.shared.ignore_certificate_errors.store(ignore, Ordering::Relaxed);
    }
    /// Subscribes with bounded defaults (1024 events / 8 MiB logical bytes).
    pub fn subscribe(&self) -> NetSubscription {
        self.subscribe_with(SubscriptionLimits::default(), None)
    }
    /// Wake runs on the publishing thread after all observer locks are released,
    /// on empty-to-nonempty and terminal transitions. It should post/coalesce a
    /// browser-loop task. Overflow is explicit and terminates the subscription.
    pub fn subscribe_with(&self, limits: SubscriptionLimits, wake: Option<NetWake>) -> NetSubscription {
        self.inner.shared.observers.subscribe(limits, wake)
    }
    /// The `Accept-CH` hints (and the default UA ones with them) a navigation request to its URL would
    /// carry, for a service worker's `FetchEvent.request.headers` (Client Hints: the worker sees the hints
    /// the browser added to the request it intercepted).
    pub fn navigation_client_hints(&self, req: &Request) -> HeaderMap {
        let mut h = HeaderMap::new();
        if !crate::cookies::is_trustworthy(&req.url)
            || req.cross_site_prefetch
            || !self.inner.shared.has_client_hints.load(Ordering::Acquire)
        {
            return h;
        }
        let default_agent = req.defaults.user_agent.is_none()
            && (self.inner.shared.settings_default.load(Ordering::Acquire)
                || self.inner.shared.settings.lock().unwrap().user_agent.is_none())
            && req.defaults.client_hints.is_none();
        self.inner.shared.client_hints.lock().unwrap().add_to_unless(&req.url, default_agent, &[], req.defaults.ch_viewport, req.defaults.ch_width, &mut h);
        h
    }
    pub fn set_interceptor(&self, i: Option<Arc<dyn Interceptor>>) {
        let mut slot = self.inner.shared.interceptor.lock().unwrap();
        self.inner.shared.has_interceptor.store(i.is_some(), Ordering::Release);
        *slot = i;
        drop(slot);
        self.inner.shared.network_changed.notify_waiters();
    }
    /// Where `Report-To` headers and Network Error Logging reports of this client go
    /// ([`crate::nel::ReportingSink`]); `None`: neither is looked at.
    pub fn set_reporting_sink(&self, sink: Option<Arc<dyn crate::nel::ReportingSink>>) {
        self.inner.shared.nel.set_sink(sink);
    }
    /// Where the origin (serialized) of a response with `Clear-Site-Data: "storage"` goes: the storage (Web
    /// Storage, IndexedDB, Cache Storage, ...) is not the network layer's, so the embedder clears it. Called on
    /// the network thread, before the response reaches its consumer; `None`: the type is ignored.
    pub fn set_clear_storage_sink(&self, sink: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        *self.inner.shared.clear_storage.lock().unwrap() = sink;
    }
    /// Where the origin (serialized) of a response with `Clear-Site-Data: "cookies"` goes.
    pub fn set_clear_cookies_sink(&self, sink: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        *self.inner.shared.clear_cookies.lock().unwrap() = sink;
    }
    /// Where cross-site partitioned `Clear-Site-Data: "storage"` goes (`origin^top-level-site`).
    pub fn set_clear_storage_partition_sink(&self, sink: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        *self.inner.shared.clear_storage_partition.lock().unwrap() = sink;
    }
    /// Where the origin (serialized) of a response with `Clear-Site-Data: "executionContexts"` goes.
    pub fn set_clear_execution_contexts_sink(&self, sink: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        *self.inner.shared.clear_execution_contexts.lock().unwrap() = sink;
    }
    /// Where the key pairs of Device Bound Session Credentials come from; `None` (the default):
    /// `Secure-Session-Registration` is ignored.
    pub fn set_dbsc_keys(&self, keys: Option<Arc<dyn crate::dbsc::KeyFactory>>) {
        self.inner.shared.dbsc.lock().unwrap_or_else(|e| e.into_inner()).keys = keys;
    }
    /// Sets a callback invoked when a loader's in-flight request count drops to 0.
    pub fn set_activity_idle_waker(&self, waker: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.inner.activity.lock().unwrap_or_else(|e| e.into_inner()).on_idle = waker;
    }
    /// Sets the callback invoked when a new DBSC session is registered.
    pub fn set_dbsc_observer_sink(&self, sink: Option<Arc<dyn Fn(crate::dbsc::DbscObservedSession) + Send + Sync>>) {
        *self.inner.shared.dbsc_observer.lock().unwrap_or_else(|e| e.into_inner()) = sink;
    }
    /// Existing DBSC sessions visible to a document at `doc_url`.
    pub fn dbsc_sessions_for(&self, doc_url: &Url) -> Vec<crate::dbsc::DbscObservedSession> {
        let state = self.inner.shared.dbsc.lock().unwrap_or_else(|e| e.into_inner());
        state
            .sessions
            .iter()
            .map(|s| s.observed(self.inner.shared.epoch))
            .filter(|s| s.visible_to(doc_url))
            .collect()
    }
    /// Network.clearBrowserCache: drops every HTTP cache entry of this context.
    pub fn clear_http_cache(&self) {
        self.inner.shared.cache.lock().unwrap().clear();
    }
    /// Drops the HTTP cache entries of every URL at `site` (Bounce Tracking Mitigations).
    pub fn clear_http_cache_site(&self, site: &str) {
        self.inner.shared.cache.lock().unwrap().clear_site(site);
    }
    /// HTTP cache (entries, logical bytes).
    pub fn http_cache_usage(&self) -> (usize, usize) {
        self.inner.shared.cache.lock().unwrap().usage()
    }
    /// Clears the opt-in shared asset cache this client uses (all contexts
    /// sharing it are affected). No-op when sharing is off.
    pub fn clear_shared_asset_cache(&self) {
        if let Some(s) = &self.inner.shared.config.shared_asset_cache {
            s.clear();
        }
    }

    pub fn next_request_id(&self) -> RequestId {
        RequestId(self.inner.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Grows with every request this client starts (WebSocket handshakes
    /// included): two equal readings mean none started between them.
    pub fn requests_started(&self) -> u64 {
        self.inner.next_id.load(Ordering::Relaxed)
    }

    /// Starts a request. `data:` URLs are answered on the I/O thread
    /// without network access so event ordering stays uniform.
    pub fn fetch(&self, req: Request, sink: ResponseSink) -> RequestId {
        let id = self.next_request_id();
        self.fetch_with_id(id, req, sink);
        id
    }

    /// Initiates an HTTP/TLS preconnect for `req` (when allowed by policy and scheme).
    pub fn preconnect(&self, req: Request) {
        if req.csp.as_ref().is_some_and(|csp| csp.blocks_request()) {
            return;
        }
        let _ = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Cmd::Preconnect(Box::new(req)));
    }

    pub fn fetch_with_id(&self, id: RequestId, req: Request, sink: ResponseSink) {
        let sink = match req.loader_id.clone() {
            Some(loader) => self.track(id, loader, sink),
            None => sink,
        };
        // A request its initiator's CSP check blocked (`RequestCsp::blocked`): a network
        // error, never sent.
        if req.csp.as_ref().is_some_and(|csp| csp.blocks_request()) {
            let mut sink = sink;
            sink(ResponseEvent::Failed(NetError::Blocked(crate::csp::BLOCKED_BY_CSP.into())));
            return;
        }
        // CSP: the response's URL (a cache's, an interceptor's) is checked as well as each hop.
        let sink = match &req.csp {
            Some(csp) => crate::csp::guard_sink(csp.clone(), sink),
            None => sink,
        };
        let start = Instant::now();
        if self.inner.has_interceptor_fast(&req) {
            let req = Box::new(req);
            match self.inner.local_interceptor(&req) {
                Some(interceptor) => LocalPause::start(&self.inner, interceptor, id, req, sink, start),
                None => self.inner.send_fetch(id, req, sink, start, None),
            }
            return;
        }
        if let Some(sink) = self.inner.try_cache_direct(&req, sink, start) {
            self.inner.send_fetch(id, Box::new(req), sink, start, None);
        }
    }

    /// Counts a started request for `loader` (synchronously, on the caller's
    /// thread) and ties the matching decrement to the sink's lifetime.
    fn track(&self, id: RequestId, loader: String, mut sink: ResponseSink) -> ResponseSink {
        let (generation, order) = {
            let mut map = self.inner.activity.lock().unwrap();
            let next = map.generation + 1;
            map.started += 1;
            let order = map.started;
            let l = map.loaders.entry(loader.clone()).or_insert_with(|| LoaderActivity {
                generation: next,
                counts: NetActivity { inflight: 0, event_streams: 0, idle_since: None, almost_idle_since: None },
                inflight: Vec::new(),
            });
            let generation = l.generation;
            l.inflight.push(InFlight { id, order, stream: false });
            let a = &mut l.counts;
            a.inflight += 1;
            a.idle_since = None;
            if a.inflight > 2 {
                a.almost_idle_since = None;
            }
            if generation == next {
                map.generation = next;
            }
            (generation, order)
        };
        let mut guard =
            ActivityGuard { event_stream: false, map: self.inner.activity.clone(), loader, generation, order };
        Box::new(move |ev| {
            if !guard.event_stream
                && matches!(&ev, ResponseEvent::Response(head) if head.status.is_success() && head.mime == "text/event-stream")
            {
                let mut map = guard.map.lock().unwrap();
                if let Some(l) = map.loaders.get_mut(&guard.loader) {
                    if l.generation == guard.generation {
                        l.counts.event_streams += 1;
                        if let Some(entry) = l.inflight.iter_mut().find(|r| r.order == guard.order) {
                            entry.stream = true;
                        }
                        guard.event_stream = true;
                    }
                }
            }
            sink(ev)
        })
    }

    /// Current activity of a loader, `None` if it never started a request on
    /// this client (or was forgotten since).
    pub fn activity(&self, loader_id: &str) -> Option<NetActivity> {
        self.inner.activity.lock().unwrap().loaders.get(loader_id).map(|l| l.counts)
    }

    /// A point in this client's request history: the requests it starts for
    /// a loader from now on are the ones [`Self::inflight_after`] counts for
    /// this reading. 0 comes before every request.
    pub fn request_mark(&self) -> u64 {
        self.inner.activity.lock().unwrap().started
    }

    /// A loader's finite requests (established event streams left out, as in
    /// [`NetActivity`]) that were started after `mark` and are still in flight.
    pub fn inflight_after(&self, loader_id: &str, mark: u64) -> usize {
        let map = self.inner.activity.lock().unwrap();
        map.loaders.get(loader_id).map_or(0, |l| l.inflight.iter().filter(|r| r.order > mark && !r.stream).count())
    }

    /// Whether request `id` is still in flight. It stops being so right after
    /// its terminal event (finished, failed, canceled) was handed to its
    /// sink, so a consumer that reads `false` has been given every event of
    /// the request. Also false for a request without a loader, which is not
    /// tracked, and for one whose loader was forgotten.
    pub fn in_flight(&self, id: RequestId) -> bool {
        let map = self.inner.activity.lock().unwrap();
        map.loaders.values().any(|l| l.inflight.iter().any(|r| r.id == id))
    }

    /// Drops a loader's activity entry (e.g. on navigation or page close).
    /// Requests still in flight for it no longer count anywhere.
    pub fn forget_activity(&self, loader_id: &str) {
        self.inner.activity.lock().unwrap().loaders.remove(loader_id);
    }

    /// Aborts a request; its sink receives `Failed(Aborted)` unless it
    /// already finished.
    pub fn cancel(&self, id: RequestId) {
        let hook = self.inner.cancel_hooks.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        if let Some(hook) = hook {
            hook();
        }
        let local = self.inner.local.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        if local.is_some_and(|pause| pause.abort(&self.inner.shared)) {
            return;
        }
        let _ = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Cmd::Cancel(id));
    }

    /// Runs `hook` (once, on the cancelling thread) if `id` is cancelled before [`NetClient::forget_cancel`]:
    /// for a request another party answers, which the network's cancellation does not reach.
    pub fn on_cancel(&self, id: RequestId, hook: Box<dyn FnOnce() + Send>) {
        self.inner.cancel_hooks.lock().unwrap_or_else(|e| e.into_inner()).insert(id, hook);
    }

    /// The answer of `id` ended: its [`NetClient::on_cancel`] hook, if any, goes.
    pub fn forget_cancel(&self, id: RequestId) {
        let hook = self.inner.cancel_hooks.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        drop(hook);
    }

    /// [`NetClient::cancel`] for a request's own sink (see [`RequestCanceller`]).
    pub fn canceller(&self) -> RequestCanceller {
        RequestCanceller { inner: Arc::downgrade(&self.inner) }
    }

    /// Blocking fetch for synchronous XHR. Must not be used while the
    /// caller's thread is needed to answer interception decisions.
    pub fn fetch_blocking(&self, req: Request) -> Result<(ResponseHead, Bytes), NetError> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.fetch(
            req,
            Box::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );
        let mut head = None;
        let mut body = bytes::BytesMut::new();
        loop {
            match rx.recv() {
                Ok(ResponseEvent::Response(h)) => head = Some(h),
                Ok(ResponseEvent::Data(d)) => body.extend_from_slice(&d),
                Ok(ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. }) => {}
                Ok(ResponseEvent::Finished { .. }) => {
                    return head.map(|h| (h, body.freeze())).ok_or(NetError::Other("no response".into()))
                }
                Ok(ResponseEvent::Failed(e)) => return Err(e),
                Err(_) => return Err(NetError::Other("network thread stopped".into())),
            }
        }
    }
}

/// The first hop of a request as its caller's thread left it: the headers
/// built and published (`RequestWillBeSent`), and the interceptor's
/// request-stage decision (`None`: it dropped its reply).
struct Staged {
    headers: HeaderMap,
    decision: Option<InterceptDecision>,
}

impl Inner {
    #[inline]
    fn has_interceptor_fast(&self, req: &Request) -> bool {
        !req.skip_interception && self.shared.has_interceptor.load(Ordering::Acquire)
    }

    /// Caller-thread fast path for a fresh, non-Vary, non-redirect, non-SXG HTTP cache hit.
    /// Avoids the cross-thread mpsc round-trip, tokio task spawn, and `build_headers` allocation.
    /// Returns `None` if served directly; returns `Some(sink)` to fall back to the I/O thread.
    fn try_cache_direct(&self, req: &Request, mut sink: ResponseSink, start: Instant) -> Option<ResponseSink> {
        if req.method != Method::GET
            || !matches!(req.url.scheme(), "http" | "https")
            || req.body.is_some()
            || req.cross_site_prefetch
            || req.defaults.ephemeral_cookies.is_some()
            || req.defaults.web_bundles.is_some()
            || req.defaults.cache_disabled
            || req.defaults.corp_report.is_some()
            || !self.shared.config.static_files.is_empty()
            || self.shared.observed()
            || self.shared.offline.load(Ordering::Acquire)
            || self.shared.cache_disabled.load(Ordering::Acquire)
            || self.shared.dbsc_active.load(Ordering::Acquire)
            || self.shared.basic_auth_stored.load(Ordering::Acquire)
            || matches!(req.cache, CacheMode::NoStore | CacheMode::Reload | CacheMode::NoCache)
            || !req.url.username().is_empty()
            || req.url.password().is_some()
            || crate::secure_context::insecure_step(req.defaults.insecure, req.destination, req.is_imageset, &req.url)
                != crate::secure_context::InsecureStep::Allow
        {
            return Some(sink);
        }
        // Any Cache-Control, Pragma, Range, or conditional request header falls back to full path.
        if req.headers.contains_key(header::CACHE_CONTROL)
            || req.headers.contains_key(header::PRAGMA)
            || req.headers.contains_key(header::RANGE)
            || req.headers.contains_key(header::IF_MODIFIED_SINCE)
            || req.headers.contains_key(header::IF_NONE_MATCH)
            || req.headers.contains_key(header::IF_UNMODIFIED_SINCE)
            || req.headers.contains_key(header::IF_MATCH)
            || req.headers.contains_key(header::IF_RANGE)
        {
            return Some(sink);
        }
        let origin_url = req.origin.as_deref().and_then(|o| Url::parse(o).ok());
        let same_origin = req.origin.is_none()
            || (!req.origin_tainted && origin_url.as_ref().is_some_and(|o| cors::same_origin(o, &req.url)));
        if req.mode == RequestMode::SameOrigin && !same_origin {
            return Some(sink);
        }
        let cors_cross = self.shared.config.enforce_cors && req.mode == RequestMode::Cors && !same_origin;
        if cors_cross && cors::needs_preflight(req) {
            return Some(sink);
        }
        let basic_tainting = same_origin && !(req.mode == RequestMode::NoCors && !same_origin);
        if req.mode == RequestMode::NoCors && !basic_tainting && req.redirect != RedirectMode::Follow && req.destination != Destination::WebIdentity {
            return Some(sink);
        }
        let initiator_site = origin_url.as_ref().and_then(crate::cookies::partition_key);
        let Some(partition) = cache_partition(req, &req.url, initiator_site.as_deref()) else {
            return Some(sink);
        };
        let credentialed = includes_credentials(req.hop_credentials(basic_tainting), basic_tainting)
            || req.headers.contains_key(header::AUTHORIZATION);
        let now = wall_time();
        let cached = self.shared.cache.lock().unwrap().lookup_direct(
            Some(&partition),
            &req.url,
            credentialed,
            req.cache,
            now,
        );
        let Some(cached) = cached else {
            return Some(sink);
        };
        if matches!(req.destination, Destination::Document | Destination::Iframe | Destination::Prefetch)
            && cached.status == StatusCode::OK
            && crate::sxg::classify_content_type(&cached.headers).is_some()
        {
            return Some(sink);
        }
        if let Err(err) = corp_check(req, &req.url, &cached.headers) {
            sink(ResponseEvent::Failed(err));
            return None;
        }
        let kind = if cors_cross {
            if let Err(err) = cors::cors_check(&cached.headers, req.origin.as_deref().unwrap_or("null"), req.credentials) {
                sink(ResponseEvent::Failed(NetError::Cors(err)));
                return None;
            }
            ResponseKind::Cors
        } else if req.mode == RequestMode::NoCors && !basic_tainting {
            ResponseKind::Opaque
        } else {
            ResponseKind::Basic
        };
        if cached.body.len() > req.max_body.unwrap_or(self.shared.config.max_body) {
            sink(ResponseEvent::Failed(NetError::TooLarge));
            return None;
        }
        let timing_origin = if req.destination == Destination::Iframe {
            Some(req.timing_origin.clone().unwrap_or_else(|| {
                req.referrer.as_ref().map_or_else(|| "null".into(), |r| r.origin().ascii_serialization())
            }))
        } else {
            req.timing_origin.clone().or_else(|| req.origin.clone())
        };
        let mut timing = crate::timing::NetTiming {
            start: Some(start),
            fetch_start: Some(start),
            request_start: Some(start),
            response_start: Some(start),
            stored_encoded_len: Some(cached.encoded_len),
            ..Default::default()
        };
        if let Some(requester) = timing_origin.as_deref() {
            timing.timing_allow_checked = true;
            if !crate::timing::timing_allowed(&req.url, &cached.headers, requester) {
                timing.timing_allow_failed = true;
            }
        }
        let head = match cached.mime_info {
            Some(info) => ResponseHead {
                url: req.url.clone(),
                status: cached.status,
                status_text: if cached.protocol == Version::HTTP_2 {
                    String::new()
                } else {
                    cached.status.canonical_reason().unwrap_or("").to_owned()
                },
                headers: cached.headers,
                mime: info.0.clone(),
                charset: info.1.clone(),
                multipart_boundary: info.2.clone(),
                redirected: false,
                from_cache: true,
                from_prefetch_cache: false,
                kind,
                remote_addr: None,
                protocol: Version::HTTP_11,
                timing,
            }
            .over(cached.protocol),
            None => {
                let mut h = response_head(&req.url, cached.status, cached.headers, kind, false).over(cached.protocol);
                h.timing = timing;
                h.from_cache = true;
                h
            }
        };
        let body = match orb_check_whole(&self.shared.orb_media, req, &head, &cached.body) {
            Ok(true) => Bytes::new(),
            Ok(false) => cached.body,
            Err(err) => {
                sink(ResponseEvent::Failed(err));
                return None;
            }
        };
        let decoded_len = body.len() as u64;
        sink(ResponseEvent::Response(head));
        if !body.is_empty() {
            sink(ResponseEvent::Data(body));
        }
        sink(ResponseEvent::Finished { encoded_len: 0, decoded_len });
        None
    }

    /// The interceptor to pause `req` with on the calling thread: one that
    /// allows it is set and the request's first hop reaches its request stage (an
    /// `http(s)` URL the checks before it let through). Any other request
    /// starts on the I/O thread.
    fn local_interceptor(&self, req: &Request) -> Option<Arc<dyn Interceptor>> {
        if req.skip_interception
            || !self.shared.has_interceptor.load(Ordering::Acquire)
            || !matches!(req.url.scheme(), "http" | "https")
            || self.shared.offline.load(Ordering::Acquire)
        {
            return None;
        }
        let interceptor = self.shared.interceptor.lock().unwrap().clone()?;
        if !interceptor.pauses_on_caller() {
            return None;
        }
        Some(interceptor)
    }

    #[allow(dead_code)]
    fn ensure_io_thread(&self) -> std::io::Result<()> {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).ensure_io_thread()
    }

    fn send_fetch(&self, id: RequestId, req: Box<Request>, sink: ResponseSink, start: Instant, staged: Option<Staged>) {
        let sent = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Cmd::Fetch(id, req, sink, start, staged));
        if let Err(mpsc::error::SendError(Cmd::Fetch(_, _, mut sink, _, _))) = sent {
            sink(ResponseEvent::Failed(NetError::Other("network thread stopped".into())));
        }
    }

    /// Fails every request paused off the I/O thread with `Aborted`.
    fn abort_local(&self) {
        let paused: Vec<Arc<LocalPause>> = {
            let mut local = self.local.lock().unwrap_or_else(|e| e.into_inner());
            if local.is_empty() {
                return;
            }
            local.drain().map(|(_, pause)| pause).collect()
        };
        for pause in paused {
            pause.abort(&self.shared);
        }
    }
}

/// A request paused at the request stage of its first hop without the I/O
/// thread: the thread that started it built its headers, published its
/// start and called [`Interceptor::paused`]; the thread that answers runs
/// what the answer asks for. A response the interceptor gives (`Fulfill`)
/// or a failure is delivered there and then; a request that goes on to the
/// network is handed to the I/O thread with its decision ([`Staged`]). An
/// embedder that pauses every request to match it against its patterns
/// would otherwise cross to the I/O thread and back for each one.
///
/// It is its reply's waker: the reply is polled where it is sent or dropped.
struct LocalPause {
    id: RequestId,
    client: std::sync::Weak<Inner>,
    /// Taken by whoever ends the pause: the decision, a cancel, or shutdown.
    state: Mutex<Option<LocalState>>,
}

struct LocalState {
    req: Box<Request>,
    sink: ResponseSink,
    headers: HeaderMap,
    start: Instant,
    reply: oneshot::Receiver<InterceptDecision>,
}

impl LocalPause {
    fn start(
        inner: &Arc<Inner>,
        interceptor: Arc<dyn Interceptor>,
        id: RequestId,
        req: Box<Request>,
        sink: ResponseSink,
        start: Instant,
    ) {
        let shared = &inner.shared;
        let origin_url = req.origin.as_deref().and_then(|o| Url::parse(o).ok());
        let same_origin = req.origin.is_none() || origin_url.as_ref().is_some_and(|o| cors::same_origin(o, &req.url));
        if req.mode == RequestMode::SameOrigin && !same_origin {
            // Refused before its request stage: the I/O thread reports it.
            return inner.send_fetch(id, req, sink, start, None);
        }
        let cors_cross = shared.config.enforce_cors && req.mode == RequestMode::Cors && !same_origin;
        let site = hop_site(&req, origin_url.as_ref());
        let mut headers = shared.build_headers(
            &inner.cookies,
            &req,
            req.referrer.as_ref(),
            origin_url.as_ref(),
            cors_cross,
            site,
            same_origin,
            req.origin_tainted,
            false,
        );
        shared.cache_mode(&req, &mut headers);
        let info = || RequestInfo {
            url: req.url.clone(),
            method: req.method.clone(),
            headers: headers.clone(),
            post_data: req.body.clone(),
            destination: req.destination,
            frame_id: req.frame_id.clone(),
            loader_id: req.loader_id.clone(),
        };
        shared.emit_with(|| NetEvent::RequestWillBeSent {
            id,
            request: Box::new(info()),
            redirect_response: None,
            timestamp: shared.now(),
            wall_time: wall_time(),
        });
        let request = info();
        let (tx, reply) = oneshot::channel();
        let pause = Arc::new(LocalPause {
            id,
            client: Arc::downgrade(inner),
            state: Mutex::new(Some(LocalState { req, sink, headers, start, reply })),
        });
        inner.local.lock().unwrap_or_else(|e| e.into_inner()).insert(id, pause.clone());
        interceptor.paused(PausedRequest { id, request }, tx);
        // A decision made inside `paused` goes to the I/O thread whatever it
        // is: a sink is never called from inside `fetch`.
        pause.poll(true);
    }

    /// Polls the reply and, once it is there, acts on it. `starting`: the
    /// call is the one inside `fetch`.
    fn poll(self: &Arc<Self>, starting: bool) {
        // Without the client the request is already aborted, or about to be.
        let Some(inner) = self.client.upgrade() else { return };
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut state) = slot.take() else { return };
        let waker = std::task::Waker::from(self.clone());
        let mut cx = std::task::Context::from_waker(&waker);
        let decision = match std::future::Future::poll(std::pin::Pin::new(&mut state.reply), &mut cx) {
            std::task::Poll::Pending => {
                *slot = Some(state);
                return;
            }
            std::task::Poll::Ready(decision) => decision.ok(),
        };
        let LocalState { req, mut sink, headers, start, .. } = state;
        let on_io_thread =
            starting || matches!(decision, Some(InterceptDecision::Continue { .. } | InterceptDecision::PauseResponse));
        if on_io_thread {
            // Sent under the lock: a cancel that finds the pause over sends
            // its command after this one.
            inner.send_fetch(self.id, req, sink, start, Some(Staged { headers, decision }));
            drop(slot);
            inner.local.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
            return;
        }
        // The lock is released first: the sink may cancel requests.
        drop(slot);
        inner.local.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        let shared = &inner.shared;
        let result = match decision {
            Some(InterceptDecision::Fulfill { status, headers, body }) => {
                let timing =
                    crate::timing::NetTiming { start: Some(start), fetch_start: Some(start), ..Default::default() };
                crate::timing::FETCH_TIMING.sync_scope(std::cell::Cell::new(timing), || {
                    shared.fulfill(self.id, &req, status, headers, body, &mut sink)
                })
            }
            Some(InterceptDecision::Fail(reason)) => Err(NetError::Blocked(cdp_reason(&reason))),
            _ => Err(NetError::Other("interception dropped".into())),
        };
        if let Err(e) = result {
            fail_local(shared, self.id, &req, &mut sink, e);
        }
    }

    /// Ends the pause with `Aborted`. False when it was over already (the
    /// I/O thread has the request, or it is finished).
    fn abort(&self, shared: &Shared) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(LocalState { req, mut sink, reply, .. }) = state else { return false };
        // A terminal callback must not observe a live interception reply.
        drop(reply);
        fail_local(shared, self.id, &req, &mut sink, NetError::Aborted);
        true
    }
}

impl std::task::Wake for LocalPause {
    fn wake(self: Arc<Self>) {
        self.poll(false);
    }
}

/// The terminal events of a request that failed off the I/O thread.
fn fail_local(shared: &Shared, id: RequestId, req: &Request, sink: &mut ResponseSink, error: NetError) {
    shared.emit(NetEvent::LoadingFailed {
        id,
        canceled: error == NetError::Aborted,
        error: error.clone(),
        destination: req.destination,
        timestamp: shared.now(),
    });
    sink(ResponseEvent::Failed(error));
}

// ---------------------------------------------------------------------------
// I/O thread

type BaseConnector = hyper_rustls::HttpsConnector<ProxyConnector>;
type HttpClient = Client<ProbeConnector<BaseConnector>, Full<Bytes>>;
type PoolEntry = (HttpClient, Arc<H2Sessions>, ProbeConnector<BaseConnector>);

/// How many server names one TLS session store remembers (rustls' own default).
const TLS_SESSION_SERVERS: usize = 256;

/// The TLS settings of one browser context's network client: Mozilla's root certificates (webpki-roots), rustls on
/// ring, and the TLS sessions (1.2 session IDs and tickets, 1.3 tickets) this context's connections made.
///
/// The sessions are the context's own: they live and die with its `NetClient`, so a server never gets a session
/// resumed across two contexts, across the default contexts of two CDP connections, or into a context created after
/// another was disposed. Resumption inside one context works as before. The verified and the
/// certificate-errors-ignored configurations keep separate stores: a session whose certificate was not checked is
/// never resumed by a connection that checks it. A fork child keeps the stores of the clients it was forked with
/// (connections live on the I/O thread, which forks stop and restart).
pub(crate) struct ContextTls {
    verified: Arc<rustls::ClientConfig>,
    /// Built at the first connection made while certificate errors are ignored.
    insecure: std::sync::OnceLock<Arc<rustls::ClientConfig>>,
}

impl ContextTls {
    pub(crate) fn new() -> Self {
        ContextTls { verified: Arc::new(with_own_sessions(base_tls_config(false))), insecure: Default::default() }
    }

    /// The configuration of connections that verify the server certificate.
    pub(crate) fn verified(&self) -> Arc<rustls::ClientConfig> {
        self.verified.clone()
    }

    /// The configuration for [`NetClient::set_ignore_certificate_errors`].
    pub(crate) fn insecure(&self) -> Arc<rustls::ClientConfig> {
        self.insecure.get_or_init(|| Arc::new(with_own_sessions(base_tls_config(true)))).clone()
    }
}

/// `base` with a session store of its own (empty, bounded by [`TLS_SESSION_SERVERS`]) in place of the one that
/// refuses to store anything.
fn with_own_sessions(mut base: rustls::ClientConfig) -> rustls::ClientConfig {
    base.resumption = rustls::client::Resumption::in_memory_sessions(TLS_SESSION_SERVERS);
    base
}

/// The settings every context shares: roots or the any-certificate verifier, provider, protocol versions, no client
/// certificate, no early data. Built once per process and never used as it is: its session store stores nothing,
/// so a connection made from it could not resume (or be resumed into) anything. [`ContextTls`] clones it and
/// replaces nothing but that store.
fn base_tls_config(insecure: bool) -> rustls::ClientConfig {
    static VERIFIED: std::sync::OnceLock<rustls::ClientConfig> = std::sync::OnceLock::new();
    static INSECURE: std::sync::OnceLock<rustls::ClientConfig> = std::sync::OnceLock::new();
    let cell = if insecure { &INSECURE } else { &VERIFIED };
    cell.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("rustls protocol versions");
        let mut config = if insecure {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
                .with_no_client_auth()
        } else {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            builder.with_root_certificates(roots).with_no_client_auth()
        };
        config.resumption = rustls::client::Resumption::disabled();
        config
    })
    .clone()
}

/// Accepts every server certificate, and the handshake signature made with it.
///
/// The signature is not checked either: rustls checks it through webpki, which refuses a certificate it cannot
/// parse (X.509 version 1, as LibreSSL's `openssl req -x509` writes), and with any certificate accepted a
/// valid signature says nothing about who the server is.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// An HTTP(S) client over `tls`, with this context's connect settings. Its
/// HTTP/2 connections are registered in `sessions` (WebSockets over HTTP/2).
fn http_client(
    config: &NetConfig,
    tls: &rustls::ClientConfig,
    proxy: Option<Arc<ProxyState>>,
    sessions: Arc<H2Sessions>,
    resolver: crate::timing::TimedResolver,
) -> (HttpClient, ProbeConnector<BaseConnector>) {
    let mut connector = HttpConnector::new_with_resolver(resolver);
    connector.set_connect_timeout(Some(config.connect_timeout));
    connector.set_nodelay(true);
    connector.enforce_http(false);
    let connector = ProxyConnector::new(connector, proxy, config.connect_timeout);
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls.clone())
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(connector);
    let connector = ProbeConnector::new(connector, sessions);
    // HTTP/1 header names go out Title-Case (`Origin`, `Referer`, `X-Empty`), as Chrome writes them and as WPT's echo
    // handlers compare them (fetch/api/basic/request-headers-case, xhr/setrequestheader-*, xhr/open-referer). `http`
    // lowercases every `HeaderName`, so without this hyper writes `origin:`; HTTP/2 lowercases on the wire anyway.
    // hyper stops at 100 response headers ("message head is too large"); Chrome limits the head's bytes only, and WPT
    // fetch/api/headers/header-values reads 254 echoed headers back. The head is still capped by the 400 KB buffer.
    let client = Client::builder(TokioExecutor::new())
        .pool_idle_timeout(Duration::from_secs(30))
        .http1_title_case_headers(true)
        .http1_max_headers(1024)
        .http2_initial_stream_window_size(2 * 1024 * 1024)
        .http2_initial_connection_window_size(8 * 1024 * 1024)
        .http2_max_frame_size(128 * 1024)
        .build(connector.clone());
    (client, connector)
}

/// Whether a header value holds NUL, CR or LF, the bytes that end or corrupt a header line. A caller that
/// builds a `HeaderValue` without `from_bytes`' check (Fetch's "header value" lets every other control byte
/// through) must not reach the wire with one: see `Io::send` and the WebSocket handshake.
pub(crate) fn has_line_break(headers: &HeaderMap) -> bool {
    headers.values().any(|v| v.as_bytes().iter().any(|&b| matches!(b, 0 | b'\r' | b'\n')))
}

/// The map hyper's HTTP/1 writer reads (`vendor/hyper`, `hyper::ext::HeaderCaseMap`) to write a header
/// name as the author spelled it. A spelling is taken only for a name that is in `headers` and only when
/// it is that name in other ASCII letter case: a request head can then never gain a byte (no CR, LF, NUL,
/// colon or space) from it, whatever the caller passes. A name hyper has no entry for is written Title-Case.
fn header_case_map(headers: &HeaderMap, spelled: &[(http::HeaderName, Bytes)]) -> Option<hyper::ext::HeaderCaseMap> {
    let mut map = None;
    for (name, spelling) in spelled {
        if headers.contains_key(name) && spelling.eq_ignore_ascii_case(name.as_str().as_bytes()) {
            map.get_or_insert_with(hyper::ext::HeaderCaseMap::new).append(name.clone(), spelling.clone());
        }
    }
    map
}

/// Every client of the process, for [`suspend_for_fork`].
static CLIENTS: Mutex<Vec<std::sync::Weak<Inner>>> = Mutex::new(Vec::new());

/// I/O thread handles whose last [`Inner`] was dropped on the I/O thread
/// itself (cannot join themselves), so [`suspend_for_fork`] still joins them.
static DETACHED_THREADS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Count of live `pyro-net-io` threads (incremented before spawn, decremented
/// as the very last action of `io_main`), so [`suspend_for_fork`] cannot miss
/// a thread in the window between `Arc<Inner>` refcount hitting zero and
/// `DETACHED_THREADS` receiving its handle.
static LIVE_IO_THREADS: (Mutex<usize>, std::sync::Condvar) = (Mutex::new(0), std::sync::Condvar::new());

struct LiveIoThread;

impl LiveIoThread {
    fn enter() -> Self {
        let mut count = LIVE_IO_THREADS.0.lock().unwrap_or_else(|e| e.into_inner());
        *count += 1;
        LiveIoThread
    }
}

impl Drop for LiveIoThread {
    fn drop(&mut self) {
        let mut count = LIVE_IO_THREADS.0.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            LIVE_IO_THREADS.1.notify_all();
        }
    }
}

/// Run on an I/O thread once it has been quiet for [`IO_IDLE_RELEASE`]
/// ([`set_idle_release`]).
static IDLE_RELEASE: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// How long an I/O thread stays quiet (no command, no request finishing)
/// before it runs the [`set_idle_release`] hook.
const IO_IDLE_RELEASE: Duration = Duration::from_secs(1);

/// Registers what an I/O thread runs once a second has passed since its
/// last command or finished request: an allocator with per-thread heaps
/// (the executable's) returns the pages of the response buffers the browser
/// freed, which only the thread that allocated them can (a loaded mid-size
/// SPA: 3 MB less).
pub fn set_idle_release(release: fn()) {
    let _ = IDLE_RELEASE.set(release);
}

/// Runs the [`set_idle_release`] hook once per quiet spell of an I/O
/// thread, [`IO_IDLE_RELEASE`] after its last activity, whether or not a
/// request is still open (a long poll or a stream may stay open for good;
/// the hook only returns what is already free). No timer runs while the
/// thread stays quiet after that.
struct IdleRelease {
    /// The thread's last command or finished request.
    last: std::cell::Cell<tokio::time::Instant>,
    /// Whether a release is due (activity since the last one).
    due: std::cell::Cell<bool>,
    wake: tokio::sync::Notify,
}

impl IdleRelease {
    /// Starts the releasing task on this thread's `LocalSet`.
    fn start(release: fn()) -> std::rc::Rc<IdleRelease> {
        let idle = std::rc::Rc::new(IdleRelease {
            last: std::cell::Cell::new(tokio::time::Instant::now()),
            due: std::cell::Cell::new(false),
            wake: tokio::sync::Notify::new(),
        });
        let task = idle.clone();
        tokio::task::spawn_local(async move {
            loop {
                task.wake.notified().await;
                loop {
                    let at = task.last.get() + IO_IDLE_RELEASE;
                    if at <= tokio::time::Instant::now() {
                        break;
                    }
                    tokio::time::sleep_until(at).await;
                }
                task.due.set(false);
                release();
            }
        });
        idle
    }

    /// A command came or a request finished.
    fn touch(&self) {
        self.last.set(tokio::time::Instant::now());
        if !self.due.replace(true) {
            self.wake.notify_one();
        }
    }
}

/// Stops the I/O thread of every client in the process, so that the process
/// can `fork()` (only the calling thread survives a fork). Requests still in
/// flight fail with `Aborted`; cookies, cache and observers are kept. Call
/// [`resume_after_fork`] afterwards, in the parent and in the child.
pub fn suspend_for_fork() {
    loop {
        let clients: Vec<Arc<Inner>> = {
            let mut clients = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
            clients.retain(|c| c.strong_count() > 0);
            clients.iter().filter_map(|c| c.upgrade()).collect()
        };
        let mut threads = Vec::new();
        for inner in clients {
            inner.shared.suspending.store(true, Ordering::Release);
            inner.abort_local();
            let thread = {
                let mut io = inner.tx.lock().unwrap_or_else(|e| e.into_inner());
                io.can_spawn = false;
                if !io.sender.is_closed() {
                    let (dead, _) = mpsc::unbounded_channel();
                    io.sender = dead;
                }
                io.thread.take()
            };
            if let Some(t) = thread {
                threads.push(t);
            }
        }
        {
            let mut detached = DETACHED_THREADS.lock().unwrap_or_else(|e| e.into_inner());
            threads.append(&mut detached);
        }
        if threads.is_empty() {
            let mut count = LIVE_IO_THREADS.0.lock().unwrap_or_else(|e| e.into_inner());
            while *count > 0 {
                count = LIVE_IO_THREADS.1.wait(count).unwrap_or_else(|e| e.into_inner());
            }
            let mut detached = DETACHED_THREADS.lock().unwrap_or_else(|e| e.into_inner());
            threads.append(&mut detached);
            if threads.is_empty() {
                break;
            }
        }
        for t in threads {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }
}

/// Allows I/O threads stopped by [`suspend_for_fork`] to restart lazily on
/// the first real network command.
pub fn resume_after_fork() -> std::io::Result<()> {
    let clients: Vec<Arc<Inner>> =
        CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|c| c.upgrade()).collect();
    for inner in clients {
        let mut io = inner.tx.lock().unwrap_or_else(|e| e.into_inner());
        inner.shared.suspending.store(false, Ordering::Release);
        if io.thread.is_none() {
            io.can_spawn = true;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Eq)]
struct PoolKey {
    insecure: bool,
    partition: String,
    cross_site_ancestor: bool,
    credentialed: bool,
}

#[derive(Copy, Clone, Debug)]
struct PoolKeyRef<'a> {
    insecure: bool,
    partition: &'a str,
    cross_site_ancestor: bool,
    credentialed: bool,
}

trait PoolKeyLike {
    fn parts(&self) -> (bool, &str, bool, bool);
}

impl PoolKeyLike for PoolKey {
    #[inline]
    fn parts(&self) -> (bool, &str, bool, bool) {
        (self.insecure, &self.partition, self.cross_site_ancestor, self.credentialed)
    }
}

impl PoolKeyLike for PoolKeyRef<'_> {
    #[inline]
    fn parts(&self) -> (bool, &str, bool, bool) {
        (self.insecure, self.partition, self.cross_site_ancestor, self.credentialed)
    }
}

impl<'a> std::borrow::Borrow<dyn PoolKeyLike + 'a> for PoolKey {
    #[inline]
    fn borrow(&self) -> &(dyn PoolKeyLike + 'a) {
        self
    }
}

impl PartialEq for PoolKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl std::hash::Hash for PoolKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn PoolKeyLike + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn PoolKeyLike + '_ {}

impl std::hash::Hash for dyn PoolKeyLike + '_ {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<'a> PoolKeyRef<'a> {
    #[inline]
    fn from_request(req: &'a Request, insecure: bool) -> Option<Self> {
        let partition = req.pool_partition.as_deref().or(req.top_level_site.as_deref())?;
        let credentialed = !matches!(req.credentials, Credentials::Omit);
        Some(PoolKeyRef {
            insecure,
            partition,
            cross_site_ancestor: req.cross_site_ancestor,
            credentialed,
        })
    }

    fn to_owned_key(self) -> PoolKey {
        PoolKey {
            insecure: self.insecure,
            partition: self.partition.to_owned(),
            cross_site_ancestor: self.cross_site_ancestor,
            credentialed: self.credentialed,
        }
    }
}

/// Zero-allocation borrowed lookup key for per-origin tables across `pyro-net`.
#[derive(Clone, Debug, Eq)]
pub(crate) struct OriginKey {
    pub(crate) scheme: String,
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl OriginKey {
    #[inline]
    pub(crate) fn from_url(url: &Url) -> Self {
        let r = origin_key_ref(url);
        OriginKey { scheme: r.0.to_owned(), host: r.1.to_owned(), port: r.2 }
    }

    #[inline]
    pub(crate) fn matches_url(&self, url: &Url) -> bool {
        self.parts() == origin_key_ref(url).parts()
    }
}

#[derive(Copy, Clone)]
pub(crate) struct OriginKeyRef<'a>(pub(crate) &'a str, pub(crate) &'a str, pub(crate) u16);

impl<'a> OriginKeyRef<'a> {
    /// Parses a serialized tuple origin (`scheme://host[:port]`) without allocating.
    #[inline]
    pub(crate) fn from_serialized(origin: &'a str) -> Option<Self> {
        let (scheme, rest) = origin.split_once("://")?;
        let default_port = match scheme {
            "http" | "ws" => 80,
            "https" | "wss" => 443,
            "ftp" => 21,
            _ => return None,
        };
        let (host, port_opt) = if rest.starts_with('[') {
            let end = rest.find(']')?;
            let host = &rest[..=end];
            let tail = &rest[end + 1..];
            if tail.is_empty() {
                (host, None)
            } else {
                (host, Some(tail.strip_prefix(':')?))
            }
        } else if let Some((h, p)) = rest.split_once(':') {
            (h, Some(p))
        } else {
            (rest, None)
        };
        let port = match port_opt {
            Some(p) => p.parse::<u16>().ok()?,
            None => default_port,
        };
        Some(OriginKeyRef(scheme, host, port))
    }
}

pub(crate) trait OriginKeyLike {
    fn parts(&self) -> (&str, &str, u16);
}

impl OriginKeyLike for OriginKey {
    #[inline]
    fn parts(&self) -> (&str, &str, u16) {
        (&self.scheme, &self.host, self.port)
    }
}

impl OriginKeyLike for OriginKeyRef<'_> {
    #[inline]
    fn parts(&self) -> (&str, &str, u16) {
        (self.0, self.1, self.2)
    }
}

impl<'a> std::borrow::Borrow<dyn OriginKeyLike + 'a> for OriginKey {
    #[inline]
    fn borrow(&self) -> &(dyn OriginKeyLike + 'a) {
        self
    }
}

impl PartialEq for OriginKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl std::hash::Hash for OriginKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn OriginKeyLike + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn OriginKeyLike + '_ {}

impl std::hash::Hash for dyn OriginKeyLike + '_ {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

#[inline]
pub(crate) fn origin_key_ref(url: &Url) -> OriginKeyRef<'_> {
    OriginKeyRef(url.scheme(), url.host_str().unwrap_or(""), url.port_or_known_default().unwrap_or(0))
}

/// Zero-allocation check equivalent to `url.origin().ascii_serialization() == origin`.
#[inline]
pub(crate) fn url_origin_eq_str(url: &Url, origin: &str) -> bool {
    let scheme = url.scheme();
    if !matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp") {
        return url.origin().ascii_serialization() == origin;
    }
    let Some(host) = url.host_str() else {
        return origin == "null";
    };
    let Some(rest) = origin.strip_prefix(scheme).and_then(|s| s.strip_prefix("://")) else {
        return false;
    };
    let Some(tail) = rest.strip_prefix(host) else {
        return false;
    };
    match url.port() {
        None => tail.is_empty(),
        Some(port) => {
            let Some(p) = tail.strip_prefix(':') else { return false };
            let mut buf = [0u8; 5];
            let mut n = port;
            let mut i = 5;
            loop {
                i -= 1;
                buf[i] = b'0' + (n % 10) as u8;
                n /= 10;
                if n == 0 {
                    break;
                }
            }
            p.as_bytes() == &buf[i..]
        }
    }
}

struct Io {
    shared: Arc<Shared>,
    cookies: Arc<Mutex<CookieJar>>,
    client: HttpClient,
    connector: ProbeConnector<BaseConnector>,
    /// Built at the first request made while certificate errors are ignored.
    insecure: std::cell::OnceCell<(HttpClient, ProbeConnector<BaseConnector>)>,
    /// Partitioned connection pools keyed by Fetch network partition key + credentials mode.
    partitions: std::cell::RefCell<rustc_hash::FxHashMap<PoolKey, (PoolEntry, u64)>>,
    partition_tick: std::cell::Cell<u64>,
    /// The HTTP/2 connections of `client` and of `insecure`.
    sessions: Arc<H2Sessions>,
    insecure_sessions: Arc<H2Sessions>,
    preflight: std::cell::RefCell<PreflightCache>,
    per_origin: std::cell::RefCell<rustc_hash::FxHashMap<OriginKey, Arc<Semaphore>>>,
    /// Origins whose semaphore grew to `max_per_h2_origin`.
    h2_origins: std::cell::RefCell<rustc_hash::FxHashSet<OriginKey>>,
    /// This state itself, for work that outlives the request that started
    /// it (a `stale-while-revalidate` background revalidation).
    me: std::rc::Weak<Io>,
    /// Cache keys being revalidated in the background: one at a time each.
    background_revalidations: std::cell::RefCell<rustc_hash::FxHashSet<String>>,
}

fn io_main(
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    shared: Arc<Shared>,
    cookies: Arc<Mutex<CookieJar>>,
    live: LiveIoThread,
) {
    let _live = live;
    struct CloseObservers(Arc<Shared>);
    impl Drop for CloseObservers {
        fn drop(&mut self) {
            if !self.0.suspending.load(Ordering::Acquire) {
                self.0.observers.close();
            }
        }
    }
    let _close_observers = CloseObservers(shared.clone());
    // Observer wakes of this thread go out once per turn: when the runtime
    // is about to park (nothing left to run until I/O arrives) and before a
    // request's terminal event reaches its sink (`deliver`). Dropped before
    // the observers close.
    let _deferred_wakes = DeferredWakes::enter();
    let rt =
        match tokio::runtime::Builder::new_current_thread().enable_all().on_thread_park(flush_deferred_wakes).build() {
            Ok(rt) => rt,
            Err(_) => return,
        };
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async move {
        let sessions = Arc::new(H2Sessions::default());
        let (client, connector) = http_client(
            &shared.config,
            &shared.tls.verified(),
            shared.proxy.clone(),
            sessions.clone(),
            shared.resolver.clone(),
        );
        let io = std::rc::Rc::new_cyclic(|me| Io {
            me: me.clone(),
            background_revalidations: std::cell::RefCell::new(rustc_hash::FxHashSet::default()),
            shared,
            cookies,
            client,
            connector,
            insecure: std::cell::OnceCell::new(),
            partitions: std::cell::RefCell::new(rustc_hash::FxHashMap::default()),
            partition_tick: std::cell::Cell::new(0),
            sessions,
            insecure_sessions: Arc::new(H2Sessions::default()),
            preflight: std::cell::RefCell::new(PreflightCache::default()),
            per_origin: std::cell::RefCell::new(rustc_hash::FxHashMap::default()),
            h2_origins: std::cell::RefCell::new(rustc_hash::FxHashSet::default()),
        });
        let tasks: std::rc::Rc<std::cell::RefCell<HashMap<RequestId, Task>>> = Default::default();
        let priorities = ParserPriorities::default();
        let idle = IDLE_RELEASE.get().map(|release| IdleRelease::start(*release));
        while let Some(cmd) = rx.recv().await {
            if let Some(idle) = &idle {
                idle.touch();
            }
            match cmd {
                Cmd::Fetch(id, req, mut sink, start, staged) => {
                    let destination = req.destination;
                    let mut head_start = None;
                    if let Some(document) = req.loader_id.as_ref().filter(|_| matches!(req.url.scheme(), "http" | "https")) {
                        let origin = req.url.origin();
                        if req.parser_priority {
                            let mut signal = Some(priorities.start((document.clone(), origin)));
                            let mut downstream = sink;
                            sink = Box::new(move |event| {
                                if matches!(event, ResponseEvent::Response(_) | ResponseEvent::Finished { .. } | ResponseEvent::Failed(_)) {
                                    signal.take();
                                }
                                downstream(event);
                            });
                        } else if destination == Destination::Image
                            && !io.h2_origins.borrow().contains(&origin_key_ref(&req.url) as &dyn OriginKeyLike)
                        {
                            head_start = priorities.pending(&(document.clone(), origin));
                        }
                    }
                    let sink = std::rc::Rc::new(std::cell::RefCell::new(Some(sink)));
                    let (io2, tasks2, sink2, idle2) = (io.clone(), tasks.clone(), sink.clone(), idle.clone());
                    let handle = tokio::task::spawn_local(async move {
                        if let Some(mut head) = head_start {
                            const MAX_HEAD_START: Duration = Duration::from_millis(100);
                            let _ = tokio::time::timeout_at((start + MAX_HEAD_START).into(), head.changed()).await;
                        }
                        let dest = req.destination;
                        let timing = crate::timing::NetTiming { start: Some(start), ..Default::default() };
                        let running = io2.run(id, *req, &sink2, staged);
                        let result = crate::timing::FETCH_TIMING.scope(std::cell::Cell::new(timing), running).await;
                        if let Err(e) = result {
                            io2.shared.emit(NetEvent::LoadingFailed {
                                id,
                                canceled: e == NetError::Aborted,
                                error: e.clone(),
                                destination: dest,
                                timestamp: io2.shared.now(),
                            });
                            deliver(&sink2, ResponseEvent::Failed(e));
                        }
                        sink2.borrow_mut().take();
                        tasks2.borrow_mut().remove(&id);
                        if let Some(idle) = idle2 {
                            idle.touch();
                        }
                    });
                    tasks.borrow_mut().insert(id, Task { handle, sink, destination });
                }
                Cmd::Preconnect(req) => {
                    tokio::task::spawn_local(io.clone().run_preconnect(*req));
                }
                Cmd::WebSocket(start) => {
                    tokio::task::spawn_local(io.clone().websocket(*start));
                }
                Cmd::WebTransport(start) => {
                    tokio::task::spawn_local(io.clone().webtransport(*start));
                }
                Cmd::Cancel(id) => {
                    // Release the map borrow before awaiting task destruction.
                    // A terminal callback must not observe a live auth/interception reply.
                    let task = tasks.borrow_mut().remove(&id);
                    if let Some(t) = task {
                        t.handle.abort();
                        let _ = t.handle.await;
                        io.shared.emit(NetEvent::LoadingFailed {
                            id,
                            error: NetError::Aborted,
                            canceled: true,
                            destination: t.destination,
                            timestamp: io.shared.now(),
                        });
                        deliver(&t.sink, ResponseEvent::Failed(NetError::Aborted));
                        t.sink.borrow_mut().take();
                    }
                }
            }
        }
        // Shutdown: every in-flight request still gets its terminal event.
        let pending: Vec<(RequestId, Task)> = tasks.borrow_mut().drain().collect();
        // Abort all tasks before yielding, so another pending request cannot
        // complete while shutdown waits for the first task to release its state.
        for (_, t) in &pending {
            t.handle.abort();
        }
        for (id, t) in pending {
            let _ = t.handle.await;
            io.shared.emit(NetEvent::LoadingFailed {
                id,
                error: NetError::Aborted,
                canceled: true,
                destination: t.destination,
                timestamp: io.shared.now(),
            });
            deliver(&t.sink, ResponseEvent::Failed(NetError::Aborted));
            t.sink.borrow_mut().take();
        }
        flush_deferred_wakes();
    });
}

type PriorityKey = (String, url::Origin);

#[derive(Default, Clone)]
struct ParserPriorities(Arc<Mutex<HashMap<PriorityKey, (usize, tokio::sync::watch::Sender<()>)>>>);

impl ParserPriorities {
    fn start(&self, key: PriorityKey) -> PendingHeaders {
        let mut table = self.0.lock().unwrap();
        table.entry(key.clone()).or_insert_with(|| (0, tokio::sync::watch::channel(()).0)).0 += 1;
        PendingHeaders(self.clone(), key)
    }

    fn pending(&self, key: &PriorityKey) -> Option<tokio::sync::watch::Receiver<()>> {
        self.0.lock().unwrap().get(key).map(|(_, signal)| signal.subscribe())
    }
}

struct PendingHeaders(ParserPriorities, PriorityKey);

#[cfg(test)]
mod priority_tests {
    use super::*;

    #[test]
    fn image_dispatch_tracks_only_its_documents_origin() {
        let priorities = ParserPriorities::default();
        let key = ("document".to_owned(), Url::parse("https://site.test/").unwrap().origin());
        assert!(priorities.pending(&key).is_none());
        let stylesheet = priorities.start(key.clone());
        let script = priorities.start(key.clone());
        let images: Vec<_> = (0..32).map(|_| priorities.pending(&key).unwrap()).collect();
        assert!(priorities.pending(&("other".into(), key.1.clone())).is_none());
        assert!(priorities.pending(&(key.0.clone(), Url::parse("https://other.test/").unwrap().origin())).is_none());
        drop(stylesheet);
        assert_eq!(images.iter().filter(|head| head.has_changed().is_err()).count(), 0);
        drop(script);
        assert_eq!(images.iter().filter(|head| head.has_changed().is_err()).count(), 32);
        assert!(priorities.pending(&key).is_none());
    }
}

impl Drop for PendingHeaders {
    fn drop(&mut self) {
        let mut table = self.0.0.lock().unwrap();
        let entry = table.get_mut(&self.1).unwrap();
        entry.0 -= 1;
        if entry.0 == 0 { table.remove(&self.1); }
    }
}

struct Task {
    destination: Destination,
    handle: tokio::task::JoinHandle<()>,
    sink: SharedSink,
}

type SharedSink = std::rc::Rc<std::cell::RefCell<Option<ResponseSink>>>;

fn deliver(sink: &SharedSink, ev: ResponseEvent) {
    // A terminal event completes the request on the consumer's loop: the
    // observers' wake (of this and the events before it, deferred since the
    // thread last parked) is posted first, so an owner task publishes them
    // ahead of what the completion causes, as when every event woke at once;
    // the completion's post then finds that loop awake (one wake-up for both).
    if matches!(ev, ResponseEvent::Finished { .. } | ResponseEvent::Failed(_)) {
        flush_deferred_wakes();
    }
    if let Some(s) = sink.borrow_mut().as_mut() {
        s(ev);
    }
}

/// Opaque Response Blocking (`crate::orb`) of a response being streamed to a sink: the head and
/// the body's first bytes are held until [`orb::SNIFF_LEN`] decoded bytes (or the end) arrive and
/// the check decides (a `fetch()`'s head goes out at once: only its body waits, since script never
/// sees the body of an opaque response and a service worker that relays it must not get it blocked).
/// Only responses it applies to get one (a `no-cors` cross-origin request of a destination that
/// a page consumes), so every other response streams as it did.
struct OrbGate {
    /// `None` once the response is known to be blocked (`empty`).
    gate: Option<crate::orb::Gate>,
    /// The context's record of media URLs, which a response that sniffs as media joins.
    media: Arc<crate::orb::MediaSeen>,
    url: String,
    head: Option<ResponseHead>,
    held: Vec<Bytes>,
    len: usize,
    /// A `fetch()`: a block is an opaque response with an empty body, not a network error.
    neuter: bool,
    /// Blocked and neutered: the head went out, the body is dropped as it arrives.
    empty: bool,
}

/// What the check makes of a response head.
enum OrbBegin {
    /// Not checked, or allowed from the head alone.
    Pass,
    /// Needs the body's first bytes.
    Sniff(crate::orb::Gate),
    /// Blocked from the head alone, and a `fetch()`: the response with an empty body.
    Empty,
}

/// Whether a block of a response to `req` leaves an opaque response with no body instead of a
/// network error. The draft makes `fetch()` fail; Chrome 158 (headless, measured: it is how its
/// network service blocks, `OpaqueResponseBlockingErrorsForAllFetches` being off) resolves it as an
/// opaque response whose body is empty. That keeps wptserve's JSON 404 of a missing file a
/// resolving no-cors fetch (`unknown-mime-type`, `static-router-subresource`), and the bytes of a
/// blocked response never exist for a service worker to hand on to a `<script>` or `<img>`.
fn orb_neuters(req: &Request) -> bool {
    req.destination == Destination::Fetch
}

/// A block verdict of `err` that `neuter` turns into an empty body.
fn orb_is_block(err: &NetError) -> bool {
    matches!(err, NetError::Blocked(reason) if reason == crate::orb::BLOCKED)
}

/// The check of the response head `head` to `req`, when it applies: `Err` blocks the response.
fn orb_begin(seen: &crate::orb::MediaSeen, req: &Request, head: &ResponseHead) -> Result<OrbBegin, NetError> {
    use crate::orb::{self, Media, Start};
    // Only what came over HTTP(S): Chrome runs ORB in its network service on those, not on `file:`,
    // `data:` or `blob:` bodies the browser itself produced.
    if head.kind != ResponseKind::Opaque
        || req.mode != RequestMode::NoCors
        || !req.destination.is_orb_checked()
        || !matches!(head.url.scheme(), "http" | "https")
    {
        return Ok(OrbBegin::Pass);
    }
    let media = match req.destination {
        Destination::Audio | Destination::Video => {
            // A range request for an offset into a URL whose first response sniffed as media.
            let ranged = req
                .headers
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.split('-').next())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .is_some_and(|start| start > 0);
            if ranged && seen.verified(head.url.as_str()) {
                Media::Subsequent
            } else {
                Media::Initial
            }
        }
        Destination::Fetch => Media::Fetch,
        _ => Media::No,
    };
    let (status, nosniff) = (head.status.as_u16(), is_nosniff(&head.headers));
    match orb::start(status, &head.mime, &head.headers, nosniff, media) {
        Start::Allow => Ok(OrbBegin::Pass),
        Start::Block if orb_neuters(req) => Ok(OrbBegin::Empty),
        Start::Block => Err(NetError::Blocked(orb::BLOCKED.into())),
        Start::Sniff(gate) => Ok(OrbBegin::Sniff(gate)),
    }
}

/// The sniffing stage's verdict on `first` (the body's first bytes, [`orb::SNIFF_LEN`] at most).
fn orb_sniff(seen: &crate::orb::MediaSeen, gate: &crate::orb::Gate, url: &str, first: &[u8]) -> Result<(), NetError> {
    use crate::orb::{self, Decision};
    match gate.finish(first) {
        Decision::Block => Err(NetError::Blocked(orb::BLOCKED.into())),
        Decision::AllowMedia => {
            seen.remember(url);
            Ok(())
        }
        Decision::Allow => Ok(()),
    }
}

/// [`orb_begin`] and the stages after it for a response whose whole body is at hand: `Ok(true)`
/// when the body is to be dropped (a blocked `fetch()`), `Err` when the response fails.
fn orb_check_whole(seen: &crate::orb::MediaSeen, req: &Request, head: &ResponseHead, body: &[u8]) -> Result<bool, NetError> {
    use crate::orb::{self, Decision, Media};
    if head.kind != ResponseKind::Opaque
        || req.mode != RequestMode::NoCors
        || !req.destination.is_orb_checked()
        || !matches!(head.url.scheme(), "http" | "https")
    {
        return Ok(false);
    }
    let media = match req.destination {
        Destination::Audio | Destination::Video => {
            let ranged = req
                .headers
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.split('-').next())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .is_some_and(|start| start > 0);
            if ranged && seen.verified(head.url.as_str()) {
                Media::Subsequent
            } else {
                Media::Initial
            }
        }
        Destination::Fetch => Media::Fetch,
        _ => Media::No,
    };
    let (status, nosniff) = (head.status.as_u16(), is_nosniff(&head.headers));
    let first = &body[..body.len().min(orb::SNIFF_LEN)];
    match orb::check_whole(status, &head.mime, &head.headers, nosniff, media, first) {
        Decision::Allow => Ok(false),
        Decision::AllowMedia => {
            seen.remember(head.url.as_str());
            Ok(false)
        }
        Decision::Block if orb_neuters(req) => Ok(true),
        Decision::Block => Err(NetError::Blocked(orb::BLOCKED.into())),
    }
}

/// Delivers `data`, or holds it in `orb` until the check can decide.
fn orb_data(orb: &mut Option<OrbGate>, sink: &SharedSink, data: Bytes) -> Result<(), NetError> {
    let Some(held) = orb.as_mut() else {
        deliver(sink, ResponseEvent::Data(data));
        return Ok(());
    };
    if held.empty {
        return Ok(());
    }
    held.len += data.len();
    held.held.push(data);
    // The first window decides.
    if held.len >= crate::orb::SNIFF_LEN {
        orb_decide(orb, sink, false)?;
    }
    Ok(())
}

/// The body ended: what `orb` holds is all of it.
fn orb_end(orb: &mut Option<OrbGate>, sink: &SharedSink) -> Result<(), NetError> {
    if orb.is_some() {
        orb_decide(orb, sink, true)?;
    }
    Ok(())
}

/// The held bytes' verdict: the first window, which is all the check looks at.
fn orb_verdict(held: &OrbGate) -> Result<(), NetError> {
    let Some(gate) = held.gate.as_ref() else { return Ok(()) };
    let mut first = Vec::with_capacity(held.len.min(crate::orb::SNIFF_LEN));
    for chunk in &held.held {
        let room = crate::orb::SNIFF_LEN - first.len();
        first.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if first.len() == crate::orb::SNIFF_LEN {
            break;
        }
    }
    orb_sniff(&held.media, gate, &held.url, &first)
}

/// Decides on what `orb` holds. A response that passes goes on: its head (unless it went already)
/// and the held bytes are delivered and `orb` is emptied; a blocked `fetch()` gets no body (`orb`
/// then drops what follows).
fn orb_decide(orb: &mut Option<OrbGate>, sink: &SharedSink, _ended: bool) -> Result<(), NetError> {
    let Some(mut held) = orb.take() else { return Ok(()) };
    if held.empty {
        *orb = Some(held);
        return Ok(());
    }
    match orb_verdict(&held) {
        Ok(()) => {
            if let Some(head) = held.head.take() {
                deliver(sink, ResponseEvent::Response(head));
            }
            for chunk in held.held {
                deliver(sink, ResponseEvent::Data(chunk));
            }
        }
        Err(e) if held.neuter && orb_is_block(&e) => {
            if let Some(head) = held.head.take() {
                deliver(sink, ResponseEvent::Response(head));
            }
            held.held.clear();
            held.empty = true;
            *orb = Some(held);
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

fn wall_time() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Result of validating and unpacking a Signed HTTP Exchange response.
enum SxgOutcome {
    Valid {
        inner_url: Url,
        status: StatusCode,
        headers: HeaderMap,
        body: Bytes,
        encoded_len: u64,
        cert_url: Vec<String>,
    },
    Fallback {
        fallback_url: Url,
        error: crate::sxg::SxgErrorKind,
        cert_url: Vec<String>,
    },
    Error {
        error: crate::sxg::SxgErrorKind,
        cert_url: Vec<String>,
    },
}

/// The `Accept` value Fetch gives a request of destination `d` that sets none (a service
/// worker's `FetchEvent.request` has it, as the network sees it).
pub fn default_accept(d: Destination) -> &'static str {
    match d {
        Destination::Document | Destination::Iframe | Destination::Prefetch => {
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8,application/signed-exchange;v=b3;q=0.9"
        }
        Destination::Style => "text/css,*/*;q=0.1",
        Destination::Json => "application/json,*/*;q=0.5",
        Destination::Text => "text/plain,*/*;q=0.5",
        Destination::Image => "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        Destination::EventSource => "text/event-stream",
        Destination::SpeculationRules => "application/speculationrules+json",
        Destination::WebBundle => "application/webbundle;v=b2",
        _ => "*/*",
    }
}

/// One content coding of a response body.
enum Stage {
    /// `gzip`; `deflate` as a zlib stream (RFC 9110), or sent without its
    /// zlib wrapper (legacy IIS and others), which Chromium also accepts.
    Inflate(Inflater),
    /// `deflate` until its first two bytes show a zlib header or not: the
    /// bytes so far, and an output that stays empty.
    Sniff(Vec<u8>, Vec<u8>),
    Brotli(Box<brotli_decompressor::DecompressorWriter<Vec<u8>>>),
    Zstd(Box<Zstd>),
    /// `dcb` / `dcz` (RFC 9842).
    Dict(Box<DictStage>),
}

/// A dictionary-compressed body: a header naming the dictionary by its
/// SHA-256 (`\xffDCB` and the hash for `dcb`, a zstd skippable frame of it
/// for `dcz`), then a brotli or zstd stream that uses the dictionary.
struct DictStage {
    zstd: bool,
    /// The dictionary the request advertised; none fails the response.
    dict: Option<Arc<crate::dictionary::Dictionary>>,
    head: Vec<u8>,
    inner: Option<Stage>,
    empty: Vec<u8>,
}

impl DictStage {
    const DCB_MAGIC: &'static [u8] = b"\xffDCB";
    const DCZ_MAGIC: &'static [u8] = &[0x5e, 0x2a, 0x4d, 0x18, 0x20, 0x00, 0x00, 0x00];

    fn magic(&self) -> &'static [u8] {
        if self.zstd {
            Self::DCZ_MAGIC
        } else {
            Self::DCB_MAGIC
        }
    }

    fn write_all(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        if let Some(inner) = self.inner.as_mut() {
            return inner.write_all(chunk);
        }
        self.head.extend_from_slice(chunk);
        let need = self.magic().len() + 32;
        if self.head.len() < need {
            return Ok(());
        }
        let bad = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
        let dict = self.dict.as_ref().ok_or_else(|| bad("no dictionary was advertised"))?;
        let (magic, rest) = self.head.split_at(self.magic().len());
        if magic != self.magic() {
            return Err(bad("not a dictionary-compressed stream"));
        }
        if rest[..32] != dict.hash {
            return Err(bad("dictionary hash mismatch"));
        }
        let mut inner = if self.zstd {
            Stage::Zstd(Box::new(Zstd::with_dict(&dict.bytes)?))
        } else {
            Stage::Brotli(Box::new(brotli_decompressor::DecompressorWriter::new_with_custom_dictionary(
                Vec::new(),
                64 * 1024,
                dict.bytes.clone().into(),
            )))
        };
        let head = std::mem::take(&mut self.head);
        inner.write_all(&head[need..])?;
        self.inner = Some(inner);
        Ok(())
    }
}

/// A zlib stream header (RFC 1950): method 8 with a window of at most
/// 32 KiB, and a check value that makes the pair a multiple of 31.
fn is_zlib_header(cmf: u8, flg: u8) -> bool {
    cmf & 0x0f == 8 && cmf >> 4 <= 7 && (u16::from(cmf) << 8 | u16::from(flg)) % 31 == 0
}

impl Stage {
    fn write_all(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        match self {
            Stage::Inflate(d) => d.write_all(chunk),
            Stage::Brotli(d) => d.write_all(chunk),
            Stage::Zstd(d) => d.write_all(chunk),
            Stage::Dict(d) => d.write_all(chunk),
            Stage::Sniff(head, _) => {
                head.extend_from_slice(chunk);
                if head.len() < 2 {
                    return Ok(());
                }
                let head = std::mem::take(head);
                *self = Stage::Inflate(Inflater::new(if is_zlib_header(head[0], head[1]) {
                    InflateFormat::Zlib
                } else {
                    InflateFormat::Raw
                }));
                self.write_all(&head)
            }
        }
    }

    /// The decoded output written so far, which the caller empties.
    fn out(&mut self) -> &mut Vec<u8> {
        match self {
            Stage::Inflate(d) => d.out(),
            Stage::Brotli(d) => d.get_mut(),
            Stage::Zstd(d) => d.out(),
            Stage::Dict(d) => match d.inner.as_mut() {
                Some(inner) => inner.out(),
                None => &mut d.empty,
            },
            Stage::Sniff(_, out) => out,
        }
    }

    fn finish(self) -> Result<Vec<u8>, NetError> {
        let err = |e: std::io::Error| NetError::Decode(e.to_string());
        match self {
            Stage::Inflate(d) => d.finish().map_err(err),
            Stage::Brotli(d) => d.into_inner().map_err(|_| NetError::Decode("truncated brotli stream".into())),
            Stage::Zstd(d) => d.finish().map_err(err),
            Stage::Dict(d) => match d.inner {
                Some(inner) => inner.finish(),
                None => Err(NetError::Decode("truncated dictionary-compressed stream".into())),
            },
            Stage::Sniff(head, _) if head.is_empty() => Ok(Vec::new()),
            // A one-byte body: no zlib stream, so raw deflate decides.
            Stage::Sniff(head, _) => {
                let mut d = Inflater::new(InflateFormat::Raw);
                d.write_all(&head).map_err(err)?;
                d.finish().map_err(err)
            }
        }
    }
}

/// A response body's content decoding: its codings in decoding order (the
/// reverse of the header's), none for an identity body.
pub(crate) struct Decoder {
    stages: Vec<Stage>,
    /// Reusable output slab so small/medium decoded chunks do not drop the
    /// underlying stage's `Vec` capacity on every frame.
    out_slab: Option<BytesMut>,
}

impl Decoder {
    const IDENTITY: Decoder = Decoder { stages: Vec::new(), out_slab: None };

    #[inline]
    fn is_compressed(&self) -> bool {
        !self.stages.is_empty()
    }

    /// The decoder for a `Content-Encoding` value (its header lines joined
    /// by commas). Like Chromium, a list decodes in reverse order, and a
    /// list naming `identity` or a coding not supported passes the body
    /// through undecoded instead of failing the request. `dict` is the
    /// dictionary the request advertised, for `dcb` and `dcz`.
    fn for_encoding(enc: Option<&str>, dict: Option<&Arc<crate::dictionary::Dictionary>>) -> Self {
        let Some(enc) = enc else { return Decoder::IDENTITY };
        let mut stages = Vec::new();
        for token in enc.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let stage = if token.eq_ignore_ascii_case("gzip") || token.eq_ignore_ascii_case("x-gzip") {
                Stage::Inflate(Inflater::new(InflateFormat::Gzip))
            } else if token.eq_ignore_ascii_case("deflate") {
                Stage::Sniff(Vec::new(), Vec::new())
            } else if token.eq_ignore_ascii_case("br") {
                Stage::Brotli(Box::new(brotli_decompressor::DecompressorWriter::new(Vec::new(), 64 * 1024)))
            } else if token.eq_ignore_ascii_case("zstd") {
                Stage::Zstd(Box::new(Zstd::new()))
            } else if token.eq_ignore_ascii_case("dcb") || token.eq_ignore_ascii_case("dcz") {
                Stage::Dict(Box::new(DictStage {
                    zstd: token.eq_ignore_ascii_case("dcz"),
                    dict: dict.cloned(),
                    head: Vec::new(),
                    inner: None,
                    empty: Vec::new(),
                }))
            } else {
                return Decoder::IDENTITY;
            };
            stages.push(stage);
        }
        stages.reverse();
        Decoder { stages, out_slab: None }
    }

    /// Feeds an encoded chunk. Its decoded output is the chunk itself
    /// (`None`, identity) or what the last coding wrote to its output
    /// vector, which the caller empties.
    fn write_stages<'a>(stages: &'a mut [Stage], chunk: &[u8]) -> Result<Option<&'a mut Vec<u8>>, NetError> {
        let err = |e: std::io::Error| NetError::Decode(e.to_string());
        let Some((first, rest)) = stages.split_first_mut() else { return Ok(None) };
        first.write_all(chunk).map_err(err)?;
        let mut prev = first;
        for next in rest {
            // The previous coding's output feeds the next; its vector keeps
            // its capacity.
            let mut buf = std::mem::take(prev.out());
            next.write_all(&buf).map_err(err)?;
            buf.clear();
            *prev.out() = buf;
            prev = next;
        }
        Ok(Some(prev.out()))
    }

    /// Feeds an encoded chunk, returning the decoded output in an owned `Bytes`.
    /// For small/medium decoded chunks, copies into a reusable `BytesMut` slab so
    /// the stage keeps its `Vec` capacity warm across frames.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Bytes, NetError> {
        Ok(match Self::write_stages(&mut self.stages, chunk)? {
            None => Bytes::copy_from_slice(chunk),
            Some(out) => {
                if out.is_empty() {
                    Bytes::new()
                } else if out.len() >= 32 * 1024 {
                    Bytes::from(std::mem::take(out))
                } else {
                    let slab = self.out_slab.get_or_insert_with(|| BytesMut::with_capacity(32 * 1024));
                    slab.extend_from_slice(out);
                    out.clear();
                    slab.split().freeze()
                }
            }
        })
    }

    /// Feeds an encoded chunk, appending the decoded output to `out`.
    fn push_into(&mut self, chunk: &[u8], out: &mut Vec<u8>) -> Result<(), NetError> {
        match Self::write_stages(&mut self.stages, chunk)? {
            None => out.extend_from_slice(chunk),
            Some(decoded) => out.append(decoded),
        }
        Ok(())
    }

    /// The output the decoder still held at the end of the stream: each
    /// coding's tail runs through the codings after it.
    pub(crate) fn finish(self) -> Result<Vec<u8>, NetError> {
        let err = |e: std::io::Error| NetError::Decode(e.to_string());
        let mut tail: Option<Vec<u8>> = None;
        for mut stage in self.stages {
            if let Some(t) = tail.take() {
                stage.write_all(&t).map_err(err)?;
            }
            tail = Some(stage.finish()?);
        }
        Ok(tail.unwrap_or_default())
    }
}

/// Shared worker pool for parallel CPU-bound decompression of large compressed
/// response chunks off the single-threaded Tokio I/O loop.
struct DecodePool {
    tx: std::sync::mpsc::SyncSender<Box<dyn FnOnce() + Send>>,
}

fn decode_pool() -> &'static DecodePool {
    static POOL: std::sync::OnceLock<DecodePool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);
        let (tx, rx) = std::sync::mpsc::sync_channel::<Box<dyn FnOnce() + Send>>(256);
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..workers {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("pyro-net-decode-{i}"))
                .spawn(move || loop {
                    let job = {
                        let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                        guard.recv()
                    };
                    match job {
                        Ok(f) => f(),
                        Err(_) => break,
                    }
                });
        }
        DecodePool { tx }
    })
}

const SEC_FETCH_SITE: header::HeaderName = header::HeaderName::from_static("sec-fetch-site");
const SEC_FETCH_MODE: header::HeaderName = header::HeaderName::from_static("sec-fetch-mode");
const SEC_FETCH_DEST: header::HeaderName = header::HeaderName::from_static("sec-fetch-dest");
const SEC_FETCH_STORAGE_ACCESS: header::HeaderName = header::HeaderName::from_static("sec-fetch-storage-access");
const SEC_FETCH_USER: header::HeaderName = header::HeaderName::from_static("sec-fetch-user");
const SEC_PURPOSE: header::HeaderName = header::HeaderName::from_static("sec-purpose");
const SEC_SPECULATION_TAGS: header::HeaderName = header::HeaderName::from_static("sec-speculation-tags");

/// FedCM "set the login status": the header counts in the response to a top-level navigation, or to a
/// request of a document that is same-site with the top-level one and has no cross-site ancestor (a
/// cross-site frame, or a subresource of one, cannot change what another site's login status is).
fn login_status_allowed(req: &Request, url: &Url) -> bool {
    // FedCM talks to https, and to a loopback host over http (a development IdP); never to `data:`, `file:` or the like.
    let secure = match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Domain(d))) => d == "localhost" || d.ends_with(".localhost"),
        ("http", Some(url::Host::Ipv4(a))) => a.is_loopback(),
        ("http", Some(url::Host::Ipv6(a))) => a.is_loopback(),
        _ => false,
    };
    // A credentialless document's requests, and a speculative prefetch's, are not the user's own: no login status.
    if !secure || req.cross_site_ancestor || req.defaults.ephemeral_cookies.is_some() || req.cross_site_prefetch {
        return false;
    }
    match req.destination {
        Destination::Document => true,
        // A nested navigation (frame, fenced frame, object, embed) is not the top-level one.
        Destination::Iframe | Destination::Object | Destination::Embed => false,
        _ => req.top_level_site.as_deref().is_some_and(|top| crate::cookies::partition_key_matches(url, top)),
    }
}

/// The `Sec-Fetch-Site` relation of one hop: to the requesting document's
/// origin, else (a navigation a document started) its referrer, else none
/// (one the browser or automation started).
fn hop_site(req: &Request, origin_url: Option<&Url>) -> FetchSite {
    // A FedCM request the browser makes for a document under a cross-site ancestor is cross-site for the IdP
    // whatever its origin is (the ID assertion POST names the relying party's origin in `Origin`, which can be
    // the IdP's own): it carries no `SameSite=Lax` cookie either (fedcm.rs `fetch`), and `Sec-Fetch-Site` must not
    // tell the IdP it is a same-origin request when the cookies were kept back as for a cross-site one.
    if (req.destination == Destination::WebIdentity && req.cross_site_ancestor) || req.cross_site_redirect {
        return FetchSite::CrossSite;
    }
    match (&req.origin, &req.referrer, &req.initiator_origin) {
        (Some(_), _, _) => FetchSite::of(origin_url, &req.url),
        (None, _, Some(init)) => {
            let init_url = Url::parse(init).ok();
            FetchSite::of(init_url.as_ref(), &req.url)
        }
        (None, Some(referrer), None) => FetchSite::of(Some(referrer), &req.url),
        (None, None, None) => FetchSite::None,
    }
}

/// The rustls certificate error inside `io` (hyper-rustls wraps the TLS
/// stream's `io::Error` in another one).
fn certificate_error(io: &std::io::Error) -> Option<String> {
    let inner = io.get_ref()?;
    if let Some(rustls::Error::InvalidCertificate(c)) = inner.downcast_ref::<rustls::Error>() {
        return Some(format!("{c:?}"));
    }
    certificate_error(inner.downcast_ref::<std::io::Error>()?)
}

/// Why a hop got no response.
enum SendError {
    Net(NetError),
    /// 407 to CONNECT. Without an answer it fails like a refused tunnel.
    ProxyChallenge {
        scheme: String,
        realm: String,
    },
}

impl From<SendError> for NetError {
    fn from(e: SendError) -> NetError {
        match e {
            SendError::Net(e) => e,
            SendError::ProxyChallenge { .. } => NetError::Proxy(TUNNEL_FAILED),
        }
    }
}

const TUNNEL_FAILED: &str = "net::ERR_TUNNEL_CONNECTION_FAILED";

/// NEL's phase and type for a failure to get a response (`None`: not a failure it names).
fn nel_failure(e: &SendError) -> Option<(&'static str, &'static str)> {
    match e {
        SendError::Net(NetError::NameNotResolved) => Some(("dns", "dns.name_not_resolved")),
        SendError::Net(NetError::ConnectionRefused) => Some(("connection", "tcp.refused")),
        SendError::Net(NetError::Timeout) => Some(("connection", "tcp.timed_out")),
        SendError::Net(NetError::Certificate(_)) => Some(("connection", "tls.cert.invalid")),
        _ => None,
    }
}

fn is_eof_error(mut src: Option<&(dyn std::error::Error + 'static)>) -> bool {
    while let Some(s) = src {
        if s.downcast_ref::<hyper::Error>().is_some_and(|h| h.is_incomplete_message()) {
            return true;
        }
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind::*;
            if matches!(io.kind(), ConnectionReset | BrokenPipe | ConnectionAborted | UnexpectedEof) {
                return true;
            }
        }
        src = s.source();
    }
    false
}

/// Whether `e` is a connection that ended: the peer reset it or closed it, or hyper found it closed before the
/// message was complete. A connect failure and a malformed response are not.
fn connection_ended(e: &hyper_util::client::legacy::Error) -> bool {
    !e.is_connect() && is_eof_error(std::error::Error::source(e))
}

/// A response head arrived: its connection has served a request (see `ConnState`).
fn note_served<E>(result: &Result<http::Response<hyper::body::Incoming>, E>) {
    if let Some(tag) = result.as_ref().ok().and_then(|r| r.extensions().get::<crate::h2_probe::ConnTag>()) {
        tag.0.note_response();
    }
}

/// The state of the connection a request ran on, from the connection the pool captured for it.
fn connection_of(captured: &hyper_util::client::legacy::connect::CaptureConnection) -> Option<Arc<crate::h2_probe::ConnState>> {
    let metadata = captured.connection_metadata();
    let mut extras = http::Extensions::new();
    (*metadata).as_ref()?.get_extras(&mut extras);
    extras.get::<crate::h2_probe::ConnTag>().map(|tag| tag.0.clone())
}

fn classify(e: &hyper_util::client::legacy::Error) -> SendError {
    let mut src: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(e);
    let mut text = e.to_string();
    while let Some(s) = src {
        match s.downcast_ref::<ProxyError>() {
            Some(ProxyError::Unreachable(_)) => {
                return SendError::Net(NetError::Proxy("net::ERR_PROXY_CONNECTION_FAILED"))
            }
            Some(ProxyError::Tunnel(_)) => return SendError::Net(NetError::Proxy(TUNNEL_FAILED)),
            Some(ProxyError::Challenge { scheme, realm }) => {
                return SendError::ProxyChallenge { scheme: scheme.clone(), realm: realm.clone() }
            }
            None => {}
        }
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            if let Some(c) = certificate_error(io) {
                return SendError::Net(NetError::Certificate(c));
            }
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return SendError::Net(NetError::ConnectionRefused),
                std::io::ErrorKind::TimedOut => return SendError::Net(NetError::Timeout),
                _ => {}
            }
        }
        text = format!("{text}: {s}");
        src = s.source();
    }
    if text.contains("dns error") || text.contains("failed to lookup") {
        return SendError::Net(NetError::NameNotResolved);
    }
    if e.is_connect() {
        return SendError::Net(NetError::ConnectionRefused);
    }
    SendError::Net(NetError::Other(text))
}

const LOOPBACK_MAX_PER_ORIGIN: usize = 32;

fn is_loopback_origin(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => {
            d.eq_ignore_ascii_case("localhost")
                || (d.len() > ".localhost".len() && d[d.len() - ".localhost".len()..].eq_ignore_ascii_case(".localhost"))
        }
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

fn origin_limit(config: &NetConfig, url: &Url) -> usize {
    let base = config.max_per_origin;
    if is_loopback_origin(url) {
        base.max(LOOPBACK_MAX_PER_ORIGIN)
    } else {
        base
    }
}

impl Io {
    fn origin_limit(&self, url: &Url) -> usize {
        origin_limit(&self.shared.config, url)
    }

    fn origin_semaphore(&self, url: &Url) -> Arc<Semaphore> {
        let kr = origin_key_ref(url);
        let mut m = self.per_origin.borrow_mut();
        if let Some(sem) = m.get(&kr as &dyn OriginKeyLike) {
            return sem.clone();
        }
        let sem = Arc::new(Semaphore::new(self.origin_limit(url)));
        m.insert(OriginKey { scheme: kr.0.to_owned(), host: kr.1.to_owned(), port: kr.2 }, sem.clone());
        sem
    }

    /// An origin that answered over HTTP/2 multiplexes one connection: the
    /// HTTP/1.1 connection limit no longer applies to it.
    fn multiplexing(&self, url: &Url) {
        let kr = origin_key_ref(url);
        let lookup: &dyn OriginKeyLike = &kr;
        let mut h2_origins = self.h2_origins.borrow_mut();
        if !h2_origins.contains(lookup) {
            let cfg = &self.shared.config;
            let limit = self.origin_limit(url);
            if let Some(semaphore) = self.per_origin.borrow().get(lookup) {
                semaphore.add_permits(cfg.max_per_h2_origin.saturating_sub(limit));
            }
            h2_origins.insert(OriginKey { scheme: kr.0.to_owned(), host: kr.1.to_owned(), port: kr.2 });
        }
    }

    fn store_cookies(&self, request: &Request, url: &Url, headers: &HeaderMap, allowed: bool) {
        if !allowed || !headers.contains_key(header::SET_COOKIE) || cookies_blocked(request, url) {
            return;
        }
        let partition = request_cookie_partition(request, url);
        let site = response_cookie_site(request, url);
        // A cross-site speculation prefetch runs in an isolated context in Chrome: its cookies
        // are kept with the prefetch and applied when a navigation uses it, never stored here.
        if request.cross_site_prefetch {
            if let Some(sink) = &request.deferred_cookies {
                for v in headers.get_all(header::SET_COOKIE) {
                    if let Ok(s) = std::str::from_utf8(v.as_bytes()) {
                        sink.push(crate::DeferredCookie { url: url.clone(), header: s.to_owned(), partition: partition.as_deref().map(str::to_owned), site });
                    }
                }
            }
            return;
        }
        let now = crate::cookies::now_secs();
        let mut jar = jar_of(request, &self.cookies).lock().unwrap();
        for v in headers.get_all(header::SET_COOKIE) {
            // HeaderValue::to_str only accepts visible ASCII. Cookie Store
            // names/values can contain UTF-8, including a leading BOM.
            if let Ok(s) = std::str::from_utf8(v.as_bytes()) {
                jar.set_from_header_in(url, s, crate::cookies::Access::Http, now, partition.as_deref(), site);
            }
        }
    }

    fn proxy_for(&self, url: &Url) -> Option<&ProxyState> {
        self.shared.proxy.as_deref().filter(|p| p.applies_to(url))
    }

    async fn send(
        &self,
        method: Method,
        url: &Url,
        headers: HeaderMap,
        spelled: &[(http::HeaderName, Bytes)],
        body: Option<Bytes>,
    ) -> Result<http::Response<hyper::body::Incoming>, SendError> {
        self.send_with_hints(method, url, headers, spelled, body, None, None, true).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_with_hints(
        &self,
        method: Method,
        url: &Url,
        mut headers: HeaderMap,
        // The author's spelling of some header names (`Request::header_case`); `&[]` for requests the
        // browser builds itself, whose names go out Title-Case.
        spelled: &[(http::HeaderName, Bytes)],
        body: Option<Bytes>,
        mut on_early_hints: Option<&mut (dyn FnMut(HeaderMap) + '_)>,
        pool_key: Option<PoolKeyRef<'_>>,
        allow_421_retry: bool,
    ) -> Result<http::Response<hyper::body::Incoming>, SendError> {
        // On a tunnel the proxy sees this header at CONNECT, and it must not
        // reach the target. An absolute-form request carries it itself.
        if url.scheme() == "http" {
            if let Some(value) = self.proxy_for(url).and_then(|p| p.authorization()) {
                headers.insert(header::PROXY_AUTHORIZATION, value);
            }
            if !headers.contains_key(header::CONNECTION) {
                headers.insert(header::CONNECTION, http::HeaderValue::from_static("keep-alive"));
            }
        }
        // User information is never part of the request target.
        let stripped;
        let url = if url.username().is_empty() && url.password().is_none() {
            url
        } else {
            let mut plain = url.clone();
            crate::auth::take_userinfo(&mut plain);
            stripped = plain;
            &stripped
        };
        // The one place every request's header map becomes bytes (fetch, XHR, navigation, a service worker's,
        // a CDP override): hyper writes a `HeaderValue` as it is, and the web API builds some without
        // `from_bytes`' check (Fetch lets every byte but NUL, CR and LF through). A line terminator or NUL
        // here would split the request or inject a header, so the request fails whatever the caller did.
        if has_line_break(&headers) {
            return Err(SendError::Net(NetError::Other("request header value with NUL, CR or LF".into())));
        }
        let case = header_case_map(&headers, spelled);
        let build = |headers: HeaderMap, body: Option<Bytes>| {
            let mut b = http::Request::builder().method(method.clone()).uri(url.as_str());
            if let Some(h) = b.headers_mut() {
                *h = headers;
            }
            if let Some(case) = &case {
                b = b.extension(case.clone());
            }
            b.body(Full::new(body.unwrap_or_default())).map_err(|_| SendError::Net(NetError::InvalidUrl))
        };
        let (client, _) = self.pooled_for(pool_key);
        // A server may close an idle keep-alive connection while the client writes its next request to it, and
        // the request is then reset, or the connection ends before any byte of an answer. Chrome sends such a
        // request again on a new connection, once (HttpNetworkTransaction::ShouldResendRequest: the connection
        // was reused and no response byte came). Here: the connection has carried a response head before, and
        // no byte was read from it since the request began to be written, so a server that started its answer
        // (half a status line, a head without its blank line) and then closed is not asked again. A fresh
        // connection's failure is the server's answer. The same bytes go to the same origin: no header, cookie
        // or credential is added. (The copy costs one `HeaderMap` and a `Bytes` refcount per request: hyper
        // consumes the request and hands nothing back on a failure.)
        let again = (headers.clone(), body.clone());
        let mut first = build(headers, body)?;
        let captured = hyper_util::client::legacy::connect::capture_connection(&mut first);
        let result = if let Some(cb) = on_early_hints.as_deref_mut() {
            let (interim_tx, mut interim_rx) = tokio::sync::mpsc::unbounded_channel::<(StatusCode, HeaderMap, Instant)>();
            hyper::ext::on_informational(&mut first, move |resp| {
                let _ = interim_tx.send((resp.status(), resp.headers().clone(), Instant::now()));
            });
            let fut = client.request(first);
            tokio::pin!(fut);
            let res = loop {
                tokio::select! {
                    biased;
                    Some((status, hdrs, when)) = interim_rx.recv() => {
                        crate::timing::note(|t| { t.first_interim_response_start.get_or_insert(when); });
                        if status == StatusCode::EARLY_HINTS {
                            cb(hdrs);
                        }
                    }
                    res = &mut fut => break res,
                }
            };
            while let Ok((status, hdrs, when)) = interim_rx.try_recv() {
                crate::timing::note(|t| { t.first_interim_response_start.get_or_insert(when); });
                if status == StatusCode::EARLY_HINTS {
                    cb(hdrs);
                }
            }
            res
        } else {
            client.request(first).await
        };
        note_served(&result);
        let resend_421 = allow_421_retry && matches!(&result, Ok(resp) if resp.status() == StatusCode::MISDIRECTED_REQUEST);
        let resend = resend_421
            || (matches!(&result, Err(e) if connection_ended(e))
                && connection_of(&captured).is_some_and(|state| state.responses() > 0 && state.since_write() == 0));
        if !resend {
            let resp = result.map_err(|e| classify(&e))?;
            if resp.headers().values().any(|v| v.as_bytes().contains(&0)) {
                return Err(SendError::Net(NetError::Other("response header value contains NUL byte".into())));
            }
            return Ok(resp);
        }
        // On 421 Misdirected Request, retry once on a fresh connection (bypassing the idle pool,
        // since the first connection may already have returned to the pool once its short body buffered).
        let _held_421 = result.ok();
        let fresh_421 = resend_421.then(|| {
            let tls = if self.shared.ignore_certificate_errors.load(Ordering::Relaxed) {
                self.shared.tls.insecure()
            } else {
                self.shared.tls.verified()
            };
            let sessions = if self.shared.ignore_certificate_errors.load(Ordering::Relaxed) {
                self.insecure_sessions.clone()
            } else {
                self.sessions.clone()
            };
            http_client(
                &self.shared.config,
                &tls,
                self.shared.proxy.clone(),
                sessions,
                self.shared.resolver.clone(),
            )
            .0
        });
        let retry_client = fresh_421.as_ref().unwrap_or(&client);
        let mut retry = build(again.0, again.1)?;
        let (interim_tx, mut interim_rx) = tokio::sync::mpsc::unbounded_channel::<(StatusCode, HeaderMap, Instant)>();
        hyper::ext::on_informational(&mut retry, move |resp| {
            let _ = interim_tx.send((resp.status(), resp.headers().clone(), Instant::now()));
        });
        let fut = retry_client.request(retry);
        tokio::pin!(fut);
        let result = loop {
            tokio::select! {
                biased;
                Some((status, hdrs, when)) = interim_rx.recv() => {
                    crate::timing::note(|t| { t.first_interim_response_start.get_or_insert(when); });
                    if status == StatusCode::EARLY_HINTS {
                        if let Some(cb) = on_early_hints.as_deref_mut() {
                            cb(hdrs);
                        }
                    }
                }
                res = &mut fut => break res,
            }
        };
        while let Ok((status, hdrs, when)) = interim_rx.try_recv() {
            crate::timing::note(|t| { t.first_interim_response_start.get_or_insert(when); });
            if status == StatusCode::EARLY_HINTS {
                if let Some(cb) = on_early_hints.as_deref_mut() {
                    cb(hdrs);
                }
            }
        }
        note_served(&result);
        let resp = result.map_err(|e| classify(&e))?;
        if resp.headers().values().any(|v| v.as_bytes().contains(&0)) {
            return Err(SendError::Net(NetError::Other("response header value contains NUL byte".into())));
        }
        Ok(resp)
    }

    fn pooled_entry(&self) -> (&HttpClient, &Arc<H2Sessions>, &ProbeConnector<BaseConnector>) {
        if self.shared.ignore_certificate_errors.load(Ordering::Relaxed) {
            let (client, connector) = self.insecure.get_or_init(|| {
                http_client(
                    &self.shared.config,
                    &self.shared.tls.insecure(),
                    self.shared.proxy.clone(),
                    self.insecure_sessions.clone(),
                    self.shared.resolver.clone(),
                )
            });
            (client, &self.insecure_sessions, connector)
        } else {
            (&self.client, &self.sessions, &self.connector)
        }
    }

    /// The pooled client for the context's current certificate mode, and the
    /// registry of its HTTP/2 connections.
    fn pooled(&self) -> (&HttpClient, &Arc<H2Sessions>) {
        let (client, sessions, _) = self.pooled_entry();
        (client, sessions)
    }

    fn pooled_for(&self, key: Option<PoolKeyRef<'_>>) -> (HttpClient, Arc<H2Sessions>) {
        let (client, sessions, _) = self.pooled_entry_for(key);
        (client, sessions)
    }

    fn pooled_entry_for(&self, key: Option<PoolKeyRef<'_>>) -> PoolEntry {
        let Some(key) = key else {
            let (c, s, conn) = self.pooled_entry();
            return (c.clone(), s.clone(), conn.clone());
        };
        let tick = self.partition_tick.get().wrapping_add(1);
        self.partition_tick.set(tick);
        let mut partitions = self.partitions.borrow_mut();
        if let Some((existing, used)) = partitions.get_mut(&key as &dyn PoolKeyLike) {
            *used = tick;
            return existing.clone();
        }
        if partitions.len() >= 64 {
            if let Some(oldest) = partitions.iter().min_by_key(|(_, (_, u))| *u).map(|(k, _)| k.clone()) {
                partitions.remove(&oldest);
            }
        }
        let sessions = Arc::new(H2Sessions::default());
        let tls = if key.insecure { self.shared.tls.insecure() } else { self.shared.tls.verified() };
        let (client, connector) = http_client(
            &self.shared.config,
            &tls,
            self.shared.proxy.clone(),
            sessions.clone(),
            self.shared.resolver.clone(),
        );
        let entry = (client, sessions, connector);
        partitions.insert(key.to_owned_key(), (entry.clone(), tick));
        entry
    }

    async fn run_preconnect(self: std::rc::Rc<Self>, mut req: Request) {
        if !matches!(req.url.scheme(), "http" | "https") || self.shared.offline.load(Ordering::Acquire) {
            return;
        }
        match crate::secure_context::insecure_step(req.defaults.insecure, req.destination, req.is_imageset, &req.url) {
            crate::secure_context::InsecureStep::Allow => {}
            crate::secure_context::InsecureStep::Upgrade => {
                let _ = req.url.set_scheme("https");
            }
            crate::secure_context::InsecureStep::Block => return,
        }
        let Ok(uri) = req.url.as_str().parse::<http::Uri>() else { return };
        let pool_key = PoolKeyRef::from_request(&req, self.shared.ignore_certificate_errors.load(Ordering::Relaxed));
        let (_, _, connector) = self.pooled_entry_for(pool_key);
        connector.preconnect(uri).await;
    }

    async fn run(
        &self,
        id: RequestId,
        mut req: Request,
        sink: &SharedSink,
        mut staged: Option<Staged>,
    ) -> Result<(), NetError> {
        let origin_url = req.origin.as_deref().and_then(|o| Url::parse(o).ok());
        // The requesting frame's site, before a cross-origin redirect taints `req.origin`.
        // When it already matches `req.top_level_site` (same-site fetches), borrow it without allocating.
        let (initiator_site_owned, initiator_same_as_top) = match (&origin_url, req.top_level_site.as_deref()) {
            (Some(o), Some(top)) if crate::cookies::partition_key_matches(o, top) => (None, true),
            (Some(o), _) => (crate::cookies::partition_key(o), false),
            (None, _) => (None, false),
        };
        let max_body = req.max_body.unwrap_or(self.shared.config.max_body);
        if let Some(report) = req.defaults.corp_report.as_mut() {
            report.first_url.get_or_insert_with(|| req.url.clone());
        }
        let mut redirects = 0u32;
        // The referrer of the hop being made. `req.referrer` stays the
        // request's initiator (Fetch Metadata, the `file:` check).
        let mut referrer = crate::referrer::ReferrerChain::new(req.referrer.clone(), req.referrer_policy);
        // `Sec-Fetch-Site`: the most cross-site relation of the chain so far.
        let mut site = req.initial_site;
        let mut redirect_response: Option<ResponseHead> = None;
        let mut tainted = req.origin_tainted; // cross-origin redirect in cors or non-safe mode => Origin "null"
        // pyro: Fetch "response tainting" of a no-cors request: "opaque" from the first hop to
        // another origin on, a later same-origin hop included (a redirect back does not clear it).
        let mut no_cors_opaque = false;
        let mut unconditional = false; // a 304 no longer matched its entry: refetch without validators
        let mut pause_response: Option<RequestInfo> = None; // set by `PauseResponse`: the final hop's response is paused
        // Client Hints "Critical-CH": the origins whose response already restarted this navigation (one
        // restart per origin, so a response that keeps naming hints the request lacks cannot loop).
        let mut critical_restarts: Vec<String> = Vec::new();
        // Set by a restart: the next pass is the same request again, not a new one to announce to observers.
        let mut restarted = false;

        // Resource Timing's TAO check runs against the requesting document's
        // origin. An iframe's navigation is checked against its parent, as
        // the loader names it (else the referrer), never `req.origin`: that
        // is the Origin header's, for a form POST the frame's own document.
        // An iframe whose parent is unknown fails closed (an opaque origin).
        let mut timing_origin = if req.destination == Destination::Iframe {
            Some(req.timing_origin.clone().unwrap_or_else(|| {
                req.referrer.as_ref().map_or_else(|| "null".into(), |r| r.origin().ascii_serialization())
            }))
        } else {
            req.timing_origin.clone().or_else(|| req.origin.clone())
        };
        loop {
            crate::timing::note(|t| {
                // Authorization belongs to this response. Local or intercepted
                // responses must not inherit a grant from a preceding hop.
                t.timing_allow_checked = false;
                t.fetch_start = if redirects == 0 && critical_restarts.is_empty() { t.start } else { Some(Instant::now()) };
                t.connection = None;
                t.request_start = None;
                t.first_interim_response_start = None;
                t.response_start = None;
            });
            // Upgrade Insecure Requests / Mixed Content autoupgrade, on the first hop and on every
            // redirect target: before anything below derives from the URL (origin, site, cookies, cache).
            if crate::secure_context::insecure_step(req.defaults.insecure, req.destination, req.is_imageset, &req.url)
                == crate::secure_context::InsecureStep::Upgrade
                && req.url.set_scheme("https").is_err()
            {
                return Err(NetError::InvalidUrl);
            }
            // Same-origin to the requester (`cors::is_same_origin_request`),
            // once per hop: a request without an initiator is browser-owned;
            // a tainted ("null") or unparsable one is never same-origin.
            let same_origin = req.origin.is_none()
                || (!tainted && origin_url.as_ref().is_some_and(|o| cors::same_origin(o, &req.url)));
            let cors_cross = self.shared.config.enforce_cors && req.mode == RequestMode::Cors && !same_origin;
            no_cors_opaque |= req.mode == RequestMode::NoCors && !same_origin;
            // Same-origin as far as the response's tainting goes (`no_cors_opaque`).
            let basic_tainting = same_origin && !no_cors_opaque;
            site = site.max(hop_site(&req, origin_url.as_ref()));
            // The first hop of a request its caller's thread paused comes
            // with its headers built, its start published and its decision.
            let (mut headers, mut decided) = match staged.take() {
                Some(staged) => (staged.headers, Some(staged.decision)),
                None => (
                    self.shared.build_headers(
                        &self.cookies,
                        &req,
                        referrer.referrer.as_ref(),
                        origin_url.as_ref(),
                        cors_cross,
                        site,
                        basic_tainting,
                        tainted,
                        redirects > 0,
                    ),
                    None,
                ),
            };
            // Device Bound Session Credentials: a session whose bound cookie is missing holds this
            // request until its refresh ran (§8.5), then the cookies are chosen again.
            if decided.is_none()
                && self.shared.dbsc_active.load(Ordering::Relaxed)
                && matches!(req.url.scheme(), "http" | "https")
                && includes_credentials(req.hop_credentials(basic_tainting), basic_tainting)
                && !req.cross_site_prefetch
                && req.defaults.ephemeral_cookies.is_none()
                && !req.headers.contains_key(header::COOKIE)
                && !cookies_blocked(&req, &req.url)
            {
                let (refreshed, skipped) = self.dbsc_refresh_hop(&req, origin_url.as_ref(), site).await;
                if refreshed {
                    let fresh = self.shared.build_headers(
                        &self.cookies,
                        &req,
                        referrer.referrer.as_ref(),
                        origin_url.as_ref(),
                        cors_cross,
                        site,
                        basic_tainting,
                        tainted,
                        redirects > 0,
                    );
                    match fresh.get(header::COOKIE) {
                        Some(v) => {
                            headers.insert(header::COOKIE, v.clone());
                        }
                        None => {
                            headers.remove(header::COOKIE);
                        }
                    }
                }
                if let Some(val) = skipped.and_then(|s| HeaderValue::from_str(&s).ok()) {
                    headers.insert(http::HeaderName::from_static("secure-session-skipped"), val);
                }
            }
            let cache_mode = self.shared.cache_mode(&req, &mut headers);
            // The request as sent, made for each consumer (the observers here,
            // an interceptor below) instead of copied for both up front.
            let info = |headers: &HeaderMap| RequestInfo {
                url: req.url.clone(),
                method: req.method.clone(),
                headers: headers.clone(),
                post_data: req.body.clone(),
                destination: req.destination,
                frame_id: req.frame_id.clone(),
                loader_id: req.loader_id.clone(),
            };
            if decided.is_none() && !std::mem::take(&mut restarted) {
                let redirect_resp = redirect_response.take();
                self.shared.emit_with(|| NetEvent::RequestWillBeSent {
                    id,
                    request: Box::new(info(&headers)),
                    redirect_response: redirect_resp.map(Box::new),
                    timestamp: self.shared.now(),
                    wall_time: wall_time(),
                });
            }

            // Observers must see a start before every terminal/response path,
            // including local data URLs and requests rejected before I/O.
            if req.destination != Destination::WebBundle {
                if let Some(store) = req.defaults.web_bundles.clone() {
                    if let Some(res) = store.resolve_pinned(&req.url, req.web_bundle_pin).await {
                        return self.serve_webbundle(id, &req, sink, same_origin, res);
                    }
                }
            }
            if req.url.scheme() == "data" {
                return self.serve_data(id, &req, sink, None);
            }
            if req.url.scheme() == "blob" {
                return self.serve_blob(id, &req, sink);
            }
            if req.url.scheme() == "file" && self.shared.config.file_urls {
                // Chrome refuses redirects into local files.
                if redirects > 0 {
                    return Err(NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
                }
                return self.serve_file(id, &req, sink).await;
            }
            match req.url.scheme() {
                "http" | "https" => {}
                s => return Err(NetError::UnsupportedScheme(s.to_owned())),
            }
            // Mixed Content §4.4: an `http:` hop of a request from a secure context that was not upgraded above.
            if crate::secure_context::insecure_step(req.defaults.insecure, req.destination, req.is_imageset, &req.url)
                == crate::secure_context::InsecureStep::Block
            {
                return Err(NetError::Blocked("net::ERR_BLOCKED_BY_MIXED_CONTENT".into()));
            }
            if self.shared.offline.load(Ordering::Acquire) {
                return Err(NetError::Blocked("net::ERR_INTERNET_DISCONNECTED".into()));
            }
            if req.mode == RequestMode::SameOrigin && !same_origin {
                return Err(NetError::Cors("Cross-origin request in same-origin mode".into()));
            }
            // Fetch "main fetch": a no-cors request that is not same-origin with basic tainting
            // may only follow redirects (`redirect: "manual"` would expose an opaque redirect).
            // (A FedCM request is the browser's own: nothing of its response reaches a page, and it never follows a redirect.)
            if req.mode == RequestMode::NoCors && !basic_tainting && req.redirect != RedirectMode::Follow && req.destination != Destination::WebIdentity {
                return Err(NetError::Cors("Cross-origin no-cors request whose redirect mode is not follow".into()));
            }

            // CDP Fetch interception (request stage).
            let interceptor = if req.skip_interception || !self.shared.has_interceptor.load(Ordering::Acquire) {
                None
            } else {
                self.shared.interceptor.lock().unwrap().clone()
            };
            let (mut method, mut url, mut headers, mut body) =
                (req.method.clone(), req.url.clone(), headers, req.body.clone());
            // `Some(None)`: the interceptor dropped its reply.
            let decision = match (decided.take(), &interceptor) {
                (Some(decision), _) => Some(decision),
                (None, Some(i)) => {
                    let (tx, rx) = oneshot::channel();
                    i.paused(PausedRequest { id, request: info(&headers) }, tx);
                    Some(rx.await.ok())
                }
                (None, None) => None,
            };
            match decision {
                None => {}
                Some(Some(InterceptDecision::PauseResponse)) => {
                    if pause_response.is_none() {
                        pause_response = Some(info(&headers));
                    }
                }
                Some(Some(InterceptDecision::Continue { url: u, method: m, headers: h, body: b })) => {
                    if let Some(u) = u {
                        url = u;
                    }
                    if let Some(m) = m {
                        method = m;
                    }
                    if let Some(h) = h {
                        headers = h;
                    }
                    if b.is_some() {
                        body = b;
                    }
                }
                Some(Some(InterceptDecision::Fulfill { status, headers: h, body: b })) => {
                    return self.fulfill(id, &req, sink, status, h, b);
                }
                Some(Some(InterceptDecision::Fail(reason))) => return Err(NetError::Blocked(cdp_reason(&reason))),
                Some(None) => return Err(NetError::Other("interception dropped".into())),
            }

            // HTTP Basic authentication (Fetch "HTTP-network-or-cache fetch" steps for credentials).
            // User information in the URL (a link's, XHR `open(method, url, async, user, pass)`'s)
            // is never sent as part of it; it answers a challenge, replacing what the session had
            // stored. Without any, the session's credentials for this origin and path go out
            // before one. A hop without credentials, a request with an `Authorization` of its
            // own, and one whose body came from a stream take part in neither.
            // Only a same-origin request answers a challenge with them: a cross-origin one (a CORS XHR to
            // another origin whose `open()` gave user and password) goes without, as in Chrome (WPT xhr/
            // access-control-preflight-credential-*: the 401 reaches the page).
            let url_credentials = crate::auth::take_userinfo(&mut url).filter(|_| basic_tainting);
            let basic_hop = includes_credentials(req.hop_credentials(basic_tainting), basic_tainting)
                && !headers.contains_key(header::AUTHORIZATION)
                && !req.body_from_stream
                && !req.cross_site_prefetch;
            // pyro: a credentialless context (an ephemeral cookie jar) has its own, empty authentication
            // session: it neither reads nor writes the client's stored Basic credentials, which the
            // normal partition cached (including from URL userinfo).
            let ephemeral_session = req.defaults.ephemeral_cookies.is_some();
            let mut preemptive = None;
            if basic_hop && url_credentials.is_none() && !ephemeral_session {
                if self.shared.basic_auth_stored.load(std::sync::atomic::Ordering::Relaxed) {
                    preemptive = self.shared.basic_auth.lock().unwrap().preemptive(&url);
                }
                if let Some(value) = &preemptive {
                    headers.insert(header::AUTHORIZATION, value.clone());
                }
            }

            // Static files for an origin served from disk: after interception
            // (routes can still override) and before the cache and network.
            if (method == Method::GET || method == Method::HEAD) && !self.shared.config.static_files.is_empty() {
                let document = req.destination == Destination::Document;
                if let Some(hit) = self.shared.config.static_files.resolve(&url, document) {
                    return self.serve_static(id, &req, sink, &url, &method, hit, cors_cross, same_origin).await;
                }
            }

            // CORS preflight.
            if cors_cross && cors::needs_preflight(&req) {
                let origin = req.origin.clone().unwrap_or_else(|| "null".into());
                let covered = self.preflight.borrow_mut().covers(&req, &origin);
                if !covered {
                    let mut ph = cors::preflight_request_headers(&req, &origin);
                    // The preflight is a browser-made request of the same agent: it carries the agent's default
                    // `User-Agent` and `Accept-Language` too (Chrome sends both; a server that insists on a user
                    // agent, as WPT's header-user-agent.py does, answers the OPTIONS with 400 otherwise). A value
                    // the page set itself stays out of it: the preflight must not carry author-controlled headers.
                    for name in [header::USER_AGENT, header::ACCEPT_LANGUAGE] {
                        if !req.headers.contains_key(&name) {
                            if let Some(v) = headers.get(&name) {
                                ph.insert(name, v.clone());
                            }
                        }
                    }
                    for name in [header::REFERER, SEC_FETCH_SITE, SEC_FETCH_MODE, SEC_FETCH_DEST] {
                        if let Some(v) = headers.get(&name) {
                            ph.insert(name, v.clone());
                        }
                    }
                    let _permit = self.origin_semaphore(&url).acquire_owned().await;
                    let pool_key = PoolKeyRef::from_request(&req, self.shared.ignore_certificate_errors.load(Ordering::Relaxed));
                    let resp = self.send_with_hints(Method::OPTIONS, &url, ph, &[], None, None, pool_key, true).await?;
                    let status = resp.status().as_u16();
                    let rh = resp.headers().clone();
                    // Only the head counts: a preflight body is not waited for (one that never
                    // ends must not stall the request). An unread HTTP/1 body costs its connection.
                    drop(resp);
                    self.preflight.borrow_mut().record(status, &rh, &req, &origin).map_err(NetError::Cors)?;
                }
            }

            // HTTP cache (RFC 9111), after request-stage interception and CORS
            // preflight so that both still apply to cached responses.
            // A response to be paused is neither served from nor stored in it.
            // A cross-site speculation prefetch (made without the user's credentials) neither
            // reads nor writes it: its response must not answer another request.
            // Fetch "HTTP cache partitions": the top-level site and the requesting frame's site this
            // hop was made under (`cache_partition`). Without both the request neither reads nor
            // fills the cache: an unknown site must not be one bucket for every document that has none.
            let initiator_site = if initiator_same_as_top {
                req.top_level_site.as_deref()
            } else {
                initiator_site_owned.as_deref()
            };
            let partition = cache_partition(&req, &url, initiator_site);
            let cacheable = method == Method::GET
                && partition.is_some()
                && !req.cross_site_prefetch
                && body.is_none()
                && pause_response.is_none()
                // pyro: a credentialless context's responses (made with its own, empty cookie jar and
                // authentication) neither come from nor go into the caches the normal partition shares.
                && req.defaults.ephemeral_cookies.is_none();
            // RFC 9111 §3 allows caching responses to POST/PATCH when they carry explicit
            // freshness information and a `Content-Location` matching the effective request URI.
            let storable_unsafe = matches!(method, Method::POST | Method::PATCH)
                && partition.is_some()
                && !req.cross_site_prefetch
                && pause_response.is_none()
                && req.defaults.ephemeral_cookies.is_none();
            let request_time = wall_time();
            // Request headers snapshot for storing a response (`Vary` matching); deferred past
            // cache hits so hits never clone `HeaderMap`.
            let mut sent: Option<HeaderMap> = None;
            // The dictionary this hop offered, which `dcb` and `dcz` decode with.
            let offered = if self.shared.has_dictionaries.load(Ordering::Acquire) {
                headers
                    .get(crate::dictionary::AVAILABLE_DICTIONARY)
                    .and_then(|v| self.shared.dictionaries.lock().unwrap().by_header(v))
            } else {
                None
            };
            // pyro: whether this hop carries credentials (as the cookie decision above): the cache
            // serves a response only to a request of the same kind (`HttpCache::lookup`).
            let credentialed = !req.cross_site_prefetch
                && (includes_credentials(req.hop_credentials(basic_tainting), basic_tainting) || headers.contains_key(header::AUTHORIZATION));
            let mut revalidating = None;
            let mut completing_partial: Option<(crate::cache::Cached, u64)> = None;
            // A stored redirect: followed below as a network one would be.
            let mut cached_redirect = None;
            if cacheable {
                let lookup = self.shared.cache.lock().unwrap().lookup(
                    partition.as_deref(),
                    &url,
                    &headers,
                    credentialed,
                    cache_mode,
                    request_time,
                );
                match lookup {
                    crate::cache::Lookup::Hit(cached) if cached.status.is_redirection() => {
                        cached_redirect = Some(cached);
                    }
                    crate::cache::Lookup::Hit(cached) => {
                        if matches!(req.destination, Destination::Document | Destination::Iframe | Destination::Prefetch)
                            && cached.status == StatusCode::OK
                            && crate::sxg::classify_content_type(&cached.headers).is_some()
                        {
                            let sxg_res = self
                                .process_sxg(&url, &headers, &cached.headers, &cached.body, partition.as_deref())
                                .await;
                            match sxg_res {
                                SxgOutcome::Valid { mut inner_url, status: inner_status, headers: inner_headers, body: inner_body, encoded_len, .. } => {
                                    if req.destination == Destination::Prefetch {
                                        let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                                        return self.serve_cached(id, &req, sink, &url, cached, hop, true, 0);
                                    }
                                    if inner_url.fragment().is_none() {
                                        inner_url.set_fragment(url.fragment());
                                    }
                                    deliver(
                                        sink,
                                        ResponseEvent::Redirect {
                                            from: url.clone(),
                                            to: inner_url.clone(),
                                            status: StatusCode::SEE_OTHER,
                                            headers: cached.headers.clone(),
                                        },
                                    );
                                    let head = self
                                        .head(&inner_url, inner_status, inner_headers, ResponseKind::Basic, true)
                                        .over(cached.protocol);
                                    return self.deliver_sxg_body(id, &req, sink, head, inner_body, encoded_len);
                                }
                                SxgOutcome::Fallback { mut fallback_url, .. } => {
                                    if req.destination == Destination::Prefetch {
                                        return Err(NetError::Other("net::ERR_INVALID_SIGNED_EXCHANGE".into()));
                                    }
                                    if fallback_url.fragment().is_none() {
                                        fallback_url.set_fragment(url.fragment());
                                    }
                                    redirects += 1;
                                    if redirects > self.shared.config.max_redirects {
                                        return Err(NetError::TooManyRedirects);
                                    }
                                    let outer_head = self
                                        .head(&url, cached.status, cached.headers.clone(), ResponseKind::Basic, redirects > 1)
                                        .over(cached.protocol);
                                    deliver(
                                        sink,
                                        ResponseEvent::Redirect {
                                            from: url.clone(),
                                            to: fallback_url.clone(),
                                            status: StatusCode::SEE_OTHER,
                                            headers: cached.headers,
                                        },
                                    );
                                    referrer.redirect(&url, &outer_head.headers);
                                    req.referrer_policy = referrer.policy;
                                    req.url = fallback_url;
                                    redirect_response = Some(outer_head);
                                    continue;
                                }
                                SxgOutcome::Error { .. } => {
                                    return Err(NetError::Other("net::ERR_INVALID_SIGNED_EXCHANGE".into()));
                                }
                            }
                        }
                        // A stored response passes the TAO check a network one would.
                        crate::timing::note_timing_allow(&url, &cached.headers, timing_origin.as_deref());
                        let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                        return self.serve_cached(id, &req, sink, &url, cached, hop, true, 0);
                    }
                    crate::cache::Lookup::StaleWhileRevalidate(cached) => {
                        // RFC 5861: served stale, revalidated in the background.
                        let cookies = includes_credentials(req.hop_credentials(basic_tainting), basic_tainting);
                        self.revalidate_in_background(&req, &url, &headers, &cached, partition.as_deref(), credentialed, cookies);
                        crate::timing::note_timing_allow(&url, &cached.headers, timing_origin.as_deref());
                        let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                        return self.serve_cached(id, &req, sink, &url, cached, hop, true, 0);
                    }
                    crate::cache::Lookup::Revalidate(cached) if !unconditional => {
                        if cacheable || storable_unsafe {
                            sent = Some(headers.clone());
                        }
                        for (name, value) in cached.validators() {
                            headers.insert(name, value);
                        }
                        revalidating = Some(cached);
                    }
                    crate::cache::Lookup::CompletePartial { cached, from } if !unconditional => {
                        if let Ok(v) = HeaderValue::from_str(&format!("bytes={from}-")) {
                            if cacheable || storable_unsafe {
                                sent = Some(headers.clone());
                            }
                            headers.insert(header::RANGE, v);
                            completing_partial = Some((cached, from));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(cached) = cached_redirect {
                let (status, resp_headers) = (cached.status, cached.headers);
                corp_check(&req, &url, &resp_headers)?;
                if cors_cross {
                    cors::cors_check(&resp_headers, req.origin.as_deref().unwrap_or("null"), req.credentials)
                        .map_err(NetError::Cors)?;
                }
                match req.redirect {
                    RedirectMode::Error => return Err(NetError::RedirectNotAllowed),
                    RedirectMode::Manual => {
                        crate::timing::note_timing_allow(&url, &resp_headers, timing_origin.as_deref());
                        let head = self
                            .head(&url, status, resp_headers, ResponseKind::OpaqueRedirect, redirects > 0)
                            .over(cached.protocol);
                        return self.finish_empty(id, &req, sink, head);
                    }
                    RedirectMode::Follow => {}
                }
                // Only redirects with a `Location` are stored (`HttpCache::storable`).
                let loc = resp_headers
                    .get(header::LOCATION)
                    .map(|v| location_text(v.as_bytes()))
                    .ok_or_else(|| NetError::Other("cached redirect without a Location".into()))?;
                let mut target = url.join(&loc).map_err(|_| NetError::InvalidUrl)?;
                if target.fragment().is_none() {
                    target.set_fragment(url.fragment());
                }
                if !matches!(target.scheme(), "http" | "https") {
                    return Err(NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
                }
                let has_credentials = !target.username().is_empty() || target.password().is_some();
                if has_credentials
                    && self.shared.config.enforce_cors
                    && req.mode == RequestMode::Cors
                    && (cors_cross || tainted || origin_url.as_ref().is_some_and(|o| !cors::same_origin(o, &target)))
                {
                    return Err(NetError::Cors("Redirect to a URL with credentials".into()));
                }
                // A cached redirect of a prefetch is held to the same site bound as a network one.
                if req.prefetch_redirect_stop.as_ref().is_some_and(|stop| stop.crosses_site(&url, &target)) {
                    return Err(NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
                }
                crate::timing::note_timing_allow(&url, &resp_headers, timing_origin.as_deref());
                redirects += 1;
                if redirects > self.shared.config.max_redirects {
                    return Err(NetError::TooManyRedirects);
                }
                let cross_origin = !cors::same_origin(&url, &target);
                crate::timing::note(|t| {
                    t.redirect_end = Some(Instant::now());
                    t.redirect_count = t.redirect_count.saturating_add(1);
                    t.cross_origin_redirect |= cross_origin;
                });
                let mut head = self
                    .head(&url, status, resp_headers.clone(), ResponseKind::Basic, redirects > 1)
                    .over(cached.protocol);
                head.from_cache = true;
                deliver(sink, ResponseEvent::Redirect { from: url.clone(), to: target.clone(), status, headers: resp_headers });
                // Only GET requests are cached: no method or body change applies.
                if cross_origin {
                    if timing_origin.as_ref().is_some_and(|origin| !url_origin_eq_str(&url, origin)) {
                        timing_origin = Some("null".into());
                    }
                    req.headers.remove(header::AUTHORIZATION);
                    req.headers.remove(header::COOKIE);
                    if cors_cross {
                        tainted = true;
                        // Fetch §4.4 "HTTP-redirect fetch" step 15: only replace request's origin
                        // with an opaque origin when both locationURL and actualResponse's URL are
                        // cross-origin to request's origin (a cross-origin redirect back to the
                        // requester's origin taints `Origin` on the wire to "null" while keeping
                        // request's origin for the CORS check).
                        if origin_url.as_ref().is_some_and(|o| !cors::same_origin(o, &target) && !cors::same_origin(o, &url)) {
                            req.origin = Some("null".into());
                        }
                    }
                }
                referrer.redirect(&url, &head.headers);
                req.referrer_policy = referrer.policy;
                req.url = target;
                redirect_response = Some(head);
                continue;
            }
            // Opt-in shared public assets: only after a private miss, only for
            // credential-free requests, fresh entries only (never revalidated).
            let shared_assets = self
                .shared
                .config
                .shared_asset_cache
                .as_ref()
                .filter(|_| cacheable && crate::cache::shared_request_eligible(&headers));
            if let (Some(store), None) = (shared_assets, revalidating.as_ref()) {
                let lookup = store.with(|c| c.lookup(None, &url, &headers, credentialed, cache_mode, request_time));
                if let crate::cache::Lookup::Hit(cached) = lookup {
                    crate::timing::note_timing_allow(&url, &cached.headers, timing_origin.as_deref());
                    let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                    return self.serve_cached(id, &req, sink, &url, cached, hop, true, 0);
                }
            }
            if cache_mode == CacheMode::OnlyIfCached && revalidating.is_none() {
                return Err(NetError::Other("net::ERR_CACHE_MISS".into()));
            }
            // RFC 9111 §5.2.1.7: a request that asks for a stored response only (`Cache-Control:
            // only-if-cached`, as opposed to the Fetch cache mode above) that the cache cannot answer
            // as it is (nothing stored, or stale: it may not be revalidated) gets a 504.
            if cacheable && crate::cache::Directives::parse(&headers, true).only_if_cached {
                let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                let cached = crate::cache::Cached {
                    id: 0,
                    status: StatusCode::GATEWAY_TIMEOUT,
                    headers: HeaderMap::new(),
                    body: Bytes::new(),
                    protocol: Version::HTTP_11,
                    encoded_len: 0,
                    mime_info: None,
                };
                return self.serve_cached(id, &req, sink, &url, cached, hop, false, 0);
            }

            if sent.is_none() && (cacheable || storable_unsafe) {
                sent = Some(headers.clone());
            }

            let permit = self.origin_semaphore(&url).acquire_owned().await;
            let request_start = Instant::now();
            let mut auth_attempts = 0;
            let auth_interceptor = interceptor.as_ref().filter(|i| i.handles_auth());
            // A 401 this hop can answer itself: with the URL's credentials, or the session's for
            // the challenge's realm (a stored one for this origin).
            let basic_retry = basic_hop
                && auth_interceptor.is_none()
                && (url_credentials.is_some()
                    || (!ephemeral_session
                        && self.shared.basic_auth_stored.load(std::sync::atomic::Ordering::Relaxed)
                        && self.shared.basic_auth.lock().unwrap().knows(&url)));
            // The credentials a retry sent: stored once the server accepts them.
            let mut basic_sent: Option<(String, HeaderValue)> = None;
            // Client Hints "Critical-CH": the hints the origin had enabled when this navigation request was made.
            let hints_before = (req.destination == Destination::Document).then(|| {
                if self.shared.has_client_hints.load(Ordering::Acquire) {
                    self.shared.client_hints.lock().unwrap().hints_of(&url)
                } else {
                    crate::client_hints::HintSet::EMPTY
                }
            });
            let mut resp = loop {
                // Only navigations act on 103 Early Hints; subresources skip the channel + select! overhead.
                let mut deliver_hints = |hdrs: HeaderMap| {
                    deliver(sink, ResponseEvent::EarlyHints { url: url.clone(), headers: hdrs });
                };
                let hints_cb: Option<&mut dyn FnMut(HeaderMap)> = if matches!(req.destination, Destination::Document | Destination::Iframe) {
                    Some(&mut deliver_hints)
                } else {
                    None
                };
                let pool_key = PoolKeyRef::from_request(&req, self.shared.ignore_certificate_errors.load(Ordering::Relaxed));
                let allow_421 = !(req.body_from_stream && req.body.is_some());
                let sent = if auth_interceptor.is_some() || basic_retry {
                    self.send_with_hints(method.clone(), &url, headers.clone(), &req.header_case, body.clone(), hints_cb, pool_key, allow_421).await
                } else {
                    self.send_with_hints(method.clone(), &url, std::mem::take(&mut headers), &req.header_case, body.take(), hints_cb, pool_key, allow_421).await
                };
                // `resp` is None for a 407 to CONNECT: no response to fall back on.
                let (resp, proxy, scheme, realm) = match sent {
                    Ok(resp) => {
                        let proxy = resp.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED;
                        if basic_retry && !proxy && resp.status() == StatusCode::UNAUTHORIZED {
                            let challenge = auth_challenge(resp.headers(), header::WWW_AUTHENTICATE);
                            if preemptive.is_some() && headers.get(header::AUTHORIZATION) == preemptive.as_ref() {
                                // The session's credentials were refused: they are gone.
                                self.shared.basic_auth.lock().unwrap().evict(&url, preemptive.as_ref().unwrap());
                            }
                            // Chrome then answers the challenge with what is stored for its realm.
                            if let Some((scheme, realm)) = challenge.filter(|_| auth_attempts == 0) {
                                let value = match &url_credentials {
                                    Some((user, password)) if scheme == "basic" => basic_authorization(user, password).ok(),
                                    None if scheme == "basic" && !ephemeral_session => {
                                        self.shared.basic_auth.lock().unwrap().for_realm(&url, &realm)
                                    }
                                    _ => None,
                                };
                                if let Some(value) = value {
                                    headers.insert(header::AUTHORIZATION, value.clone());
                                    basic_sent = Some((realm, value));
                                    auth_attempts += 1;
                                    // The challenge's body is dropped unread, as for an interceptor's retry.
                                    drop(resp);
                                    continue;
                                }
                            }
                            break resp;
                        }
                        if (resp.status() != StatusCode::UNAUTHORIZED && !proxy) || auth_interceptor.is_none() {
                            break resp;
                        }
                        let challenge_header =
                            if proxy { header::PROXY_AUTHENTICATE } else { header::WWW_AUTHENTICATE };
                        let Some((scheme, realm)) = auth_challenge(resp.headers(), challenge_header) else {
                            break resp;
                        };
                        // Chrome answers the first Basic 401 with the URL's own credentials before asking the interceptor.
                        if let (true, Some((user, password)), false, 0, "basic") =
                            (basic_hop, &url_credentials, proxy, auth_attempts, scheme.as_str())
                        {
                            if let Ok(value) = basic_authorization(user, password) {
                                headers.insert(header::AUTHORIZATION, value);
                                auth_attempts += 1;
                                drop(resp);
                                continue;
                            }
                        }
                        (Some(resp), proxy, scheme, realm)
                    }
                    Err(SendError::ProxyChallenge { scheme, realm }) if auth_interceptor.is_some() => {
                        (None, true, scheme, realm)
                    }
                    Err(e) => {
                        if cors_cross && cors::needs_preflight(&req) {
                            let origin = req.origin.as_deref().unwrap_or("null");
                            self.preflight.borrow_mut().clear(&req, origin);
                        }
                        // Network Error Logging: a failure to get a response (a report upload has no policy).
                        if self.shared.nel.is_active() && req.destination != Destination::Report {
                            if let Some((phase, kind)) = nel_failure(&e) {
                                self.shared.nel.record(
                                    &url,
                                    &method,
                                    || referrer.referrer.clone(),
                                    &HeaderMap::new(),
                                    request_start,
                                    crate::nel::Outcome::Failure { phase, kind },
                                );
                            }
                        }
                        return Err(e.into());
                    }
                };
                let Some(interceptor) = auth_interceptor else { unreachable!("no challenge without an interceptor") };
                if auth_attempts >= self.shared.config.max_auth_retries {
                    return Err(NetError::Blocked("net::ERR_INVALID_AUTH_CREDENTIALS".into()));
                }
                let proxy_state = if proxy { self.proxy_for(&url) } else { None };
                let (tx, rx) = oneshot::channel();
                interceptor.auth_required(
                    AuthChallenge {
                        id,
                        request: RequestInfo {
                            url: url.clone(),
                            method: method.clone(),
                            headers: headers.clone(),
                            post_data: body.clone(),
                            destination: req.destination,
                            frame_id: req.frame_id.clone(),
                            loader_id: req.loader_id.clone(),
                        },
                        origin: proxy_state
                            .map_or_else(|| url.origin().ascii_serialization(), |p| p.origin().to_owned()),
                        scheme: scheme.clone(),
                        realm,
                        proxy,
                    },
                    tx,
                );
                match rx.await {
                    Ok(AuthDecision::Default | AuthDecision::CancelAuth) => match resp {
                        Some(resp) => break resp,
                        None => return Err(NetError::Proxy(TUNNEL_FAILED)),
                    },
                    Ok(AuthDecision::ProvideCredentials { username, password }) => {
                        if proxy && proxy_state.is_none() {
                            return Err(NetError::Other("407 from a server that is not the proxy".into()));
                        }
                        if scheme != "basic" {
                            return Err(NetError::Other(format!("unsupported authentication scheme: {scheme}")));
                        }
                        let value = basic_authorization(&username, &password).map_err(NetError::Other)?;
                        // Proxy credentials belong to the connection, not to this
                        // request: `send` and the connector add them from now on.
                        match proxy_state {
                            Some(state) => state.set_authorization(value),
                            None => {
                                headers.insert(header::AUTHORIZATION, value);
                            }
                        }
                        auth_attempts += 1;
                        // Drop the challenge body without buffering it. Keep the same
                        // request ID and request-stage pause throughout auth retries.
                        drop(resp);
                    }
                    Err(_) => return Err(NetError::Other("authentication interception dropped".into())),
                }
            };
            // The server took the credentials a challenge was answered with: the session keeps them.
            if let Some((realm, value)) = basic_sent.take().filter(|_| !ephemeral_session) {
                let mut sessions = self.shared.basic_auth.lock().unwrap();
                if resp.status() == StatusCode::UNAUTHORIZED {
                    sessions.evict(&url, &value);
                } else {
                    sessions.store(&url, &realm, value);
                    self.shared.basic_auth_stored.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            // pyro: a response to an authentication retry answers the request as last sent, with
            // its `Authorization`: it is stored (if at all) under those headers and as credentialed,
            // never as the anonymous request that got the challenge (the shared asset store refuses
            // a request with credentials).
            let (sent, credentialed) = if auth_attempts > 0 && headers.contains_key(header::AUTHORIZATION) {
                (sent.map(|_| headers.clone()), true)
            } else {
                (sent, credentialed)
            };
            let status = resp.status();
            // Fetch "HTTP-network-or-cache fetch": a credentialed 401 to a request whose body
            // came from a stream is a network error (that body cannot be sent with credentials).
            if status == StatusCode::UNAUTHORIZED
                && req.body_from_stream
                && req.body.is_some()
                && !cors_cross
                && !tainted
                && includes_credentials(req.credentials, basic_tainting)
            {
                return Err(NetError::Other("A request with a streamed body got a 401".into()));
            }
            // The server's reason phrase when it is not the standard one (hyper keeps only those): XHR and fetch
            // report it as statusText, as Chromium does (`HTTP/1.1 204 UNICORNSWIN`).
            let reason = resp
                .extensions()
                .get::<hyper::ext::ReasonPhrase>()
                .map(|r| String::from_utf8_lossy(r.as_bytes()).into_owned());
            let protocol = resp.version();
            // HTTP/2 HPACK headers are decoded into independent allocations (not slices of an
            // HTTP/1 400 KB read buffer), so only HTTP/1 needs `own_headers` repacking.
            let resp_headers = if protocol == Version::HTTP_2 {
                std::mem::take(resp.headers_mut())
            } else {
                own_headers(std::mem::take(resp.headers_mut()))
            };
            // A connection opened for this request reports its phases; the
            // request went out once it was ready.
            let conn_info = resp.extensions().get::<crate::timing::ConnInfo>();
            let connection = conn_info
                .map(crate::timing::ConnInfo::timing)
                .filter(|c| c.start >= request_start);
            let mut first_byte = None;
            crate::timing::note(|t| {
                if protocol != Version::HTTP_2 && t.first_interim_response_start.is_none() {
                    first_byte = conn_info.and_then(|c| c.0.take_response_byte()).filter(|&b| b >= request_start);
                }
                t.response_start = Some(first_byte.unwrap_or_else(Instant::now));
                t.connection = connection;
                t.request_start = Some(connection.map_or(request_start, |c| c.end.max(request_start)));
            });
            if protocol == Version::HTTP_2 {
                self.multiplexing(&url);
            }
            // pyro: the same decision as the cookies sent (`includes_credentials`): a tainted hop
            // (a no-cors chain that went through another origin) neither sends nor stores.
            let stores_cookies = includes_credentials(req.hop_credentials(basic_tainting), basic_tainting);
            self.store_cookies(&req, &url, &resp_headers, stores_cookies);
            // Device Bound Session Credentials: a registration, a pushed challenge, or the end of
            // sessions (`Clear-Site-Data`) in this response.
            self.dbsc_response(&req, &url, &resp_headers, stores_cookies).await;
            // Network Error Logging: this exchange (each redirect hop and each revalidation is one) is reported
            // when a policy of the origin asks for it; its `Report-To` and `NEL` headers count first. A response
            // the HTTP cache serves never gets here.
            if self.shared.nel.is_active() && req.destination != Destination::Report {
                self.shared.nel.record(
                    &url,
                    &method,
                    || referrer.header(&url).and_then(|s| Url::parse(&s).ok()),
                    &resp_headers,
                    request_start,
                    crate::nel::Outcome::Response { status: status.as_u16(), protocol },
                );
            }
            // FedCM login status (https://w3c-fedid.github.io/FedCM/#idp-login-status-header): an IdP's `Set-Login`.
            if let Some(value) = resp_headers.get("set-login").and_then(|v| v.to_str().ok()) {
                if login_status_allowed(&req, &url) {
                    self.shared.nel.set_login(&url, value);
                }
            }
            // Client Hints: a top-level document's `Accept-CH` (a redirect's too) replaces the origin's
            // set; `Clear-Site-Data` clears it from a navigation or a same-origin fetch, not a subframe's.
            let top_level_ch = req.destination == Destination::Document
                && !req.cross_site_prefetch
                && !req.headers.get("sec-purpose").is_some_and(|v| v.as_bytes() == b"prefetch;prerender");
            let same_origin_ch = basic_tainting && req.destination != Destination::Iframe;
            let maybe_accept_ch = top_level_ch && resp_headers.contains_key("accept-ch");
            let maybe_clear_ch = (top_level_ch || same_origin_ch)
                && self.shared.has_client_hints.load(Ordering::Acquire)
                && resp_headers.contains_key(crate::dictionary::CLEAR_SITE_DATA);
            if maybe_accept_ch || maybe_clear_ch {
                let mut store = self.shared.client_hints.lock().unwrap();
                store.response(&url, &resp_headers, top_level_ch, same_origin_ch);
                self.shared.has_client_hints.store(!store.is_empty(), Ordering::Release);
            }
            // Client Hints "Critical-CH" (a navigation's response, a redirect's included, with a safe method): hints it
            // names as critical that its origin has just enabled and the request lacked make the agent send the request
            // again, once per origin, with them (the first response is dropped; its cookies were stored above).
            let safe_method = |m: &Method| matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE);
            if let (Some(before), true) = (
                &hints_before,
                self.shared.has_client_hints.load(Ordering::Acquire)
                    && resp_headers.contains_key("critical-ch")
                    && safe_method(&method)
                    && safe_method(&req.method)
                    && !req.cross_site_prefetch,
            ) {
                let origin = url.origin().ascii_serialization();
                if !critical_restarts.contains(&origin) {
                    let default_agent = req.defaults.user_agent.is_none()
                        && (self.shared.settings_default.load(Ordering::Acquire)
                            || self.shared.settings.lock().unwrap().user_agent.is_none())
                        && req.defaults.client_hints.is_none();
                    let denied = req.defaults.ch_denied.as_deref().map_or(&[][..], |v| v.as_slice());
                    let restart = !req.defaults.no_accept_ch
                        && self.shared.client_hints.lock().unwrap().critical_restart(&url, &resp_headers, before, default_agent, denied);
                    if restart {
                        critical_restarts.push(origin);
                        crate::timing::note(|t| t.critical_ch_restart = Some(Instant::now()));
                        // The dropped response's body is not read (the connection goes with it).
                        drop(resp);
                        drop(permit);
                        restarted = true;
                        continue;
                    }
                }
            }
            let response_time = wall_time();
            if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE)
                && (status.is_success() || status.is_redirection())
            {
                self.invalidate_after_unsafe(partition.as_deref(), &url, &resp_headers);
            }
            if status == StatusCode::NOT_MODIFIED {
                if let Some(cached) = revalidating.take() {
                    drop(resp);
                    drop(permit);
                    // pyro: into an entry of the same kind as the request as last sent only.
                    let updated = self.shared.cache.lock().unwrap().update_from_304(
                        &url,
                        cached.id,
                        &resp_headers,
                        request_time,
                        response_time,
                        credentialed,
                    );
                    match updated {
                        Some(updated) => {
                            crate::timing::note_timing_allow(&url, &updated.headers, timing_origin.as_deref());
                            let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                            // Resource Timing: a revalidated response is delivered "cache".
                            crate::timing::note(|t| t.revalidated = true);
                            return self.serve_cached(id, &req, sink, &url, updated, hop, false, 0);
                        }
                        None => {
                            unconditional = true;
                            continue;
                        }
                    }
                }
            }

            // Fetch's cross-origin resource policy check, on every response a
            // `no-cors` request gets (a redirect's included) before it is used.
            corp_check(&req, &url, &resp_headers)?;
            // Redirects.
            // Fetch's redirect statuses: 300, 304, 305 and 306 are ordinary responses.
            let mut manual_opaque_redirect = false;
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                // Fetch "HTTP fetch": the CORS check covers a redirect response too, and runs
                // before the redirect mode is looked at (a manual redirect is checked as well).
                if cors_cross {
                    cors::cors_check(&resp_headers, req.origin.as_deref().unwrap_or("null"), req.credentials)
                        .map_err(NetError::Cors)?;
                }
                // The redirect mode decides with a `Location`, or for `manual` without one delivers an
                // opaqueredirect with its body kept internally (unavailable to script, usable by SW).
                if resp_headers.contains_key(header::LOCATION) {
                    // A redirect with an explicit lifetime is stored (its body is not).
                    if let Some(sent) = sent.as_ref() {
                        let mut cache = self.shared.cache.lock().unwrap();
                        if cache.storable_request(&method, &url, status, &resp_headers, sent, cache_mode) {
                            cache.insert(partition.as_deref(), &url, sent, credentialed, status, &resp_headers, Bytes::new(), request_time, response_time, protocol, 0);
                        }
                    }
                    match req.redirect {
                        RedirectMode::Error => return Err(NetError::RedirectNotAllowed),
                        RedirectMode::Manual => {
                            crate::timing::note_timing_allow(&url, &resp_headers, timing_origin.as_deref());
                            drop(resp.into_body().collect().await);
                            drop(permit);
                            let head = self
                                .head(&url, status, resp_headers, ResponseKind::OpaqueRedirect, redirects > 0)
                                .over(protocol);
                            return self.finish_empty(id, &req, sink, head);
                        }
                        RedirectMode::Follow => {}
                    }
                } else {
                    match req.redirect {
                        RedirectMode::Error => return Err(NetError::RedirectNotAllowed),
                        RedirectMode::Manual => manual_opaque_redirect = true,
                        RedirectMode::Follow => {}
                    }
                }
                if !manual_opaque_redirect {
                if let Some(loc) = resp_headers.get(header::LOCATION).map(|v| location_text(v.as_bytes())) {
                    let mut target = url.join(&loc).map_err(|_| NetError::InvalidUrl)?;
                    // Fetch "HTTP-redirect fetch": a Location without a fragment keeps the
                    // current URL's.
                    if target.fragment().is_none() {
                        target.set_fragment(url.fragment());
                    }
                    // Fetch "HTTP-redirect fetch": only HTTP(S) survives a redirect, and a CORS
                    // request may not be sent to credentials in the URL of another origin.
                    if !matches!(target.scheme(), "http" | "https") {
                        return Err(NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
                    }
                    let has_credentials = !target.username().is_empty() || target.password().is_some();
                    if has_credentials
                        && self.shared.config.enforce_cors
                        && req.mode == RequestMode::Cors
                        && (cors_cross
                            || tainted
                            || origin_url.as_ref().is_some_and(|o| !cors::same_origin(o, &target)))
                    {
                        return Err(NetError::Cors("Redirect to a URL with credentials".into()));
                    }
                    // A streamed body cannot be sent again; only a 303 drops it.
                    if req.body_from_stream && req.body.is_some() && status != StatusCode::SEE_OTHER {
                        return Err(NetError::Other("A request with a streamed body cannot be redirected".into()));
                    }
                    crate::timing::note_timing_allow(&url, &resp_headers, timing_origin.as_deref());
                    drop(resp.into_body().collect().await);
                    drop(permit);
                    redirects += 1;
                    if redirects > self.shared.config.max_redirects {
                        return Err(NetError::TooManyRedirects);
                    }
                    // CSP3 "main fetch" on a redirect: the next hop is checked before it is
                    // requested (path parts no longer match once redirected).
                    if req.csp.as_ref().is_some_and(|csp| !csp.allows_redirect(&target)) {
                        return Err(NetError::Blocked(crate::csp::BLOCKED_BY_CSP.into()));
                    }
                    // Prerender redirects cannot leave the initiator origin; speculation prefetch
                    // redirects may cross sites, updating `Sec-Speculation-Tags` and credentials
                    // per hop against `initiator_site`.
                    if let Some(stop) = req.prefetch_redirect_stop.as_ref() {
                        if stop.initiator_origin.is_some() && stop.crosses_site(&url, &target) {
                            return Err(NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
                        }
                        if stop.site_bound && stop.initiator_origin.is_none() {
                            let same_site = stop.initiator_site.is_some()
                                && crate::cookies::partition_key(&target) == stop.initiator_site;
                            let tag_name = header::HeaderName::from_static("sec-speculation-tags");
                            if same_site {
                                if let Some(val) = stop
                                    .speculation_tags
                                    .as_deref()
                                    .and_then(|t| header::HeaderValue::from_str(t).ok())
                                {
                                    req.headers.insert(tag_name, val);
                                }
                            } else {
                                req.headers.remove(&tag_name);
                                req.cross_site_prefetch = true;
                            }
                        }
                    }
                    // A prefetch's hop into a service worker's scope: its fetch event cannot see the
                    // hops, so the prefetch fails here (the navigation fetches normally later).
                    if let Some(stop) = req.prefetch_redirect_stop.as_ref().filter(|stop| stop.stops_at(&target)) {
                        if stop.navigation {
                            // A navigation's hop into a scope: the redirect goes back to the caller,
                            // whose next request goes through that scope's worker.
                            let head = self
                                .head(&url, status, resp_headers, ResponseKind::OpaqueRedirect, redirects > 1)
                                .over(protocol);
                            return self.finish_empty(id, &req, sink, head);
                        }
                        return Err(NetError::Blocked("net::ERR_UNSAFE_REDIRECT".into()));
                    }
                    let cross_origin = !cors::same_origin(&url, &target);
                    crate::timing::note(|t| {
                        t.redirect_end = Some(Instant::now());
                        t.redirect_count = t.redirect_count.saturating_add(1);
                        t.cross_origin_redirect |= cross_origin;
                    });
                    let head = self
                        .head(&url, status, resp_headers.clone(), ResponseKind::Basic, redirects > 1)
                        .over(protocol);
                    deliver(
                        sink,
                        ResponseEvent::Redirect {
                            from: url.clone(),
                            to: target.clone(),
                            status,
                            headers: resp_headers,
                        },
                    );
                    // Fetch "HTTP-redirect fetch" step 12: 303 for a method other than GET or HEAD (a GET stays as
                    // it is, with all its headers), or 301/302 for POST, becomes GET without a body, and the
                    // request-body-header names are dropped (Content-Encoding, -Language, -Location, -Type).
                    if (status == StatusCode::SEE_OTHER && req.method != Method::HEAD && req.method != Method::GET)
                        || (matches!(status.as_u16(), 301 | 302) && req.method == Method::POST)
                    {
                        req.method = Method::GET;
                        req.body = None;
                        for h in [
                            header::CONTENT_TYPE,
                            header::CONTENT_LENGTH,
                            header::CONTENT_ENCODING,
                            header::CONTENT_LANGUAGE,
                            header::CONTENT_LOCATION,
                        ] {
                            req.headers.remove(h);
                        }
                    }
                    if !cors::same_origin(&url, &target) {
                        // Fetch serializes a redirect-tainted request origin
                        // as "null" for subsequent Timing-Allow-Origin checks.
                        if timing_origin.as_ref().is_some_and(|origin| !url_origin_eq_str(&url, origin)) {
                            timing_origin = Some("null".into());
                        }
                        req.headers.remove(header::AUTHORIZATION);
                        req.headers.remove(header::COOKIE);
                        if cors_cross || (!same_origin && !matches!(req.method, Method::GET | Method::HEAD)) {
                            tainted = true;
                            if origin_url.as_ref().is_some_and(|o| !cors::same_origin(o, &url)) {
                                req.origin = Some("null".into());
                            }
                        }
                    }
                    // Referrer Policy: the next hop's referrer is the one this
                    // hop sent, under the redirect's policy if it names one.
                    referrer.redirect(&url, &head.headers);
                    req.referrer_policy = referrer.policy;
                    req.url = target;
                    redirect_response = Some(head);
                    continue;
                }
                }
            }

            let kind = if manual_opaque_redirect {
                ResponseKind::OpaqueRedirect
            } else if cors_cross {
                let origin = req.origin.as_deref().unwrap_or("null");
                if let Err(err) = cors::cors_check(&resp_headers, origin, req.credentials) {
                    if cors::needs_preflight(&req) {
                        self.preflight.borrow_mut().clear(&req, origin);
                    }
                    return Err(NetError::Cors(err));
                }
                ResponseKind::Cors
            } else if req.mode == RequestMode::NoCors && !basic_tainting {
                ResponseKind::Opaque
            } else {
                ResponseKind::Basic
            };
            let encoding = content_encoding(&resp_headers);
            // RFC 9842: Clear-Site-Data drops dictionaries; a same-origin or CORS
            // 200 to a GET without a range, from a potentially trustworthy URL,
            // with Use-As-Dictionary registers its whole decoded body as one.
            let clear = crate::dictionary::clear_site_data(&resp_headers);
            // Never for a speculation-rules prefetch (as for cookies and storage below): a page that merely lists a
            // victim's URL in a prefetch rule must not make the victim's response wipe the victim's cache.
            let speculative = req.cross_site_prefetch || req.headers.contains_key(SEC_PURPOSE);
            if (clear.cache || clear.cookies) && !speculative && self.shared.has_dictionaries.load(Ordering::Acquire) {
                let mut dicts = self.shared.dictionaries.lock().unwrap();
                dicts.clear_origin(&url);
                self.shared.has_dictionaries.store(!dicts.is_empty(), Ordering::Release);
            }
            // Clear-Site-Data "cache": the origin's responses in the HTTP cache (of this partition) go too.
            if clear.cache && !speculative {
                self.shared.cache.lock().unwrap().clear_origin_in_partition(&url, partition.as_deref());
                let mut bf_clears = self.shared.bfcache_clears.lock().unwrap();
                if bf_clears.len() >= 64 {
                    bf_clears.remove(0);
                }
                bf_clears.push((url.origin().ascii_serialization(), req.top_level_site.clone(), Instant::now()));
            }
            // Clear-Site-Data "cookies" and "storage" (https://w3c.github.io/webappsec-clear-site-data/): only for a
            // response from a potentially trustworthy URL, and only to a request that carries credentials, as the
            // cookies it stored are (a credential-less or tainted request cannot make the user agent forget what
            // the origin has under credentials; a cookie-blocked third party has no access to them either).
            // The jar was written with this response's own Set-Cookie headers just above, so a cookie set by the
            // same response goes too, whatever the header order.
            // Never for a speculation-rules prefetch (any `Sec-Purpose`, same-site or not, on any hop): nobody
            // navigated to it, so a page that merely lists a victim's URL in a prefetch rule could otherwise make
            // the victim's response wipe the victim's cookies and storage (`/logout` style endpoints).
            // A cross-site request (a third-party subresource or frame) is in a partition of its own in Chrome and
            // clears only that partition's data, never the origin's unpartitioned data (WPT
            // clear-site-data/no-cors-fetch-window): so it removes the cookies partitioned under its top-level
            // site, and no storage at all (web storage here is not partitioned, so there is nothing of the
            // partition to clear without taking the first party's).
            if (clear.cookies || clear.storage || clear.execution_contexts)
                && !req.cross_site_prefetch
                && !req.headers.contains_key(SEC_PURPOSE)
                && crate::cookies::is_trustworthy(&url)
                && includes_credentials(req.hop_credentials(basic_tainting), basic_tainting)
                && !cookies_blocked(&req, &url)
            {
                // Chrome (observed with a same-site sibling subdomain and with a cross-site iframe, both of a top-level
                // page whose own origin they request): the partition cleared is (response origin, the request's
                // top-level site); the initiator's origin and the cross-site-ancestor bit are not part of it. So a
                // request is "cross-site" here when its top-level site is not the response's site; a same-site
                // cross-origin initiator, or a cross-site frame inside the response site's own page, is first party.
                let cross_site = req.destination != Destination::Document
                    && req.top_level_site.as_deref().is_some_and(|top| !crate::cookies::partition_key_matches(&url, top));
                if clear.cookies {
                    let partition = request_cookie_partition(&req, &url).map(Cow::into_owned);
                    let only = cross_site.then_some(partition.as_deref().unwrap_or(""));
                    jar_of(&req, &self.cookies).lock().unwrap().delete_for_host(&url, only);
                    if !cross_site && req.defaults.ephemeral_cookies.is_none() {
                        let sink = self.shared.clear_cookies.lock().unwrap().clone();
                        if let Some(sink) = sink {
                            sink(&url.origin().ascii_serialization());
                        }
                    }
                }
                // (A credentialless context keeps its cookies in an ephemeral jar and its storage in partitions
                // this sink cannot name: it clears neither the persistent context's origin storage.)
                // Device Bound Session Credentials end with the data they protect, under the same conditions
                // as the origin's own (not a third-party partition's, not a credentialless context's).
                if !cross_site && req.defaults.ephemeral_cookies.is_none() && self.shared.dbsc_active.load(Ordering::Relaxed) {
                    self.dbsc_end_sessions(&url, clear.cookies, clear.storage);
                }
                if clear.storage && req.defaults.ephemeral_cookies.is_none() {
                    let origin = url.origin().ascii_serialization();
                    if !cross_site {
                        let sink = self.shared.clear_storage.lock().unwrap().clone();
                        if let Some(sink) = sink {
                            sink(&origin);
                        }
                    } else if let Some(top) = req.top_level_site.as_deref() {
                        let sink = self.shared.clear_storage_partition.lock().unwrap().clone();
                        if let Some(sink) = sink {
                            sink(&format!("{origin}^{top}"));
                        }
                    }
                }
                if clear.execution_contexts && req.defaults.ephemeral_cookies.is_none() {
                    let sink = self.shared.clear_execution_contexts.lock().unwrap().clone();
                    if let Some(sink) = sink {
                        sink(&url.origin().ascii_serialization());
                    }
                }
            }
            if clear.prefetch_cache {
                let mut clears = self.shared.prefetch_clears.lock().unwrap();
                if clears.len() >= 64 {
                    clears.remove(0);
                }
                clears.push((url.origin().ascii_serialization(), Instant::now()));
            }
            let registration = (!matches!(kind, ResponseKind::Opaque | ResponseKind::OpaqueRedirect)
                && status == StatusCode::OK
                && method == Method::GET
                && !req.headers.contains_key(header::RANGE)
                && crate::cookies::is_trustworthy(&url))
            .then(|| crate::dictionary::parse_use_as_dictionary(&resp_headers, &url))
            .flatten()
            .and_then(|reg| {
                crate::dictionary::usable_until(&resp_headers, request_time, response_time).map(|until| (reg, until))
            });
            if let (Some(request), Some(interceptor)) = (pause_response.take(), interceptor.as_ref()) {
                let body = read_whole_body(resp, encoding.as_deref(), offered.as_ref(), max_body).await?;
                drop(permit);
                // The network's response registers, whatever the interceptor answers.
                if let Some((reg, until)) = registration.filter(|_| body.len() <= crate::dictionary::MAX_BYTES) {
                    let top = req.top_level_site.clone();
                    let mut dicts = self.shared.dictionaries.lock().unwrap();
                    dicts.register(top, &url, reg, body.to_vec(), until);
                    self.shared.has_dictionaries.store(!dicts.is_empty(), Ordering::Release);
                }
                let (tx, rx) = oneshot::channel();
                let paused = PausedResponse {
                    id,
                    request,
                    status: status.as_u16(),
                    headers: resp_headers.clone(),
                    body: body.clone(),
                };
                interceptor.response(paused, tx);
                let net_status = status;
                let (status, resp_headers, body) = match rx.await {
                    Ok(ResponseDecision::Continue) => (status, resp_headers, body),
                    Ok(ResponseDecision::Fulfill { status, headers, body }) => (
                        StatusCode::from_u16(status).map_err(|_| NetError::Other("invalid status".into()))?,
                        headers,
                        body,
                    ),
                    Ok(ResponseDecision::Fail(reason)) => return Err(NetError::Blocked(cdp_reason(&reason))),
                    Err(_) => return Err(NetError::Other("response interception dropped".into())),
                };
                crate::timing::note_timing_allow(&url, &resp_headers, timing_origin.as_deref());
                let mut head = self.head(&url, status, resp_headers, kind, redirects > 0).over(protocol);
                if let Some(reason) = reason.filter(|_| head.status == net_status) {
                    head.status_text = reason;
                }
                return self.deliver_body(id, &req, sink, head, body);
            }
            // Signed HTTP Exchange (`application/signed-exchange`): read outer body,
            // cache it if storable, verify/unpack, or fallback redirect on failure.
            if matches!(req.destination, Destination::Document | Destination::Iframe | Destination::Prefetch)
                && status == StatusCode::OK
                && crate::sxg::classify_content_type(&resp_headers).is_some()
            {
                let outer_body = read_whole_body(resp, encoding.as_deref(), offered.as_ref(), max_body).await?;
                drop(permit);
                // Store the outer SXG response in the HTTP cache if storable (e.g. for
                // `<link rel="prefetch">` followed by navigation).
                if !clear.cache {
                    if let Some(sent_hdrs) = sent.as_ref() {
                        let mut cache = self.shared.cache.lock().unwrap();
                        if cache.storable(status, &resp_headers, sent_hdrs, cache_mode)
                            && outer_body.len() <= cache.max_entry_bytes()
                        {
                            let enc_len = outer_body.len() as u64;
                            cache.insert(
                                partition.as_deref(),
                                &url,
                                sent_hdrs,
                                credentialed,
                                status,
                                &resp_headers,
                                outer_body.clone(),
                                request_time,
                                response_time,
                                protocol,
                                enc_len,
                            );
                        }
                    }
                }
                let nel_ref = if self.shared.nel.is_active() {
                    referrer.header(&url).and_then(|s| Url::parse(&s).ok())
                } else {
                    None
                };
                let sxg_res = self
                    .process_sxg(&url, &headers, &resp_headers, &outer_body, partition.as_deref())
                    .await;
                match sxg_res {
                    SxgOutcome::Valid { mut inner_url, status: inner_status, headers: inner_headers, body: inner_body, encoded_len, cert_url } => {
                        self.shared.nel.record_sxg(
                            &url,
                            &method,
                            nel_ref.as_ref(),
                            request_start,
                            status.as_u16(),
                            protocol,
                            "sxg.ok",
                            &url,
                            Some(&inner_url),
                            cert_url,
                            true,
                        );
                        if req.destination == Destination::Prefetch {
                            let head = self.head(&url, status, resp_headers, kind, redirects > 0).over(protocol);
                            return self.deliver_body(id, &req, sink, head, Bytes::new());
                        }
                        if inner_url.fragment().is_none() {
                            inner_url.set_fragment(url.fragment());
                        }
                        deliver(
                            sink,
                            ResponseEvent::Redirect {
                                from: url.clone(),
                                to: inner_url.clone(),
                                status: StatusCode::SEE_OTHER,
                                headers: resp_headers,
                            },
                        );
                        let head = self
                            .head(&inner_url, inner_status, inner_headers, ResponseKind::Basic, true)
                            .over(protocol);
                        return self.deliver_sxg_body(id, &req, sink, head, inner_body, encoded_len);
                    }
                    SxgOutcome::Fallback { mut fallback_url, error, cert_url } => {
                        self.shared.nel.record_sxg(
                            &url,
                            &method,
                            nel_ref.as_ref(),
                            request_start,
                            status.as_u16(),
                            protocol,
                            error.nel_type(),
                            &url,
                            Some(&fallback_url),
                            cert_url,
                            false,
                        );
                        if req.destination == Destination::Prefetch {
                            return Err(NetError::Other("net::ERR_INVALID_SIGNED_EXCHANGE".into()));
                        }
                        if fallback_url.fragment().is_none() {
                            fallback_url.set_fragment(url.fragment());
                        }
                        redirects += 1;
                        if redirects > self.shared.config.max_redirects {
                            return Err(NetError::TooManyRedirects);
                        }
                        let outer_head = self
                            .head(&url, status, resp_headers.clone(), ResponseKind::Basic, redirects > 1)
                            .over(protocol);
                        deliver(
                            sink,
                            ResponseEvent::Redirect {
                                from: url.clone(),
                                to: fallback_url.clone(),
                                status: StatusCode::SEE_OTHER,
                                headers: resp_headers,
                            },
                        );
                        referrer.redirect(&url, &outer_head.headers);
                        req.referrer_policy = referrer.policy;
                        req.url = fallback_url;
                        redirect_response = Some(outer_head);
                        continue;
                    }
                    SxgOutcome::Error { error, cert_url } => {
                        self.shared.nel.record_sxg(
                            &url,
                            &method,
                            nel_ref.as_ref(),
                            request_start,
                            status.as_u16(),
                            protocol,
                            error.nel_type(),
                            &url,
                            None,
                            cert_url,
                            false,
                        );
                        return Err(NetError::Other("net::ERR_INVALID_SIGNED_EXCHANGE".into()));
                    }
                }
            }
            if status == StatusCode::PARTIAL_CONTENT {
                if let Some((prefix, from)) = completing_partial.take() {
                    if crate::cache::parse_content_range(&resp_headers).is_some_and(|p| p.start == from) {
                        let tail = read_whole_body(resp, encoding.as_deref(), offered.as_ref(), max_body).await?;
                        drop(permit);
                        let mut full = Vec::with_capacity(prefix.body.len() + tail.len());
                        full.extend_from_slice(&prefix.body);
                        full.extend_from_slice(&tail);
                        let full_body = Bytes::from(full);
                        let mut merged_headers = prefix.headers.clone();
                        for (k, v) in &resp_headers {
                            if !matches!(k, &header::CONTENT_RANGE | &header::CONTENT_LENGTH) {
                                merged_headers.insert(k.clone(), v.clone());
                            }
                        }
                        merged_headers.remove(header::CONTENT_RANGE);
                        if let Ok(cl) = HeaderValue::from_str(&full_body.len().to_string()) {
                            merged_headers.insert(header::CONTENT_LENGTH, cl);
                        }
                        if let Some(sent_hdrs) = sent.as_ref() {
                            let mut cache = self.shared.cache.lock().unwrap();
                            if cache.storable(StatusCode::OK, &merged_headers, sent_hdrs, cache_mode) {
                                cache.insert(
                                    partition.as_deref(),
                                    &url,
                                    sent_hdrs,
                                    credentialed,
                                    StatusCode::OK,
                                    &merged_headers,
                                    full_body.clone(),
                                    request_time,
                                    response_time,
                                    protocol,
                                    prefix.encoded_len + tail.len() as u64,
                                );
                            }
                        }
                        let combined = crate::cache::Cached {
                            id: prefix.id,
                            status: StatusCode::OK,
                            headers: merged_headers,
                            body: full_body,
                            protocol,
                            encoded_len: prefix.encoded_len + tail.len() as u64,
                            mime_info: None,
                        };
                        crate::timing::note_timing_allow(&url, &combined.headers, timing_origin.as_deref());
                        let hop = Hop { cors_cross, same_origin: basic_tainting, redirected: redirects > 0 };
                        return self.serve_cached(id, &req, sink, &url, combined, hop, false, tail.len() as u64);
                    }
                }
            }
            // Before the head takes the headers: the coding borrows them.
            let decoder = Decoder::for_encoding(encoding.as_deref(), offered.as_ref());
            let mut dictionary_body: Option<Vec<u8>> = registration.as_ref().map(|_| Vec::new());
            let (store, mut max_entry) = if clear.cache && !speculative {
                (None, 0)
            } else {
                let cache = self.shared.cache.lock().unwrap();
                let store = sent.as_ref().is_some_and(|s| cache.storable_request(&method, &url, status, &resp_headers, s, cache_mode));
                (store.then(|| resp_headers.clone()), if store { cache.max_entry_bytes() } else { 0 })
            };
            let shared_store = if clear.cache && !speculative {
                None
            } else {
                shared_assets.filter(|s| {
                    sent.as_ref().is_some_and(|sent| s.with(|c| c.storable(status, &resp_headers, sent, cache_mode)))
                })
            };
            if let Some(s) = shared_store {
                max_entry = max_entry.max(s.with(|c| c.max_entry_bytes()));
            }
            let shared_response = shared_store.map(|_| resp_headers.clone());
            let mut stored: Option<Vec<Bytes>> = (store.is_some() || shared_store.is_some()).then(Vec::new);
            crate::timing::note_timing_allow(&url, &resp_headers, timing_origin.as_deref());
            let mut head = self.head(&url, status, resp_headers, kind, redirects > 0).over(protocol);
            if let Some(reason) = reason {
                head.status_text = reason;
            }
            let observed = self.shared.observed();
            if observed {
                self.shared.emit(NetEvent::ResponseReceived {
                    id,
                    head: Box::new(head.clone()),
                    destination: req.destination,
                    frame_id: req.frame_id.clone(),
                    loader_id: req.loader_id.clone(),
                    timestamp: self.shared.now(),
                });
            }
            // Opaque Response Blocking: an opaque response to a script, style sheet, image,
            // media element or no-cors fetch is held back until its first bytes decide.
            let mut orb = match orb_begin(&self.shared.orb_media, &req, &head)? {
                OrbBegin::Sniff(gate) => {
                    let neuter = orb_neuters(&req);
                    let url = head.url.as_str().to_owned();
                    // A `fetch()`'s head goes out now (its body is opaque to script), the others wait.
                    let head = if neuter {
                        deliver(sink, ResponseEvent::Response(head));
                        None
                    } else {
                        Some(head)
                    };
                    Some(OrbGate { gate: Some(gate), media: self.shared.orb_media.clone(), url, head, held: Vec::new(), len: 0, neuter, empty: false })
                }
                OrbBegin::Empty => {
                    deliver(sink, ResponseEvent::Response(head));
                    Some(OrbGate { gate: None, media: self.shared.orb_media.clone(), url: String::new(), head: None, held: Vec::new(), len: 0, neuter: true, empty: true })
                }
                OrbBegin::Pass => {
                    deliver(sink, ResponseEvent::Response(head));
                    None
                }
            };

            // Body.
            let mut body = resp.into_body();
            let (mut encoded, mut decoded) = (0u64, 0u64);
            let mut decoder = Some(decoder);
            let is_h2 = protocol == Version::HTTP_2;
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| {
                    if is_eof_error(Some(&e)) {
                        NetError::Incomplete { encoded, decoded, message: e.to_string() }
                    } else {
                        NetError::Other(e.to_string())
                    }
                })?;
                let Ok(data) = frame.into_data() else { continue };
                encoded += data.len() as u64;
                let dec_ref = decoder.as_mut().unwrap();
                let out = if !dec_ref.is_compressed() {
                    if is_h2 {
                        data
                    } else {
                        let out = Bytes::copy_from_slice(&data);
                        drop(data);
                        out
                    }
                } else if data.len() >= 4096 {
                    // Offload CPU-bound decompression of large chunks to the shared worker pool
                    // so concurrent compressed responses decode in parallel across cores.
                    let mut dec = decoder.take().unwrap();
                    let (tx, rx) = oneshot::channel();
                    let sent = decode_pool().tx.try_send(Box::new(move || {
                        let res = dec.push(&data);
                        drop(data);
                        let _ = tx.send((dec, res));
                    }));
                    match sent {
                        Ok(()) => {
                            let (dec, res) = rx.await.map_err(|_| NetError::Other("decode worker dropped".into()))?;
                            decoder = Some(dec);
                            res?
                        }
                        Err(std::sync::mpsc::TrySendError::Full(job)) => {
                            job();
                            let (dec, res) = rx.await.map_err(|_| NetError::Other("decode worker dropped".into()))?;
                            decoder = Some(dec);
                            res?
                        }
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                            return Err(NetError::Other("decode worker pool closed".into()));
                        }
                    }
                } else {
                    let out = dec_ref.push(&data)?;
                    drop(data);
                    out
                };
                if !out.is_empty() {
                    decoded += out.len() as u64;
                    if decoded as usize > max_body {
                        return Err(NetError::TooLarge);
                    }
                    if observed {
                        self.shared.emit(NetEvent::DataReceived {
                            id,
                            data: out.clone(),
                            timestamp: self.shared.now(),
                        });
                    }
                    if decoded as usize > max_entry {
                        stored = None;
                    }
                    if let Some(s) = stored.as_mut() {
                        s.push(out.clone());
                    }
                    if let Some(d) = dictionary_body.as_mut() {
                        d.extend_from_slice(&out);
                        if d.len() > crate::dictionary::MAX_BYTES {
                            dictionary_body = None;
                        }
                    }
                    orb_data(&mut orb, sink, out)?;
                }
            }
            let tail = Bytes::from(decoder.take().unwrap().finish()?);
            if !tail.is_empty() {
                decoded += tail.len() as u64;
                if decoded as usize > max_body {
                    return Err(NetError::TooLarge);
                }
                if observed {
                    self.shared.emit(NetEvent::DataReceived { id, data: tail.clone(), timestamp: self.shared.now() });
                }
                if decoded as usize > max_entry {
                    stored = None;
                }
                if let Some(s) = stored.as_mut() {
                    s.push(tail.clone());
                }
                if let Some(d) = dictionary_body.as_mut() {
                    d.extend_from_slice(&tail);
                    if d.len() > crate::dictionary::MAX_BYTES {
                        dictionary_body = None;
                    }
                }
                orb_data(&mut orb, sink, tail)?;
            }
            // The end of the body ends any wait.
            orb_end(&mut orb, sink)?;
            drop(permit);
            if let (Some((reg, until)), Some(body)) = (registration, dictionary_body) {
                let top = req.top_level_site.clone();
                let mut dicts = self.shared.dictionaries.lock().unwrap();
                dicts.register(top, &url, reg, body, until);
                self.shared.has_dictionaries.store(!dicts.is_empty(), Ordering::Release);
            }
            if let (Some(chunks), Some(sent)) = (stored, sent.as_ref()) {
                let body =
                    if chunks.len() == 1 { chunks.into_iter().next().unwrap() } else { Bytes::from(chunks.concat()) };
                if let Some(response) = store {
                    let mut cache = self.shared.cache.lock().unwrap();
                    cache.insert(partition.as_deref(), &url, sent, credentialed, status, &response, body.clone(), request_time, response_time, protocol, encoded);
                }
                if let (Some(s), Some(response)) = (shared_store, shared_response) {
                    s.with(|c| c.insert(None, &url, sent, credentialed, status, &response, body, request_time, response_time, protocol, encoded));
                }
            }
            if observed {
                self.shared.emit(NetEvent::LoadingFinished { id, encoded_len: encoded, timestamp: self.shared.now() });
            }
            // A blocked `fetch()` (its body dropped) reports no size: Resource Timing would otherwise
            // show the size of the other site's response when it sends `Timing-Allow-Origin`, which
            // is a length oracle on a response ORB exists to hide (Chrome reports 0, 0, 0).
            let blocked = orb.as_ref().is_some_and(|g| g.empty);
            let (encoded, decoded) = if blocked { (0, 0) } else { (encoded, decoded) };
            deliver(sink, ResponseEvent::Finished { encoded_len: encoded, decoded_len: decoded });
            return Ok(());
        }
    }

    /// RFC 9111 §4.4: a non-error response to an unsafe method invalidates the
    /// target URI, and same-origin Location / Content-Location targets.
    fn invalidate_after_unsafe(&self, partition: Option<&str>, url: &Url, headers: &HeaderMap) {
        let mut targets = vec![url.clone()];
        for name in [header::LOCATION, header::CONTENT_LOCATION] {
            if let Some(target) = headers.get(name).and_then(|v| v.to_str().ok()).and_then(|v| url.join(v).ok()) {
                if cors::same_origin(url, &target) {
                    targets.push(target);
                }
            }
        }
        let mut cache = self.shared.cache.lock().unwrap();
        for target in &targets {
            cache.invalidate(partition, target);
        }
        drop(cache);
        if let Some(s) = &self.shared.config.shared_asset_cache {
            s.with(|c| targets.iter().for_each(|t| c.invalidate(None, t)));
        }
    }

    /// Starts a background revalidation of the stored response `cached` to a
    /// request of `url` sent with `sent` (`stale-while-revalidate`): a
    /// conditional request when it has validators, whose answer updates or
    /// replaces the entry. Nobody waits for it and observers do not see it.
    fn revalidate_in_background(
        &self,
        req: &Request,
        url: &Url,
        sent: &HeaderMap,
        cached: &crate::cache::Cached,
        partition: Option<&str>,
        credentialed: bool,
        cookies: bool,
    ) {
        let Some(io) = self.me.upgrade() else { return };
        let key = url.as_str().split('#').next().unwrap_or_default().to_owned();
        if !self.background_revalidations.borrow_mut().insert(key.clone()) {
            return;
        }
        let mut conditional = sent.clone();
        for (name, value) in cached.validators() {
            conditional.insert(name, value);
        }
        let (req, url, sent, cached_id) = (req.clone(), url.clone(), sent.clone(), cached.id);
        let partition = partition.map(str::to_owned);
        tokio::task::spawn_local(async move {
            let revalidation = async {
                let request_time = wall_time();
                let Ok(_permit) = io.origin_semaphore(&url).acquire_owned().await else { return };
                let Ok(mut resp) = io.send(Method::GET, &url, conditional, &req.header_case, None).await else { return };
                let status = resp.status();
                let protocol = resp.version();
                let resp_headers = own_headers(std::mem::take(resp.headers_mut()));
                io.store_cookies(&req, &url, &resp_headers, cookies);
                let response_time = wall_time();
                if status == StatusCode::NOT_MODIFIED {
                    drop(resp);
                    let mut cache = io.shared.cache.lock().unwrap();
                    cache.update_from_304(&url, cached_id, &resp_headers, request_time, response_time, credentialed);
                    return;
                }
                let max_entry = {
                    let cache = io.shared.cache.lock().unwrap();
                    cache.storable(status, &resp_headers, &sent, CacheMode::Default).then(|| cache.max_entry_bytes())
                };
                let Some(max_entry) = max_entry else { return };
                let encoding = content_encoding(&resp_headers).map(Cow::into_owned);
                // It went with the original request's headers: a `dcb`/`dcz` answer
                // decodes with the dictionary they offered.
                let offered = sent
                    .get(crate::dictionary::AVAILABLE_DICTIONARY)
                    .and_then(|v| io.shared.dictionaries.lock().unwrap().by_header(v));
                let Ok(body) = read_whole_body(resp, encoding.as_deref(), offered.as_ref(), max_entry).await else { return };
                let mut cache = io.shared.cache.lock().unwrap();
                // (Its wire size is not tracked here: the decoded one stands for it.)
                let encoded_len = body.len() as u64;
                cache.insert(
                    partition.as_deref(),
                    &url,
                    &sent,
                    credentialed,
                    status,
                    &resp_headers,
                    body,
                    request_time,
                    response_time,
                    protocol,
                    encoded_len,
                );
            };
            revalidation.await;
            io.background_revalidations.borrow_mut().remove(&key);
        });
    }

    /// Delivers a stored response: a fresh hit (`from_cache`, no network) or one
    /// just revalidated with a 304. CORS and response tainting are re-applied to
    /// the stored headers exactly as for a network response.
    #[allow(clippy::too_many_arguments)]
    fn serve_cached(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        url: &Url,
        cached: crate::cache::Cached,
        hop: Hop,
        from_cache: bool,
        encoded_len: u64,
    ) -> Result<(), NetError> {
        corp_check(req, url, &cached.headers)?;
        let kind = if hop.cors_cross {
            cors::cors_check(&cached.headers, req.origin.as_deref().unwrap_or("null"), req.credentials)
                .map_err(NetError::Cors)?;
            ResponseKind::Cors
        } else if req.mode == RequestMode::NoCors && !hop.same_origin {
            ResponseKind::Opaque
        } else {
            ResponseKind::Basic
        };
        let body = cached.body;
        if body.len() > req.max_body.unwrap_or(self.shared.config.max_body) {
            return Err(NetError::TooLarge);
        }
        crate::timing::served_locally();
        // Resource Timing reports the size the body had on the wire when it was stored.
        let stored = cached.encoded_len;
        crate::timing::note(|t| t.stored_encoded_len = Some(stored));
        let head = match cached.mime_info {
            Some(info) => ResponseHead {
                url: url.clone(),
                status: cached.status,
                status_text: if cached.protocol == Version::HTTP_2 {
                    String::new()
                } else {
                    cached.status.canonical_reason().unwrap_or("").to_owned()
                },
                headers: cached.headers,
                mime: info.0.clone(),
                charset: info.1.clone(),
                multipart_boundary: info.2.clone(),
                redirected: hop.redirected,
                from_cache,
                from_prefetch_cache: false,
                kind,
                remote_addr: None,
                protocol: Version::HTTP_11,
                timing: crate::timing::current(),
            }
            .over(cached.protocol),
            None => {
                let mut h = self.head(url, cached.status, cached.headers, kind, hop.redirected).over(cached.protocol);
                h.from_cache = from_cache;
                h
            }
        };
        // The stored response may come from a CORS or same-origin request: Opaque Response
        // Blocking judges it again for this no-cors one.
        let body = if orb_check_whole(&self.shared.orb_media, req, &head, &body)? { Bytes::new() } else { body };
        let observed = self.shared.observed();
        if observed {
            self.shared.emit(NetEvent::ResponseReceived {
                id,
                head: Box::new(head.clone()),
                destination: req.destination,
                frame_id: req.frame_id.clone(),
                loader_id: req.loader_id.clone(),
                timestamp: self.shared.now(),
            });
        }
        deliver(sink, ResponseEvent::Response(head));
        let decoded_len = body.len() as u64;
        if !body.is_empty() {
            if observed {
                self.shared.emit(NetEvent::DataReceived { id, data: body.clone(), timestamp: self.shared.now() });
            }
            deliver(sink, ResponseEvent::Data(body));
        }
        if observed {
            self.shared.emit(NetEvent::LoadingFinished { id, encoded_len, timestamp: self.shared.now() });
        }
        deliver(sink, ResponseEvent::Finished { encoded_len, decoded_len });
        Ok(())
    }

    fn head(
        &self,
        url: &Url,
        status: StatusCode,
        headers: HeaderMap,
        kind: ResponseKind,
        redirected: bool,
    ) -> ResponseHead {
        response_head(url, status, headers, kind, redirected)
    }

    fn finish_empty(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        head: ResponseHead,
    ) -> Result<(), NetError> {
        let observed = self.shared.observed();
        if observed {
            self.shared.emit(NetEvent::ResponseReceived {
                id,
                head: Box::new(head.clone()),
                destination: req.destination,
                frame_id: req.frame_id.clone(),
                loader_id: req.loader_id.clone(),
                timestamp: self.shared.now(),
            });
        }
        deliver(sink, ResponseEvent::Response(head));
        if observed {
            self.shared.emit(NetEvent::LoadingFinished { id, encoded_len: 0, timestamp: self.shared.now() });
        }
        deliver(sink, ResponseEvent::Finished { encoded_len: 0, decoded_len: 0 });
        Ok(())
    }

    fn deliver_body(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        head: ResponseHead,
        body: Bytes,
    ) -> Result<(), NetError> {
        self.shared.deliver_body(id, req, head, body, &mut |ev| deliver(sink, ev))
    }

    fn deliver_sxg_body(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        head: ResponseHead,
        body: Bytes,
        encoded_len: u64,
    ) -> Result<(), NetError> {
        let decoded_len = body.len() as u64;
        let observed = self.shared.observed();
        if observed {
            self.shared.emit(NetEvent::ResponseReceived {
                id,
                head: Box::new(head.clone()),
                destination: req.destination,
                frame_id: req.frame_id.clone(),
                loader_id: req.loader_id.clone(),
                timestamp: self.shared.now(),
            });
        }
        deliver(sink, ResponseEvent::Response(head));
        if !body.is_empty() {
            deliver(sink, ResponseEvent::Data(body));
        }
        if observed {
            self.shared.emit(NetEvent::LoadingFinished {
                id,
                encoded_len,
                timestamp: self.shared.now(),
            });
        }
        deliver(sink, ResponseEvent::Finished { encoded_len, decoded_len });
        Ok(())
    }

    /// Fetches a `https:` `application/cert-chain+cbor` URL with `Accept: application/cert-chain+cbor`,
    /// using the HTTP cache so prefetched SXG certs are reused on navigation.
    async fn fetch_sxg_cert(
        &self,
        cert_url: &Url,
        partition: Option<&str>,
    ) -> Result<Vec<u8>, crate::sxg::SxgErrorKind> {
        let mut cert_headers = HeaderMap::new();
        cert_headers.insert(header::ACCEPT, HeaderValue::from_static("application/cert-chain+cbor"));
        if let Ok(ua) = HeaderValue::from_str(&self.shared.config.user_agent) {
            cert_headers.insert(header::USER_AGENT, ua);
        }
        let request_time = wall_time();
        {
            let lookup = self.shared.cache.lock().unwrap().lookup(
                partition,
                cert_url,
                &cert_headers,
                false,
                CacheMode::Default,
                request_time,
            );
            if let crate::cache::Lookup::Hit(cached) = lookup {
                if cached.status == StatusCode::OK && crate::sxg::is_cert_chain_content_type(&cached.headers) {
                    return Ok(cached.body.to_vec());
                }
                return Err(crate::sxg::SxgErrorKind::CertFetchError);
            }
        }
        let _permit = self.origin_semaphore(cert_url).acquire_owned().await;
        let mut resp = self
            .send(Method::GET, cert_url, cert_headers.clone(), &[], None)
            .await
            .map_err(|_| crate::sxg::SxgErrorKind::CertFetchError)?;
        let status = resp.status();
        let protocol = resp.version();
        let resp_headers = own_headers(std::mem::take(resp.headers_mut()));
        let response_time = wall_time();
        if status != StatusCode::OK || !crate::sxg::is_cert_chain_content_type(&resp_headers) {
            return Err(crate::sxg::SxgErrorKind::CertFetchError);
        }
        let encoding = content_encoding(&resp_headers).map(Cow::into_owned);
        let body = read_whole_body(resp, encoding.as_deref(), None, self.shared.config.max_body)
            .await
            .map_err(|_| crate::sxg::SxgErrorKind::CertFetchError)?;
        {
            let mut cache = self.shared.cache.lock().unwrap();
            if cache.storable(status, &resp_headers, &cert_headers, CacheMode::Default)
                && body.len() <= cache.max_entry_bytes()
            {
                let enc_len = body.len() as u64;
                cache.insert(
                    partition,
                    cert_url,
                    &cert_headers,
                    false,
                    status,
                    &resp_headers,
                    body.clone(),
                    request_time,
                    response_time,
                    protocol,
                    enc_len,
                );
            }
        }
        Ok(body.to_vec())
    }

    /// Parses, fetches certificates for, and verifies a Signed HTTP Exchange response.
    async fn process_sxg(
        &self,
        outer_url: &Url,
        request_headers: &HeaderMap,
        outer_headers: &HeaderMap,
        outer_body: &[u8],
        partition: Option<&str>,
    ) -> SxgOutcome {
        let ct = crate::sxg::classify_content_type(outer_headers);
        let nosniff = crate::sxg::has_nosniff(outer_headers);
        let secure_origin = outer_url.scheme() == "https";

        if ct != Some(crate::sxg::SxgContentType::B3) || !nosniff || !secure_origin {
            return match crate::sxg::extract_fallback_url(outer_body) {
                Some(fallback_url) => SxgOutcome::Fallback {
                    fallback_url,
                    error: crate::sxg::SxgErrorKind::ParseError,
                    cert_url: Vec::new(),
                },
                None => SxgOutcome::Error {
                    error: crate::sxg::SxgErrorKind::ParseError,
                    cert_url: Vec::new(),
                },
            };
        }

        let env = match crate::sxg::parse_envelope(outer_body) {
            Ok(env) => env,
            Err((error, Some(fallback_url))) => {
                return SxgOutcome::Fallback { fallback_url, error, cert_url: Vec::new() };
            }
            Err((error, None)) => {
                return SxgOutcome::Error { error, cert_url: Vec::new() };
            }
        };

        let sig = match crate::sxg::parse_and_validate_signature(env.signature_header, &env.fallback_url) {
            Ok(sig) => sig,
            Err(error) => {
                return SxgOutcome::Fallback {
                    fallback_url: env.fallback_url,
                    error,
                    cert_url: Vec::new(),
                };
            }
        };

        let cert_urls = if sig.cert_url.scheme() == "https" {
            vec![sig.cert_url.as_str().to_owned()]
        } else {
            Vec::new()
        };

        let inner_hdrs = match crate::sxg::parse_and_validate_inner_headers(env.cbor_headers, request_headers) {
            Ok(h) => h,
            Err(error) => {
                return SxgOutcome::Fallback {
                    fallback_url: env.fallback_url,
                    error,
                    cert_url: cert_urls,
                };
            }
        };

        let cert_bytes = if sig.cert_url.scheme() == "data" {
            crate::sxg::decode_data_cert_url(&sig.cert_url)
        } else {
            self.fetch_sxg_cert(&sig.cert_url, partition).await
        };
        let cert_bytes = match cert_bytes {
            Ok(b) => b,
            Err(error) => {
                return SxgOutcome::Fallback {
                    fallback_url: env.fallback_url,
                    error,
                    cert_url: cert_urls,
                };
            }
        };

        if let Err(error) = crate::sxg::parse_and_verify_cert_chain(&cert_bytes, &sig.cert_sha256) {
            return SxgOutcome::Fallback {
                fallback_url: env.fallback_url,
                error,
                cert_url: cert_urls,
            };
        }

        let (decoded, encoded_len) = match crate::sxg::decode_mi_sha256_03(env.payload, &inner_hdrs.mi_digest) {
            Ok(v) => v,
            Err(error) => {
                return SxgOutcome::Fallback {
                    fallback_url: env.fallback_url,
                    error,
                    cert_url: cert_urls,
                };
            }
        };

        SxgOutcome::Valid {
            inner_url: env.fallback_url,
            status: inner_hdrs.status,
            headers: inner_hdrs.headers,
            body: Bytes::from(decoded),
            encoded_len,
            cert_url: cert_urls,
        }
    }

    /// Answers a request from a `static_files` root: 200 with the file,
    /// typed by extension, allowed for any origin so cross-origin scripts,
    /// fonts and `fetch` from other pages work like a permissive asset host.
    #[allow(clippy::too_many_arguments)]
    async fn serve_static(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        url: &Url,
        method: &Method,
        hit: crate::static_files::StaticHit,
        cors_cross: bool,
        same_origin: bool,
    ) -> Result<(), NetError> {
        crate::timing::served_locally();
        let document = req.destination == Destination::Document;
        let body = match self.shared.config.static_files.lookup(url, document) {
            Some(memory) if memory.file.path == hit.path => memory.file.body.clone(),
            _ => match tokio::fs::read(&hit.path).await {
                Ok(bytes) => Bytes::from(bytes),
                Err(e) => return Err(NetError::Other(format!("static file {}: {e}", hit.path.display()))),
            },
        };
        let mut headers = static_headers(crate::static_files::content_type(&hit.path), body.len(), hit.spa_fallback);
        if cors_cross && req.credentials == Credentials::Include {
            // `*` never satisfies a credentialed check: echo the requester.
            let origin = req.origin.clone().unwrap_or_else(|| "null".into());
            if let Ok(v) = HeaderValue::from_str(&origin) {
                headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
                headers.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
            }
        }
        let kind = if cors_cross {
            cors::cors_check(&headers, req.origin.as_deref().unwrap_or("null"), req.credentials)
                .map_err(NetError::Cors)?;
            ResponseKind::Cors
        } else if req.mode == RequestMode::NoCors && !same_origin {
            ResponseKind::Opaque
        } else {
            ResponseKind::Basic
        };
        let head = self.head(url, StatusCode::OK, headers, kind, false);
        let body = if *method == Method::HEAD { Bytes::new() } else { body };
        self.deliver_body(id, req, sink, head, body)
    }

    fn fulfill(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        status: u16,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<(), NetError> {
        self.shared.fulfill(id, req, status, headers, body, &mut |ev| deliver(sink, ev))
    }

    fn serve_data(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        _redirect: Option<ResponseHead>,
    ) -> Result<(), NetError> {
        let (mime, body) = match req.raw_data_url.as_deref() {
            Some(raw) => crate::data_url::parse_raw_str(raw),
            None => crate::data_url::parse(&req.url),
        }
        .ok_or(NetError::InvalidUrl)?;
        let mut headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&mime) {
            headers.insert(header::CONTENT_TYPE, v);
        }
        let head = self.head(&req.url, StatusCode::OK, headers, ResponseKind::Basic, false);
        // A HEAD response has no body, as for any other scheme.
        let body = if req.method == Method::HEAD { Bytes::new() } else { body };
        self.deliver_body(id, req, sink, head, body)
    }

    /// `file:` from the local filesystem, as Chrome serves it: a 200 typed
    /// by the file's extension. Like Chrome, web pages cannot reach local
    /// files (a request made for an `http(s)` document is denied), `fetch`,
    /// XHR, EventSource and WebSocket do not support the scheme, and module
    /// scripts (CORS mode, opaque `null` origin) are refused. A missing file
    /// or a directory is `net::ERR_FILE_NOT_FOUND`.
    async fn serve_file(&self, id: RequestId, req: &Request, sink: &SharedSink) -> Result<(), NetError> {
        let web_requester = req
            .origin
            .as_deref()
            .and_then(|o| Url::parse(o).ok())
            .or_else(|| req.referrer.clone())
            .is_some_and(|u| matches!(u.scheme(), "http" | "https"));
        if web_requester {
            return Err(NetError::Blocked("net::ERR_ACCESS_DENIED".into()));
        }
        if matches!(
            req.destination,
            Destination::Fetch | Destination::Xhr | Destination::EventSource | Destination::WebSocket
        ) {
            return Err(NetError::UnsupportedScheme("file".into()));
        }
        if req.mode == RequestMode::Cors
            && matches!(req.destination, Destination::Script | Destination::Style | Destination::Json | Destination::Text)
        {
            return Err(NetError::Cors("Cross origin requests are not supported for the file: scheme".into()));
        }
        if req.method != Method::GET && req.method != Method::HEAD {
            return Err(NetError::Other("file: URLs can only be fetched with GET".into()));
        }
        let not_found = || NetError::Blocked("net::ERR_FILE_NOT_FOUND".into());
        let path = req.url.to_file_path().map_err(|_| not_found())?;
        let meta = tokio::fs::metadata(&path).await.map_err(|_| not_found())?;
        if !meta.is_file() {
            return Err(not_found());
        }
        let max_body = req.max_body.unwrap_or(self.shared.config.max_body);
        if meta.len() > max_body as u64 {
            return Err(NetError::TooLarge);
        }
        let body = if req.method == Method::HEAD {
            Bytes::new()
        } else {
            Bytes::from(tokio::fs::read(&path).await.map_err(|_| not_found())?)
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(crate::static_files::content_type(&path)));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
        let head = self.head(&req.url, StatusCode::OK, headers, ResponseKind::Basic, false);
        self.deliver_body(id, req, sink, head, body)
    }

    /// Fetch "scheme fetch" for `blob:`: the object the caller resolved from
    /// its blob URL store, whole (200) or the single byte range a `Range`
    /// header names (206 with `Content-Range`). Any other method, a revoked or
    /// unknown URL, an unparsable or unsatisfiable range is a network error.
    fn serve_blob(&self, id: RequestId, req: &Request, sink: &SharedSink) -> Result<(), NetError> {
        if req.method != Method::GET {
            return Err(NetError::Other("blob: URLs can only be fetched with GET".into()));
        }
        let blob = req.blob.as_ref().ok_or_else(|| NetError::Other("unknown or revoked blob: URL".into()))?;
        let len = blob.bytes.len() as u64;
        let mut headers = HeaderMap::new();
        let content_type = if crate::request::parse_mime_type(&blob.mime).is_some() {
            HeaderValue::from_str(&blob.mime).unwrap_or(HeaderValue::from_static(""))
        } else {
            HeaderValue::from_static("")
        };
        headers.insert(header::CONTENT_TYPE, content_type);
        let (status, body) = match req.headers.get(header::RANGE) {
            None => (StatusCode::OK, blob.bytes.clone()),
            Some(value) => {
                let range = crate::range::parse_single_range(value.as_bytes())
                    .ok_or_else(|| NetError::Other("invalid Range header for a blob: URL".into()))?;
                let (start, end) = crate::range::resolve_range(range, len)
                    .ok_or_else(|| NetError::Other("unsatisfiable Range for a blob: URL".into()))?;
                let content_range = format!("bytes {start}-{}/{len}", end - 1);
                headers.insert(header::CONTENT_RANGE, HeaderValue::from_str(&content_range).expect("digits"));
                (StatusCode::PARTIAL_CONTENT, blob.bytes.slice(start as usize..end as usize))
            }
        };
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        let head = self.head(&req.url, status, headers, ResponseKind::Basic, false);
        self.deliver_body(id, req, sink, head, body)
    }

    /// Serves a subresource matched by a `<script type="webbundle">` rule.
    fn serve_webbundle(
        &self,
        id: RequestId,
        req: &Request,
        sink: &SharedSink,
        same_origin: bool,
        res: Result<crate::web_bundle::BundleResponse, String>,
    ) -> Result<(), NetError> {
        let bundle_resp = res.map_err(NetError::Other)?;
        let is_uuid = matches!(req.url.scheme(), "uuid-in-package" | "urn");
        if !is_uuid {
            corp_check(req, &req.url, &bundle_resp.headers)?;
        }
        let kind = if is_uuid || same_origin {
            ResponseKind::Basic
        } else {
            match req.mode {
                RequestMode::SameOrigin => {
                    return Err(NetError::Cors("Cross-origin request in same-origin mode".into()));
                }
                RequestMode::Cors => {
                    let origin = req.origin.as_deref().unwrap_or("null");
                    cors::cors_check(&bundle_resp.headers, origin, req.credentials).map_err(NetError::Cors)?;
                    ResponseKind::Cors
                }
                RequestMode::NoCors | RequestMode::Navigate => ResponseKind::Opaque,
            }
        };
        let head = self.head(&req.url, bundle_resp.status, bundle_resp.headers, kind, false);
        self.deliver_body(id, req, sink, head, bundle_resp.body)
    }
}

/// A `Location` value as URL text: its bytes past ASCII percent-encoded one by one, as the
/// URL parser would encode them were they UTF-8, and as browsers keep invalid UTF-8 (`%FF`).
fn location_text(bytes: &[u8]) -> String {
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

/// The response's `Content-Encoding`, its header lines joined by commas
/// (borrowed when there is one line, as there nearly always is).
fn content_encoding(headers: &HeaderMap) -> Option<Cow<'_, str>> {
    let mut lines = headers.get_all(header::CONTENT_ENCODING).iter().filter_map(|v| v.to_str().ok());
    let first = lines.next()?;
    Some(lines.fold(Cow::Borrowed(first), |all, line| {
        let mut all = all.into_owned();
        all.push(',');
        all.push_str(line);
        Cow::Owned(all)
    }))
}

/// What of a hop a locally answered response (a cache hit, a static file)
/// is served under: its CORS mode, same-origin relation and redirect history.
#[derive(Clone, Copy)]
struct Hop {
    cors_cross: bool,
    same_origin: bool,
    redirected: bool,
}

/// Fetch's cross-origin resource policy check on one response, with HTML § 7.1.4's reports: a
/// response the report-only policy would block is reported (`disposition: "reporting"`, before the
/// enforced policy's report, as Chrome orders them) and let through; one the enforced policy
/// blocks is reported and fails the request.
pub fn corp_check(req: &Request, url: &Url, headers: &HeaderMap) -> Result<(), NetError> {
    let report = req.defaults.corp_report.as_ref();
    let violation = |report: &CorpReport, report_only, dip| CorpViolation {
        kind: "corp",
        blocked_url: report.first_url.as_ref().unwrap_or(&req.url).as_str().to_owned(),
        // The report body carries the Fetch request destination (HTML § 7.1.4), where a fetch(),
        // XHR or EventSource has the empty string; `Sec-Fetch-Dest`'s "empty" is only the header's word.
        destination: Some(match crate::referrer::fetch_dest(req.destination) {
            "empty" => "",
            destination => destination,
        }),
        report_only,
        dip,
    };
    let blocked_without_coep = cors::corp_blocks_under(req, url, headers, EmbedderPolicy::UnsafeNone);
    if !blocked_without_coep {
        if let Some(report) = report {
            if report.report_only != EmbedderPolicy::UnsafeNone
                && cors::corp_blocks_under(req, url, headers, report.report_only)
            {
                (report.sink)(violation(report, true, report.report_only_dip));
            }
            if let Some((_, dip_ro)) = report.secondary_dip {
                if dip_ro != EmbedderPolicy::UnsafeNone && cors::corp_blocks_under(req, url, headers, dip_ro) {
                    (report.sink)(violation(report, true, true));
                }
            }
        }
    }
    let primary_blocked = if req.defaults.embedder_policy == EmbedderPolicy::UnsafeNone {
        blocked_without_coep
    } else {
        cors::corp_blocks_under(req, url, headers, req.defaults.embedder_policy)
    };
    let secondary_blocked = report.and_then(|r| r.secondary_dip).is_some_and(|(dip_enforced, _)| {
        dip_enforced != EmbedderPolicy::UnsafeNone && cors::corp_blocks_under(req, url, headers, dip_enforced)
    });
    if primary_blocked || secondary_blocked {
        if !blocked_without_coep {
            if let Some(report) = report {
                if primary_blocked {
                    (report.sink)(violation(report, false, report.dip));
                }
                if secondary_blocked {
                    (report.sink)(violation(report, false, true));
                }
            }
        }
        return Err(corp_blocked());
    }
    Ok(())
}

/// The network error of a response `Cross-Origin-Resource-Policy` blocks
/// (Chromium's errorText; its blockedReason is not modelled).
fn corp_blocked() -> NetError {
    NetError::Blocked("net::ERR_BLOCKED_BY_RESPONSE".into())
}

/// Reads and decodes a whole response body (at most `max_body` bytes).
async fn read_whole_body(
    resp: http::Response<hyper::body::Incoming>,
    encoding: Option<&str>,
    dict: Option<&Arc<crate::dictionary::Dictionary>>,
    max_body: usize,
) -> Result<Bytes, NetError> {
    let mut decoder = Decoder::for_encoding(encoding, dict);
    let mut body = resp.into_body();
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| NetError::Other(e.to_string()))?;
        let Ok(data) = frame.into_data() else { continue };
        decoder.push_into(&data, &mut out)?;
        if out.len() > max_body {
            return Err(NetError::TooLarge);
        }
    }
    out.append(&mut decoder.finish()?);
    if out.len() > max_body {
        return Err(NetError::TooLarge);
    }
    Ok(Bytes::from(out))
}

/// Response headers of a static-file answer (`serve_static`, `report_local`).
fn static_headers(content_type: &'static str, len: usize, spa_fallback: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("*"));
    headers.insert(http::header::HeaderName::from_static("x-pyro-static"), HeaderValue::from_static("1"));
    if spa_fallback {
        headers.insert(
            http::header::HeaderName::from_static("x-pyro-spa-fallback"),
            HeaderValue::from_static("1"),
        );
    }
    headers
}

impl NetClient {
    /// The in-memory static file for `req`, when the embedder may answer it
    /// itself (`NetConfig::static_direct`): GET only, same rules as the I/O
    /// path. The embedder then calls `report_local` so observers see the
    /// request like any other. Interception and the HTTP cache are skipped.
    pub fn static_direct(&self, req: &Request) -> Option<crate::static_files::StaticMemoryHit> {
        let config = &self.inner.shared.config;
        if !config.static_direct || config.static_files.is_empty() || req.method != Method::GET {
            return None;
        }
        if self.inner.shared.offline.load(Ordering::Acquire) {
            return None;
        }
        config.static_files.lookup(&req.url, req.destination == Destination::Document)
    }

    /// Observe a request handled by a service worker without issuing another network fetch.
    pub fn observe_service_worker_response(
        &self,
        id: RequestId,
        request: &Request,
        mut sink: ResponseSink,
    ) -> ResponseSink {
        let shared = self.inner.shared.clone();
        if !shared.observed() {
            return sink;
        }
        let destination = request.destination;
        let frame_id = request.frame_id.clone();
        let loader_id = request.loader_id.clone();
        shared.emit(NetEvent::RequestWillBeSent {
            id,
            request: Box::new(RequestInfo {
                url: request.url.clone(),
                method: request.method.clone(),
                headers: request.headers.clone(),
                post_data: request.body.clone(),
                destination,
                frame_id: frame_id.clone(),
                loader_id: loader_id.clone(),
            }),
            redirect_response: None,
            timestamp: shared.now(),
            wall_time: wall_time(),
        });
        Box::new(move |event| {
            let timestamp = shared.now();
            match &event {
                ResponseEvent::Response(head) => shared.emit(NetEvent::ResponseReceived {
                    id,
                    head: Box::new(head.clone()),
                    destination,
                    frame_id: frame_id.clone(),
                    loader_id: loader_id.clone(),
                    timestamp,
                }),
                ResponseEvent::Data(data) => shared.emit(NetEvent::DataReceived { id, data: data.clone(), timestamp }),
                ResponseEvent::Finished { encoded_len, .. } => {
                    shared.emit(NetEvent::LoadingFinished { id, encoded_len: *encoded_len, timestamp })
                }
                ResponseEvent::Failed(error) => shared.emit(NetEvent::LoadingFailed {
                    id,
                    error: error.clone(),
                    canceled: matches!(error, NetError::Aborted),
                    destination,
                    timestamp,
                }),
                ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. } => {}
            }
            sink(event);
        })
    }

    /// Publishes the `NetEvent`s of the navigation `req` that a speculation-rules prefetch
    /// answered, as Chrome reports one: `RequestWillBeSent` with the headers the navigation
    /// would have sent (`req` is the navigation's own request, never sent), `ResponseReceived`
    /// of `head` marked `from_prefetch_cache`, the body (`body` is only called when someone
    /// observes) and `LoadingFinished` (`encoded_len` bytes on the wire). On the caller's thread,
    /// in order, all at once. Returns the request's identity for the caller's delivery frontier.
    pub fn report_prefetched(&self, req: &Request, mut head: ResponseHead, body: impl FnOnce() -> Bytes, encoded_len: u64) -> RequestId {
        let id = self.next_request_id();
        let shared = &self.inner.shared;
        if !shared.observed() {
            return id;
        }
        let origin_url = req.origin.as_deref().and_then(|o| Url::parse(o).ok());
        let site = hop_site(req, origin_url.as_ref());
        let headers = shared.build_headers(&self.inner.cookies, req, req.referrer.as_ref(), origin_url.as_ref(), false, site, true, req.origin_tainted, false);
        let now = shared.now();
        shared.emit(NetEvent::RequestWillBeSent {
            id,
            request: Box::new(RequestInfo {
                url: req.url.clone(),
                method: req.method.clone(),
                headers,
                post_data: None,
                destination: req.destination,
                frame_id: req.frame_id.clone(),
                loader_id: req.loader_id.clone(),
            }),
            redirect_response: None,
            timestamp: now,
            wall_time: wall_time(),
        });
        head.from_cache = false;
        head.from_prefetch_cache = true;
        shared.emit(NetEvent::ResponseReceived {
            id,
            head: Box::new(head),
            destination: req.destination,
            frame_id: req.frame_id.clone(),
            loader_id: req.loader_id.clone(),
            timestamp: now,
        });
        let body = body();
        if !body.is_empty() {
            shared.emit(NetEvent::DataReceived { id, data: body, timestamp: now });
        }
        shared.emit(NetEvent::LoadingFinished { id, encoded_len, timestamp: now });
        id
    }

    /// Publishes the `NetEvent`s of a request the embedder answered from a
    /// `static_direct` hit (on the caller's thread, in order, all at once)
    /// and returns the response head to build the resource from.
    pub fn report_local(&self, req: &Request, hit: &crate::static_files::StaticMemoryHit) -> ResponseHead {
        self.report_local_with_id(req, hit).1
    }

    /// Also returns the request identity so a same-thread loader can report
    /// observation and response-delivery boundaries without waiting for I/O.
    pub fn report_local_with_id(
        &self,
        req: &Request,
        hit: &crate::static_files::StaticMemoryHit,
    ) -> (RequestId, ResponseHead) {
        let shared = &self.inner.shared;
        let id = self.next_request_id();
        let body = &hit.file.body;
        let headers = static_headers(hit.file.content_type, body.len(), hit.spa_fallback);
        let (mime, charset) = parse_content_type(hit.file.content_type);
        let head = ResponseHead {
            url: req.url.clone(),
            status: StatusCode::OK,
            status_text: "OK".into(),
            headers,
            mime,
            charset,
            multipart_boundary: crate::request::parse_content_type_boundary(hit.file.content_type),
            redirected: false,
            from_cache: false,
            from_prefetch_cache: false,
            kind: ResponseKind::Basic,
            remote_addr: None,
            protocol: Version::HTTP_11,
            timing: Default::default(),
        };
        if !shared.observed() {
            return (id, head);
        }
        let info = RequestInfo {
            url: req.url.clone(),
            method: req.method.clone(),
            headers: req.headers.clone(),
            post_data: None,
            destination: req.destination,
            frame_id: req.frame_id.clone(),
            loader_id: req.loader_id.clone(),
        };
        let now = shared.now();
        shared.emit(NetEvent::RequestWillBeSent {
            id,
            request: Box::new(info),
            redirect_response: None,
            timestamp: now,
            wall_time: wall_time(),
        });
        shared.emit(NetEvent::ResponseReceived {
            id,
            head: Box::new(head.clone()),
            destination: req.destination,
            frame_id: req.frame_id.clone(),
            loader_id: req.loader_id.clone(),
            timestamp: now,
        });
        if !body.is_empty() {
            shared.emit(NetEvent::DataReceived { id, data: body.clone(), timestamp: now });
        }
        shared.emit(NetEvent::LoadingFinished { id, encoded_len: body.len() as u64, timestamp: now });
        (id, head)
    }
}

fn cdp_reason(r: &str) -> String {
    match r {
        "Aborted" => "net::ERR_ABORTED",
        "TimedOut" => "net::ERR_TIMED_OUT",
        "AccessDenied" => "net::ERR_ACCESS_DENIED",
        "ConnectionClosed" => "net::ERR_CONNECTION_CLOSED",
        "ConnectionReset" => "net::ERR_CONNECTION_RESET",
        "ConnectionRefused" => "net::ERR_CONNECTION_REFUSED",
        "ConnectionAborted" => "net::ERR_CONNECTION_ABORTED",
        "ConnectionFailed" => "net::ERR_CONNECTION_FAILED",
        "NameNotResolved" => "net::ERR_NAME_NOT_RESOLVED",
        "InternetDisconnected" => "net::ERR_INTERNET_DISCONNECTED",
        "AddressUnreachable" => "net::ERR_ADDRESS_UNREACHABLE",
        "BlockedByClient" => "net::ERR_BLOCKED_BY_CLIENT",
        "BlockedByResponse" => "net::ERR_BLOCKED_BY_RESPONSE",
        _ => "net::ERR_FAILED",
    }
    .to_owned()
}

#[cfg(test)]
pub(crate) fn bench_decoder_for(enc: &str) -> Decoder {
    Decoder::for_encoding(Some(enc), None)
}

#[cfg(test)]
pub(crate) fn bench_own_headers(h: HeaderMap) -> HeaderMap {
    own_headers(h)
}

#[cfg(test)]
impl NetClient {
    pub(crate) fn bench_build_headers(&self, req: &Request) -> HeaderMap {
        let origin_url = req.origin.as_deref().and_then(|o| Url::parse(o).ok());
        self.inner.shared.build_headers(
            &self.inner.cookies,
            req,
            req.referrer.as_ref(),
            origin_url.as_ref(),
            false,
            FetchSite::SameOrigin,
            true,
            false,
            false,
        )
    }
}

#[cfg(test)]
mod decoder_tests {
    use super::*;

    /// A network chunk leaves the decoder in an allocation of its own, so
    /// what keeps the output does not keep the connection's read buffer.
    #[test]
    fn decoded_output_does_not_share_the_chunk() {
        let read_buffer = Bytes::from(vec![7u8; 4096]);
        let chunk = read_buffer.slice(100..200);
        let out = Decoder::for_encoding(None, None).push(&chunk).unwrap();
        assert_eq!(out, chunk);
        assert!(!read_buffer.as_ptr_range().contains(&out.as_ptr()));

        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&[b'a'; 100_000]).unwrap();
        let encoded = gz.finish().unwrap();
        let mut decoder = Decoder::for_encoding(Some("gzip"), None);
        let mut decoded = Vec::new();
        for part in encoded.chunks(1000) {
            decoded.extend_from_slice(&decoder.push(part).unwrap());
        }
        decoded.extend_from_slice(&decoder.finish().unwrap());
        assert_eq!(decoded, vec![b'a'; 100_000]);
    }

    /// A response's header values leave the connection's read buffer too.
    #[test]
    fn kept_headers_do_not_share_the_read_buffer() {
        let read_buffer = Bytes::from(vec![b'a'; 4096]);
        let mut received = HeaderMap::new();
        received.insert(header::CONTENT_TYPE, HeaderValue::from_maybe_shared(read_buffer.slice(10..19)).unwrap());
        received.append(header::SET_COOKIE, HeaderValue::from_maybe_shared(read_buffer.slice(30..40)).unwrap());
        let mut secret = HeaderValue::from_maybe_shared(read_buffer.slice(50..53)).unwrap();
        secret.set_sensitive(true);
        received.append(header::SET_COOKIE, secret);
        received.insert(header::ETAG, HeaderValue::from_static(""));
        let headers = own_headers(received.clone());
        assert_eq!(headers, received);
        for value in headers.values() {
            assert!(!read_buffer.as_ptr_range().contains(&value.as_bytes().as_ptr()));
        }
        assert_eq!(headers.get_all(header::SET_COOKIE).iter().map(HeaderValue::is_sensitive).collect::<Vec<_>>(), [false, true]);
    }

    fn decode(enc: &str, body: &[u8], chunk: usize) -> Result<Vec<u8>, NetError> {
        let mut decoder = Decoder::for_encoding(Some(enc), None);
        let mut out = Vec::new();
        for part in body.chunks(chunk.max(1)) {
            decoder.push_into(part, &mut out)?;
        }
        out.append(&mut decoder.finish()?);
        Ok(out)
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    /// `deflate` accepts both the zlib-wrapped stream (RFC 9110) and the
    /// raw deflate some servers send, in any chunking.
    #[test]
    fn deflate_accepts_zlib_and_raw_streams() {
        let text = b"hello deflate hello deflate hello deflate".repeat(50);
        for chunk in [1, 2, 7, 4096] {
            assert_eq!(decode("deflate", &zlib(&text), chunk).unwrap(), text);
            assert_eq!(decode("Deflate", &raw_deflate(&text), chunk).unwrap(), text);
        }
        assert_eq!(decode("deflate", b"", 1).unwrap(), b"");
    }

    /// Stacked codings decode in reverse order of the header list.
    #[test]
    fn stacked_codings_decode_in_reverse() {
        let text = b"stacked codings".repeat(100);
        let body = gzip(&zlib(&text)); // deflate applied first, then gzip
        for chunk in [1, 3, 64, 100_000] {
            assert_eq!(decode("deflate, gzip", &body, chunk).unwrap(), text);
            assert_eq!(decode("deflate,gzip", &body, chunk).unwrap(), text);
        }
        assert!(decode("gzip, deflate", &body, 64).is_err());
        // Header lines joined like one list.
        let mut headers = HeaderMap::new();
        headers.append(header::CONTENT_ENCODING, HeaderValue::from_static("deflate"));
        headers.append(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(content_encoding(&headers).as_deref(), Some("deflate,gzip"));
        assert_eq!(content_encoding(&HeaderMap::new()), None);
    }

    /// Like Chromium: a coding not supported (or `identity`) anywhere in
    /// the list passes the body through undecoded instead of failing.
    #[test]
    fn unknown_codings_pass_through() {
        let gz = gzip(b"abc");
        for enc in ["UTF-8", "none", "text", "zstd2", "gzip, bogus", "identity", "identity, gzip", "", " , "] {
            assert_eq!(decode(enc, &gz, 5).unwrap(), gz, "{enc}");
        }
        assert_eq!(decode(" GZIP ", &gz, 5).unwrap(), b"abc");
        assert_eq!(decode("x-gzip", &gz, 5).unwrap(), b"abc");
    }

    /// `zstd` decodes (WPT's `foo.text.zst`, also under gzip), and a body
    /// `dcb` and `dcz` bodies (WPT fetch/compression-dictionary's
    /// compressed-data.py) decode in any chunking with the dictionary whose
    /// hash they name, and fail without it or with another one.
    #[test]
    fn dictionary_codings_decode_with_the_offered_dictionary() {
        use sha2::Digest;
        let dict = |bytes: &[u8]| {
            let hash: [u8; 32] = sha2::Sha256::digest(bytes).into();
            let hash_header = HeaderValue::from_str(&crate::dictionary::hash_header(&hash)).unwrap();
            Arc::new(crate::dictionary::Dictionary { hash, hash_header, bytes: bytes.to_vec() })
        };
        let good = dict(b"This is a test dictionary.\n");
        let other = dict(b"other");
        let dcb: &[u8] = b"\xff\x44\x43\x42\x53\x96\x9b\xcf\x5e\x96\x0e\x0e\xdb\xf0\xa4\xbd\xde\x6b\x0b\x3e\x93\x81\xe1\x56\xde\x7f\x5b\x91\xce\x83\x91\x62\x42\x70\xf4\x16\xa1\x98\x01\x80\x62\xa4\x4c\x1d\xdf\x12\x84\x8c\xae\xc2\xca\x60\x22\x07\x6e\x81\x05\x14\xc9\xb7\xc3\x44\x8e\xbc\x16\xe0\x15\x0e\xec\xc1\xee\x34\x33\x3e\x0d";
        let dcz: &[u8] = b"\x5e\x2a\x4d\x18\x20\x00\x00\x00\x53\x96\x9b\xcf\x5e\x96\x0e\x0e\xdb\xf0\xa4\xbd\xde\x6b\x0b\x3e\x93\x81\xe1\x56\xde\x7f\x5b\x91\xce\x83\x91\x62\x42\x70\xf4\x16\x28\xb5\x2f\xfd\x24\x34\xf5\x00\x00\x98\x63\x6f\x6d\x70\x72\x65\x73\x73\x65\x64\x61\x74\x61\x20\x75\x73\x69\x6e\x67\x03\x00\x59\xf9\x73\x54\x46\x27\x26\x10\x9e\x99\xf2\xbc";
        let decode = |enc: &str, body: &[u8], chunk: usize, d: Option<&Arc<crate::dictionary::Dictionary>>| {
            let mut decoder = Decoder::for_encoding(Some(enc), d);
            let mut out = Vec::new();
            for part in body.chunks(chunk) {
                decoder.push_into(part, &mut out)?;
            }
            out.extend(decoder.finish()?);
            Ok::<_, NetError>(out)
        };
        for (enc, body) in [("dcb", dcb), ("dcz", dcz)] {
            for chunk in [1, 7, 40, body.len()] {
                assert_eq!(
                    decode(enc, body, chunk, Some(&good)).unwrap(),
                    b"This is compressed test data using a test dictionary",
                    "{enc} in chunks of {chunk}"
                );
            }
            assert!(decode(enc, body, 64, None).is_err());
            assert!(decode(enc, body, 64, Some(&other)).is_err());
            assert!(decode(enc, &body[..20], 64, Some(&good)).is_err());
        }
    }

    /// that is not zstd fails as Chromium's does (a network error on read).
    #[test]
    fn zstd_decodes_and_bad_zstd_fails() {
        let foo: &[u8] = &[
            0x28, 0xb5, 0x2f, 0xfd, 0x64, 0x04, 0x28, 0x5d, 0x00, 0x00, 0x18, 0x66, 0x6f, 0x6f, 0x01, 0x00, 0xfe, 0x48,
            0xde, 0x0d, 0x01, 0xc3, 0xbe, 0x9f, 0x9f,
        ];
        for chunk in [1, 4, 100] {
            assert_eq!(decode("zstd", foo, chunk).unwrap(), b"foo".repeat(3500));
            assert_eq!(decode("ZSTD", foo, chunk).unwrap(), b"foo".repeat(3500));
            assert_eq!(decode("zstd, gzip", &gzip(foo), chunk).unwrap(), b"foo".repeat(3500));
        }
        assert!(matches!(decode("zstd", b"not actually zstd", 5), Err(NetError::Decode(_))));
        assert!(matches!(decode("zstd", &foo[..20], 5), Err(NetError::Decode(_))));
    }
}

/// pyro: whether a hop includes credentials (Fetch § 4.4 "includes credentials"): its credentials
/// mode is "include", or "same-origin" and its response tainting is "basic" (`basic_tainting`:
/// same-origin, and no no-cors hop before it went to another origin). The ONE decision for the
/// cookies sent, the `Set-Cookie` stored and the cache entry's kind.
pub(crate) fn includes_credentials(credentials: Credentials, basic_tainting: bool) -> bool {
    match credentials {
        Credentials::Include => true,
        Credentials::SameOrigin => basic_tainting,
        Credentials::Omit => false,
    }
}


#[cfg(test)]
mod cookie_tests {
    use super::*;

    #[test]
    fn response_cookie_site_distinguishes_subresources_and_top_level_navigation() {
        use crate::cookies::{now_secs, Access};
        let url = Url::parse("https://widget.test/").unwrap();
        let mut request = Request::get(url.clone(), Destination::Iframe);
        request.top_level_site = Some("https://site.test".into());
        request.origin = Some("https://site.test".into());
        request.method = Method::POST;
        let mut jar = CookieJar::new();
        for destination in [Destination::Iframe, Destination::Fetch, Destination::Document] {
            request.destination = destination;
            let top = destination == Destination::Document;
            let site = response_cookie_site(&request, &url);
            let partition = request_cookie_partition(&request, &url);
            assert_eq!(site == SiteContext::SameSite, top);
            assert_eq!(partition.as_deref(), Some(if top { "https://widget.test" } else { "https://site.test" }));
            assert_eq!(
                jar.set_from_header_in(&url, "a=lax; Secure; SameSite=Lax", Access::Http, now_secs(), partition.as_deref(), site), top
            );
            assert!(jar.set_from_header_in(
                &url, "b=none; Secure; SameSite=None; Partitioned", Access::Http, now_secs(), partition.as_deref(), site
            ));
        }
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;

    #[test]
    fn location_bytes_past_ascii_are_percent_encoded_one_by_one() {
        let base = Url::parse("http://a.test/dir/redirect.py").unwrap();
        let join = |bytes: &[u8]| base.join(&location_text(bytes)).unwrap().to_string();
        assert_eq!(join("top.txt?\u{2603}".as_bytes()), "http://a.test/dir/top.txt?%E2%98%83");
        assert_eq!(join("top.txt?%\u{2603}".as_bytes()), "http://a.test/dir/top.txt?%%E2%98%83");
        assert_eq!(join(b"top.txt?\xFF"), "http://a.test/dir/top.txt?%FF");
        assert_eq!(join(b"/plain"), "http://a.test/plain");
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    fn has_thread(client: &NetClient) -> bool {
        client.inner.tx.lock().unwrap().thread.is_some()
    }

    #[test]
    fn lazy_io_thread_starts_on_first_real_command_and_closes_observers_on_drop() {
        let client = NetClient::new(NetConfig::default()).unwrap();
        let sub = client.subscribe();
        assert!(!has_thread(&client), "no I/O thread before real network activity");

        // Cancelling without a live I/O thread does not spawn one.
        let id = client.next_request_id();
        client.cancel(id);
        assert!(!has_thread(&client));

        // Dropping without ever spawning the I/O thread still closes observers.
        drop(client);
        assert!(matches!(sub.try_recv(), Err(crate::SubscriptionError::Closed)));
    }

    #[test]
    fn suspend_and_resume_keep_io_thread_lazy_until_real_request() {
        const CHILD: &str = "PYRO_NET_LAZY_FORK_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "client::fork_tests::suspend_and_resume_keep_io_thread_lazy_until_real_request", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let client = NetClient::new(NetConfig::default()).unwrap();
        let sub = client.subscribe();
        // Repeated suspend when thread is None is a no-op.
        suspend_for_fork();
        assert!(!has_thread(&client));
        resume_after_fork().unwrap();
        assert!(!has_thread(&client), "resume_after_fork must stay lazy");

        // Cancel remains a no-op with no I/O thread.
        let id = client.next_request_id();
        client.cancel(id);
        assert!(!has_thread(&client));

        // First real fetch spawns the I/O thread and delivers events.
        let data_url = Url::parse("data:text/plain,hello").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        client.fetch(
            Request::get(data_url, Destination::Fetch),
            Box::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );
        assert!(has_thread(&client), "fetch must spawn the I/O thread lazily");
        let mut saw_finished = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(5)) {
            if matches!(ev, ResponseEvent::Finished { .. }) {
                saw_finished = true;
                break;
            }
        }
        assert!(saw_finished);

        // Suspend stops the live I/O thread while keeping observers open across resume.
        suspend_for_fork();
        assert!(!has_thread(&client));
        assert!(!matches!(sub.try_recv(), Err(crate::SubscriptionError::Closed)));
        resume_after_fork().unwrap();
        assert!(!has_thread(&client), "resume_after_fork after live suspend must still be lazy");

        // Second suspend with thread already None is a safe no-op.
        suspend_for_fork();
        resume_after_fork().unwrap();
        assert!(!has_thread(&client));

        // Real request after resume works again.
        let (tx, rx) = std::sync::mpsc::channel();
        client.fetch(
            Request::get(Url::parse("data:text/plain,again").unwrap(), Destination::Fetch),
            Box::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );
        assert!(has_thread(&client));
        let mut saw_finished = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(5)) {
            if matches!(ev, ResponseEvent::Finished { .. }) {
                saw_finished = true;
                break;
            }
        }
        assert!(saw_finished);

        drop(client);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match sub.try_recv() {
                Err(crate::SubscriptionError::Closed) => break,
                _ if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                other => panic!("observers did not close: {other:?}"),
            }
        }
    }

    #[test]
    fn suspend_for_fork_joins_io_thread_detached_by_self_drop() {
        const CHILD: &str = "PYRO_NET_DETACHED_FORK_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "client::fork_tests::suspend_for_fork_joins_io_thread_detached_by_self_drop", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            use std::io::Write;
            let (mut stream, _) = listener.accept().unwrap();
            let _ = accepted_tx.send(());
            let _ = finish_rx.recv();
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });

        let client = NetClient::new(NetConfig::default()).unwrap();
        let sub = client.subscribe();
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        struct DropOnIo {
            _client: NetClient,
            tx: std::sync::mpsc::Sender<Option<String>>,
        }
        impl Drop for DropOnIo {
            fn drop(&mut self) {
                let _ = self.tx.send(std::thread::current().name().map(str::to_owned));
            }
        }
        let guard = DropOnIo { _client: client.clone(), tx: dropped_tx };
        client.fetch(
            Request::get(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(), Destination::Fetch),
            Box::new(move |_ev| {
                let _keep = &guard;
            }),
        );
        accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Drop the caller's handle while the request is in flight so the sink on
        // pyro-net-io owns the sole remaining Arc<Inner>.
        drop(client);
        let _ = finish_tx.send(());
        let drop_thread = dropped_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(drop_thread.as_deref(), Some("pyro-net-io"));

        // suspend_for_fork must join the detached pyro-net-io handle and wait
        // for io_main to exit before returning.
        suspend_for_fork();
        assert!(DETACHED_THREADS.lock().unwrap().is_empty());
        assert_eq!(*LIVE_IO_THREADS.0.lock().unwrap(), 0);
        loop {
            match sub.try_recv() {
                Ok(_) => continue,
                Err(crate::SubscriptionError::Closed) => break,
                Err(other) => panic!("observers did not close before suspend_for_fork returned: {other:?}"),
            }
        }
        let _ = server.join();
    }

    #[test]
    fn loopback_origins_allow_higher_http1_concurrency() {
        let cfg = NetConfig::default();
        for loopback in [
            "http://127.0.0.1:5173/src/main.tsx",
            "http://localhost:3000/app.js",
            "http://app.LOCALHOST:8080/chunk.js",
            "http://[::1]:5173/index.js",
        ] {
            let url = Url::parse(loopback).unwrap();
            assert_eq!(super::origin_limit(&cfg, &url), 32, "{loopback}");
        }
        for remote in ["https://example.com/app.js", "http://192.168.1.10/app.js"] {
            let url = Url::parse(remote).unwrap();
            assert_eq!(super::origin_limit(&cfg, &url), 6, "{remote}");
        }

        // End-to-end: 16 concurrent HTTP/1.1 requests to 127.0.0.1 are all in flight at once.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        const CONCURRENT: usize = 16;
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut conns = Vec::with_capacity(CONCURRENT);
            for _ in 0..CONCURRENT {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                conns.push(stream);
            }
            for mut stream in conns {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });

        let client = NetClient::new(cfg).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        for i in 0..CONCURRENT {
            let tx = tx.clone();
            let url = Url::parse(&format!("http://127.0.0.1:{port}/{i}")).unwrap();
            client.fetch(
                Request::get(url, Destination::Script),
                Box::new(move |ev| {
                    if matches!(ev, ResponseEvent::Finished { .. } | ResponseEvent::Failed(_)) {
                        let _ = tx.send(matches!(ev, ResponseEvent::Finished { .. }));
                    }
                }),
            );
        }
        for _ in 0..CONCURRENT {
            assert!(rx.recv_timeout(Duration::from_secs(5)).expect("all 16 requests in flight"));
        }
        let _ = server.join();
    }
}
