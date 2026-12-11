//! `ServiceWorkerGlobalScope`: the part of a service worker that runs on its
//! thread. The thread, VM, loop and empty document are a dedicated worker's
//! (`worker_scope`); what differs is the global (`ServiceWorkerGlobalScope`,
//! with `clients`, `registration`, `serviceWorker`, `skipWaiting()` and the
//! `install`/`activate`/`fetch`/`message` handlers) and the script-level glue
//! (`service_worker_scope.js`): the event classes, `Clients`/`Client`, and the
//! dispatch of what the browser thread sends (`service_worker.rs`).
//!
//! Intercepted requests: the page's `fetch()`/XHR hand their `pyro_net::Request`
//! and response sink here ([`FetchJob`]). The `fetch` event gets a `Request`
//! made from it. `respondWith(response)` streams the response to the sink as the
//! network would (status, headers, a data event per chunk its body yields, the end; a page that
//! cancels reaches the worker through `NetClient::on_cancel`);
//! no `respondWith` sends the request on to the network with the sink, so
//! Playwright's routing and the Network domain see it as any other request;
//! a rejected or invalid response is a network error. A job the worker never
//! answers (it stopped) fails the request; one that never reached the worker
//! goes to the network.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use pyro_js::{JsError, JsResult, Persistent, Scope, Value};
use pyro_net::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use pyro_net::{NetClient, NetError, Request, RequestId, ResponseEvent, ResponseHead, ResponseKind, ResponseSink};
use rustc_hash::FxHashMap;

use crate::page::{PageDom, RemotePoster};
use crate::service_worker::{deliver, Lifecycle, QueryKind, SwUp};
use crate::worker::{Shared, MAX_QUEUED_BYTES};

/// What a service worker's thread is started with.
#[derive(Clone)]
pub(crate) struct ServiceStart {
    pub version: u64,
    pub registration: u64,
    pub registry_id: u64,
    pub(crate) partition_key: Option<String>,
    pub(crate) cookie_site_context: pyro_net::cookies::SiteContext,
    pub(crate) cookies: Arc<crate::cookie_store::subscriptions::Subscriptions>,
    pub scope: String,
    pub script_url: String,
    pub update_via_cache: String,
    /// The `Content-Security-Policy` and `-Report-Only` header values of the script's response,
    /// each joined with `,`: the worker global's own CSP list (CSP3 §4.2.2 "initialize a global
    /// object's CSP list": a service worker does not inherit its registrant's).
    pub(crate) csp_enforce: String,
    pub(crate) csp_report_only: String,
    pub(crate) referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// The registration's snapshot (`Registration::json`) when the version started: what
    /// `self.registration` shows while the script evaluates.
    pub(crate) registration_state: String,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct RouterTiming {
    pub eval_start: Option<std::time::Instant>,
    pub cache_lookup_start: Option<std::time::Instant>,
    pub matched_source: Option<&'static str>,
    pub final_source: Option<&'static str>,
    pub suppress_worker_start: bool,
    pub fetch_start: Option<std::time::Instant>,
}

/// A request a controlled client made, on its way through the worker.
pub(crate) struct FetchJob {
    pub id: RequestId,
    pub request: Option<Request>,
    pub sink: Option<ResponseSink>,
    pub net: NetClient,
    pub client_id: String,
    /// A navigation's: the id of the client it creates.
    pub resulting_client_id: String,
    /// A `fetch` event has it: dropping it unanswered is a network error.
    pub dispatched: bool,
    pub observed: bool,
    /// `respondHead` sent the response head: the rest is chunks and the end,
    /// and a worker that goes away now truncates the body.
    pub head_sent: bool,
    /// Body bytes `respondChunk` sent so far.
    pub sent: u64,
    /// The static router's `race-network-and-fetch-handler` source: the network request runs
    /// beside the fetch event and `sink` is the worker's side of the race.
    pub race: Option<Arc<Race>>,
    /// A navigation with navigation preload enabled: the `Service-Worker-Navigation-Preload`
    /// header value its preload request carries (`startPreload`).
    pub preload: Option<String>,
    /// Static routing timing info shared with the response sink wrapper.
    pub router_timing: Arc<Mutex<RouterTiming>>,
    /// Number of redirects already followed for this fetch.
    pub redirect_count: u8,
}

fn record_buffer_event(buffer: &Arc<Mutex<PreloadBuffer>>, event: &ResponseEvent) -> bool {
    let mut buffer = buffer.lock().unwrap_or_else(PoisonError::into_inner);
    match event {
        ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. } => false,
        ResponseEvent::Response(head) => {
            buffer.head = Some(head.clone());
            false
        }
        ResponseEvent::Data(bytes) => {
            buffer.body.push(bytes.clone());
            false
        }
        ResponseEvent::Finished { .. } => {
            buffer.done = Some(Ok(()));
            true
        }
        ResponseEvent::Failed(error) => {
            buffer.done = Some(Err(error.to_string()));
            true
        }
    }
}

/// What a navigation preload request has delivered so far; the net thread fills it, and the
/// worker's thread reads it once the request ended (`preload_ready`).
#[derive(Default)]
struct PreloadBuffer {
    head: Option<ResponseHead>,
    body: Vec<Bytes>,
    /// The end: `Err` is the failure's text.
    done: Option<Result<(), String>>,
}

/// Which of the two answers of a race goes to the page.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Network,
    Worker,
}

struct RaceInner {
    winner: Option<Side>,
    sink: ResponseSink,
    /// The network's events (a redirect, then a non-ok response or a failure) held until the
    /// worker has decided: a non-ok network response only wins when the worker has nothing.
    held: Vec<ResponseEvent>,
    router_timing: Arc<Mutex<RouterTiming>>,
}

/// The network and the fetch handler both answer one request; whichever side answers first
/// with something usable wins and the other side's events are dropped. A network response
/// wins when it is ok (2xx); the worker wins with its first event (`respondWith`, or a
/// failure of it); a worker that passes (no `respondWith`, or it went away) hands over to
/// the network, held events included.
pub(crate) struct Race {
    inner: Mutex<RaceInner>,
    tee: Arc<Mutex<PreloadBuffer>>,
    notify: (u64, u64, RemotePoster),
}

impl Race {
    fn new(
        sink: ResponseSink,
        router_timing: Arc<Mutex<RouterTiming>>,
        version: u64,
        key: u64,
        poster: RemotePoster,
    ) -> (Arc<Race>, Arc<Mutex<PreloadBuffer>>) {
        let tee = Arc::new(Mutex::new(PreloadBuffer::default()));
        let race = Arc::new(Race {
            inner: Mutex::new(RaceInner { winner: None, sink, held: Vec::new(), router_timing }),
            tee: tee.clone(),
            notify: (version, key, poster),
        });
        (race, tee)
    }

    /// The sink of the network request.
    fn network_sink(self: &Arc<Self>) -> ResponseSink {
        let race = self.clone();
        Box::new(move |event| {
            let finished = record_buffer_event(&race.tee, &event);
            {
                let mut guard = race.inner.lock().unwrap_or_else(PoisonError::into_inner);
                let inner = &mut *guard;
                match inner.winner {
                    Some(Side::Worker) => {}
                    Some(Side::Network) => (inner.sink)(event),
                    None => {
                        if matches!(&event, ResponseEvent::Response(head) if head.status.is_success()) {
                            inner.winner = Some(Side::Network);
                            {
                                let mut rt = inner.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
                                rt.final_source = Some("network");
                                rt.suppress_worker_start = true;
                            }
                            for held in std::mem::take(&mut inner.held) {
                                (inner.sink)(held);
                            }
                            (inner.sink)(event);
                        } else {
                            inner.held.push(event);
                        }
                    }
                }
            }
            if finished {
                let (version, key, poster) = (race.notify.0, race.notify.1, &race.notify.2);
                poster(Box::new(move || deliver(version, SwUp::RaceDone(key))));
            }
        })
    }

    /// The sink the worker's response (`respondHead` ...) goes through.
    fn worker_sink(self: &Arc<Self>) -> ResponseSink {
        let race = self.clone();
        Box::new(move |event| {
            let mut guard = race.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let inner = &mut *guard;
            if inner.winner.is_none() {
                // A worker's failure before its response is no answer: the network's stands.
                if matches!(event, ResponseEvent::Failed(_)) {
                    inner.winner = Some(Side::Network);
                    {
                        let mut rt = inner.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
                        rt.final_source = Some("network");
                        rt.suppress_worker_start = true;
                    }
                    for held in std::mem::take(&mut inner.held) {
                        (inner.sink)(held);
                    }
                    return;
                }
                inner.winner = Some(Side::Worker);
                {
                    let mut rt = inner.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
                    rt.final_source = Some("fetch-event");
                    rt.suppress_worker_start = false;
                }
                inner.held.clear();
            }
            if inner.winner == Some(Side::Worker) {
                (inner.sink)(event);
            }
        })
    }

    /// The worker has no answer: the network's is the page's.
    fn worker_passes(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let inner = &mut *guard;
        if inner.winner.is_none() {
            inner.winner = Some(Side::Network);
            {
                let mut rt = inner.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
                rt.final_source = Some("network");
                rt.suppress_worker_start = true;
            }
            for held in std::mem::take(&mut inner.held) {
                (inner.sink)(held);
            }
        }
    }
}

impl Drop for FetchJob {
    fn drop(&mut self) {
        // Its answer ends here: a cancellation of the request is no longer news to the worker.
        self.net.forget_cancel(self.id);
        FETCH_SIGNALS.with(|m| m.borrow_mut().remove(&self.id.0));
        if self.head_sent {
            if let Some(mut sink) = self.sink.take() {
                sink(ResponseEvent::Failed(NetError::Other("The service worker stopped before it finished its response".into())));
            }
            return;
        }
        if let Some(race) = self.race.take() {
            // Unanswered: the network's answer is the page's.
            self.request.take();
            self.sink.take();
            race.worker_passes();
            return;
        }
        let (Some(request), Some(mut sink)) = (self.request.take(), self.sink.take()) else { return };
        if self.dispatched {
            sink(ResponseEvent::Failed(NetError::Other("The service worker stopped before it responded".into())));
        } else {
            self.net.fetch_with_id(self.id, request, sink);
        }
    }
}

thread_local! {
    /// This worker's glue object (service_worker_scope.js); cleared before the VM goes.
    static GLUE: RefCell<Option<Persistent>> = const { RefCell::new(None) };
    /// Fetch events waiting for their answer, by key.
    static PENDING: RefCell<FxHashMap<u64, FetchJob>> = RefCell::default();
    /// Active `FetchEvent.request.signal` objects, keyed by `RequestId.0`.
    static FETCH_SIGNALS: RefCell<FxHashMap<u64, Persistent>> = RefCell::default();
    static NEXT_KEY: Cell<u64> = const { Cell::new(1) };
    /// Navigation preload requests under way, by the key of the fetch job they belong to.
    static PRELOADS: RefCell<FxHashMap<u64, Arc<Mutex<PreloadBuffer>>>> = RefCell::default();
    /// Race-network request buffers available to `fetch(event.request)` inside the handler.
    static RACE_BUFFERS: RefCell<FxHashMap<u64, Arc<Mutex<PreloadBuffer>>>> = RefCell::default();
    /// Keys of race buffers whose handler called `fetch(event.request)` before completion.
    static RACE_WAITERS: RefCell<std::collections::HashSet<u64>> = RefCell::default();
    /// Queries sent to the browser thread and not answered yet.
    static QUERIES: Cell<usize> = const { Cell::new(0) };
    static UP: RefCell<Option<(u64, RemotePoster)>> = const { RefCell::new(None) };
}

pub(crate) fn record_imported_script(url: String, bytes: Bytes, is_module: bool) {
    UP.with(|up| {
        if let Some((version, poster)) = up.borrow().as_ref() {
            let version = *version;
            poster(Box::new(move || deliver(version, SwUp::ImportedScript { url, bytes, is_module })));
        }
    });
}

/// Balances the `active_events` hold taken when a message task is queued to a worker thread,
/// emitted after `message()` has posted any synchronous client replies to the upward channel.
pub(crate) fn finish_queued_message() {
    UP.with(|up| {
        if let Some((version, poster)) = up.borrow().as_ref() {
            let version = *version;
            poster(Box::new(move || deliver(version, SwUp::EventActivity(-1))));
        }
    });
}

/// Queries (`clients.get`, `matchAll`, ...) a worker may have unanswered.
const MAX_PENDING_QUERIES: usize = 4096;

/// A message's bytes counted against the worker's upward budget
/// (`Shared::up_bytes`) until it was delivered or dropped.
pub(crate) struct Queued {
    shared: Arc<Shared>,
    size: usize,
}

impl Queued {
    fn new(shared: Arc<Shared>, size: usize) -> Self {
        shared.up_bytes.fetch_add(size, Ordering::AcqRel);
        Queued { shared, size }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.shared.up_bytes.fetch_sub(self.size, Ordering::AcqRel);
    }
}

/// Drops what holds handles into the VM, and the unanswered fetches (each
/// fails its request).
pub(crate) fn tear_down() {
    drop(GLUE.with(|g| g.take()));
    drop(PENDING.with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(FETCH_SIGNALS.with(|m| std::mem::take(&mut *m.borrow_mut())));
    drop(PRELOADS.with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(RACE_BUFFERS.with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(RACE_WAITERS.with(|p| std::mem::take(&mut *p.borrow_mut())));
}

fn next_key() -> u64 {
    NEXT_KEY.with(|k| {
        let key = k.get();
        k.set(key + 1);
        key
    })
}

fn glue<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Object<'s>> {
    let value = GLUE.with(|g| g.borrow().as_ref().map(|p| p.get(s)));
    value.and_then(|v| v.as_object()).ok_or(JsError::ContextDestroyed)
}

/// A member of the glue object (`clients`, `registration`, ...).
pub(crate) fn member<'s>(s: &Scope<'s>, name: &str) -> JsResult<Value<'s>> {
    glue(s)?.get(name)
}

fn call(s: &Scope<'_>, name: &str, args: &[Value<'_>]) {
    let result = (|| {
        let function = glue(s)?.get(name)?;
        let function = function.as_object().ok_or(JsError::ContextDestroyed)?;
        let args: Vec<Value<'_>> = args.iter().map(|v| s.rehome(*v)).collect();
        function.call(None, &args)
    })();
    if let Err(error) = result {
        if !matches!(error, JsError::Terminated | JsError::ContextDestroyed) {
            s.report_exception(&error);
        }
    }
}

/// [`call`] of a function that dispatches events. The call's return ran the microtask checkpoint,
/// the end of the events' dispatch: their dispatch flags clear then (`closeDispatch`), which is
/// when a `fetch` event's outcome is decided.
fn call_event(s: &Scope<'_>, name: &str, args: &[Value<'_>]) {
    call(s, name, args);
    call(s, "closeDispatch", &[]);
}

/// Makes the glue in a new service worker realm, before its script runs.
pub(crate) fn install(s: &Scope<'_>, start: &ServiceStart, poster: RemotePoster, shared: Arc<Shared>) -> JsResult<()> {
    let version = start.version;
    UP.with(|up| *up.borrow_mut() = Some((version, poster.clone())));
    let native = s.object();
    let self_post = s.function("postToSelf", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let options = crate::structured_clone::transfer_options(s, a.opt(1))?;
        let payload = crate::structured_clone::encode_message(s, a.get(0), options)?;
        let origin = page.origin_key();
        let realm = s.realm().downgrade();
        let receiver = Rc::downgrade(&page);
        page.post_task(Box::new(move || {
            let (Some(realm), Some(page)) = (realm.upgrade(), receiver.upgrade()) else { return };
            if page.is_disposed() { return }
            if let Ok(s) = realm.scope() {
                message(&s, &payload, None, &origin);
            }
        }));
        Ok(s.undefined())
    })?;
    native.set_atom("postToSelf", self_post.value())?;
    let subscriptions = start.cookies.clone();
    let script_url = pyro_net::Url::parse(&start.script_url).map_err(|_| JsError::ContextDestroyed)?;
    let manager = s.function("cookieManager", move |s, _, _| {
        crate::cookie_store::subscriptions::manager(s, &crate::target::page_of(s)?, subscriptions.clone(), Some(script_url.clone()))
    })?;
    native.set_atom("cookieManager", manager.value())?;
    let trusted = s.function("dispatchTrustedEvent", |s, _, a| {
        if let Some(origin) = a.opt(1).filter(|origin| !origin.is_undefined()) {
            let event = s.unwrap::<crate::event::Event>(a.get(0)).ok_or(JsError::ContextDestroyed)?;
            event.fields.borrow_mut().set_sender_origin(origin.to_string()?);
        }
        crate::cookie_store::events::dispatch_trusted(s, s.global().value(), a.get(0))?;
        Ok(s.undefined())
    })?;
    native.set_atom("dispatchTrustedEvent", trusted.value())?;
    let up = move |poster: &RemotePoster, message: SwUp| {
        poster(Box::new(move || deliver(version, message)));
    };
    let (p, next_query) = (poster.clone(), Rc::new(Cell::new(1u64)));
    let query = s.function("query", move |s, _, a| {
        if QUERIES.with(Cell::get) >= MAX_PENDING_QUERIES {
            return Err(JsError::dom("QuotaExceededError", "Too many pending requests to the browser."));
        }
        let id = next_query.get();
        next_query.set(id + 1);
        let kind = match a.get(0).to_string()?.as_str() {
            "skipWaiting" => QueryKind::SkipWaiting,
            "claim" => QueryKind::Claim,
            "matchAll" => QueryKind::MatchAll { include_uncontrolled: a.get(1).to_bool(), kind: a.get(2).to_string()? },
            "get" => QueryKind::Get(a.get(1).to_string()?),
            "unregister" => QueryKind::Unregister,
            "update" => QueryKind::Update,
            "preload" => QueryKind::Preload { op: a.get(1).to_string()?, value: a.get(2).to_string()? },
            "showNotification" => {
                let data = match a.opt(4) {
                    Some(v) if !v.is_undefined() => Some(crate::structured_clone::encode_for_storage(s, v)?),
                    _ => None,
                };
                QueryKind::ShowNotification {
                    title: a.get(1).to_string()?,
                    tag: a.get(2).to_string()?,
                    options_json: a.get(3).to_string()?,
                    data,
                }
            }
            "getNotifications" => QueryKind::GetNotifications { tag: a.get(1).to_string()? },
            "closeNotification" => QueryKind::CloseNotification(a.get(1).to_number()? as u64),
            "contentIndexAdd" => QueryKind::ContentIndexAdd { id: a.get(1).to_string()?, json: a.get(2).to_string()? },
            "contentIndexDelete" => QueryKind::ContentIndexDelete { id: a.get(1).to_string()? },
            "contentIndexGetAll" => QueryKind::ContentIndexGetAll,
            "navigate" => QueryKind::Navigate { client_id: a.get(1).to_string()?, url: a.get(2).to_string()? },
            other => return Err(JsError::Type(format!("unknown query {other}").into())),
        };
        QUERIES.with(|q| q.set(q.get() + 1));
        up(&p, SwUp::Query { id, kind });
        Ok(s.number(id as f64))
    })?;
    native.set_atom("query", query.value())?;
    // `postToVersion(versionId, message, options)`: another version of the registration, through the
    // browser thread, with the same upward budget as `postToClient`.
    let (p, budget) = (poster.clone(), shared.clone());
    let post_version = s.function("postToVersion", move |s, _, a| {
        let target = a.get(0).to_number()? as u64;
        let options = crate::structured_clone::transfer_options(s, a.opt(2))?;
        let message = crate::structured_clone::encode_message(s, a.get(1), options)?;
        let origin_key = crate::target::page_of(s)?.origin_key();
        let size = message.size();
        loop {
            if budget.closing.load(Ordering::Acquire) {
                return Ok(s.undefined());
            }
            let queued = budget.up_bytes.load(Ordering::Acquire);
            if queued == 0 || queued.saturating_add(size) <= MAX_QUEUED_BYTES {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let queued = Queued::new(budget.clone(), size);
        up(&p, SwUp::PostToVersion { target, message, origin_key, queued });
        Ok(s.undefined())
    })?;
    native.set_atom("postToVersion", post_version.value())?;
    let p = poster.clone();
    let post = s.function("postToClient", move |s, _, a| {
        let client = a.get(0).to_string()?;
        let options = crate::structured_clone::transfer_options(s, a.opt(2))?;
        let reserved_only = a.opt(3).is_some_and(|v| v.to_bool());
        let message = crate::structured_clone::encode_message(s, a.get(1), options)?;
        // As a dedicated worker's postMessage: past the budget, wait for the
        // browser thread to take what is queued. One message may exceed it alone.
        let size = message.size();
        loop {
            if shared.closing.load(Ordering::Acquire) {
                return Ok(s.undefined());
            }
            let queued = shared.up_bytes.load(Ordering::Acquire);
            if queued == 0 || queued.saturating_add(size) <= MAX_QUEUED_BYTES {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let queued = Queued::new(shared.clone(), size);
        up(&p, SwUp::PostToClient { client, message, reserved_only, queued });
        Ok(s.undefined())
    })?;
    native.set_atom("postToClient", post.value())?;
    let p = poster.clone();
    let done = s.function("done", move |s, _, a| {
        let kind = if a.get(0).to_string()? == "install" { Lifecycle::Install } else { Lifecycle::Activate };
        let ok = a.get(1).to_bool();
        if matches!(kind, Lifecycle::Install) && ok {
            crate::worker_scope::mark_sw_installed(s);
        }
        up(&p, SwUp::Done { kind, ok });
        Ok(s.undefined())
    })?;
    native.set_atom("done", done.value())?;
    let p_bg = poster.clone();
    let bg_done = s.function("bgFetchDone", move |s, _, a| {
        let reg_id = a.get(0).to_number()? as u64;
        let id = a.get(1).to_string()?;
        up(&p_bg, SwUp::BackgroundFetchDone { reg_id, id });
        Ok(s.undefined())
    })?;
    native.set_atom("bgFetchDone", bg_done.value())?;
    native.set_atom(
        "makeBackgroundFetchRegistration",
        s.function("makeBackgroundFetchRegistration", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let ctor = crate::navigator_extras::member(s, &page, "makeBackgroundFetchRegistration")?;
            ctor.as_object()
                .ok_or(JsError::ContextDestroyed)?
                .call(None, &[a.get(0)])
        })?
        .value(),
    )?;
    native.set_atom(
        "makeBackgroundFetchRecord",
        s.function("makeBackgroundFetchRecord", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let ctor = crate::navigator_extras::member(s, &page, "makeBackgroundFetchRecord")?;
            ctor.as_object()
                .ok_or(JsError::ContextDestroyed)?
                .call(None, &[a.get(0)])
        })?
        .value(),
    )?;
    native.set_atom(
        "makeBgResponse",
        s.function("makeBgResponse", |s, _, a| crate::service_worker::make_bg_response(s, &a))?.value(),
    )?;
    let observe = s.function("observeFetch", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        PENDING.with(|pending| {
            let mut pending = pending.borrow_mut();
            if let Some(job) = pending.get_mut(&key) {
                if !job.observed && job.race.is_none() {
                    if let (Some(request), Some(sink)) = (job.request.as_ref(), job.sink.take()) {
                        job.sink = Some(job.net.observe_service_worker_response(job.id, request, sink));
                        job.observed = true;
                    }
                }
            }
        });
        Ok(s.undefined())
    })?;
    native.set_atom("observeFetch", observe.value())?;
    let p = poster.clone();
    let head_fn = s.function("respondHead", move |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        // The head is the Response's own, read from its native state (not from properties), and
        // the checks on it are made here, on the state now: not on what an earlier check saw.
        let info = respond_state(s, a.get(1))?;
        let Some(mut job) = PENDING.with(|p| p.borrow_mut().remove(&key)) else { return Ok(s.undefined()) };
        // Kept for the chunks and the end when the head went out; a refused head dropped the job.
        if respond_head(&mut job, &info, false, version, &p) {
            // The page cancelling the response (its body's `cancel()`, an abort) reaches the
            // worker, which cancels the body it streams.
            let poster = p.clone();
            job.net.on_cancel(job.id, Box::new(move || poster(Box::new(move || deliver(version, SwUp::CancelFetch(key))))));
            PENDING.with(|p| p.borrow_mut().insert(key, job));
        }
        Ok(s.undefined())
    })?;
    native.set_atom("respondHead", head_fn.value())?;
    // respondCheck(value): 'ok', 'not-response', 'error' (a network error) or 'used' (its body was).
    let check_fn = s.function("respondCheck", |s, _, a| Ok(s.string(crate::response::respond_check(s, a.get(0)))))?;
    native.set_atom("respondCheck", check_fn.value())?;
    // respondOpaque(fetchId, response): whether `response` is an opaque one whose retained bytes
    // this side relays to the page itself: its head, the bytes once they have arrived, the end. The
    // bytes stay native, so nothing script replaces (a promise's `then`, a property) can read them.
    let p = poster.clone();
    let relay_fn = s.function("respondOpaque", move |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let info = respond_state(s, a.get(1))?;
        let poster = p.clone();
        let done: crate::response::ChunksDone = Box::new(move |_, result| relay_opaque(key, version, &poster, &info, result));
        Ok(s.boolean(crate::response::read_opaque_for_relay(s, a.get(1), done)))
    })?;
    native.set_atom("respondOpaque", relay_fn.value())?;
    let chunk_fn = s.function("respondChunk", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let bytes = crate::encoding::buffer_source_bytes(s, a.get(1))?.map(Bytes::from).unwrap_or_default();
        // Out of the map while the sink runs, as in `respondHead`.
        let job = PENDING.with(|p| p.borrow_mut().remove(&key));
        if let Some(mut job) = job {
            if job.head_sent && !bytes.is_empty() {
                job.sent += bytes.len() as u64;
                if let Some(sink) = job.sink.as_mut() {
                    sink(ResponseEvent::Data(bytes));
                }
            }
            PENDING.with(|p| p.borrow_mut().insert(key, job));
        }
        Ok(s.undefined())
    })?;
    native.set_atom("respondChunk", chunk_fn.value())?;
    let end_fn = s.function("respondEnd", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let job = PENDING.with(|p| p.borrow_mut().remove(&key)).filter(|job| job.head_sent);
        if let Some(mut job) = job {
            let len = job.sent;
            if let Some(mut sink) = job.sink.take() {
                sink(ResponseEvent::Finished { encoded_len: len, decoded_len: len });
            }
        }
        Ok(s.undefined())
    })?;
    native.set_atom("respondEnd", end_fn.value())?;
    let router_fn = s.function("setRouterTiming", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let matched = a.get(1).to_string()?;
        let final_src = a.get(2).to_string()?;
        let cache_lookup = a.get(3).to_bool();
        let suppress_worker = a.get(4).to_bool();
        fn intern(v: &str) -> Option<&'static str> {
            match v {
                "network" => Some("network"),
                "cache" => Some("cache"),
                "fetch-event" => Some("fetch-event"),
                "race-network-and-fetch-handler" => Some("race-network-and-fetch-handler"),
                "" => Some(""),
                _ => None,
            }
        }
        let now = std::time::Instant::now();
        PENDING.with(|pending| {
            if let Some(job) = pending.borrow().get(&key) {
                let mut rt = job.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
                if rt.eval_start.is_none() {
                    rt.eval_start = Some(now);
                }
                if cache_lookup && rt.cache_lookup_start.is_none() {
                    rt.cache_lookup_start = Some(now);
                }
                if let Some(m) = intern(&matched) {
                    rt.matched_source = Some(m);
                }
                if let Some(f) = intern(&final_src) {
                    rt.final_source = Some(f);
                }
                rt.suppress_worker_start = suppress_worker;
            }
        });
        Ok(s.undefined())
    })?;
    native.set_atom("setRouterTiming", router_fn.value())?;
    let p_race = poster.clone();
    let race_fn = s.function("startRace", move |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        PENDING.with(|pending| {
            let mut pending = pending.borrow_mut();
            let Some(job) = pending.get_mut(&key).filter(|job| job.race.is_none()) else { return };
            let Some(request) = job.request.clone() else { return };
            let Some(sink) = job.sink.take() else { return };
            let (race, tee) = Race::new(sink, job.router_timing.clone(), version, key, p_race.clone());
            RACE_BUFFERS.with(|rb| rb.borrow_mut().insert(key, tee));
            job.net.fetch_with_id(job.id, request, race.network_sink());
            job.sink = Some(race.worker_sink());
            job.race = Some(race);
        });
        Ok(s.undefined())
    })?;
    native.set_atom("startRace", race_fn.value())?;
    let take_race_fn = s.function("takeRaceResponse", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let ready = RACE_BUFFERS.with(|rb| {
            let mut rb = rb.borrow_mut();
            let Some(buffer) = rb.get(&key) else {
                return Some(Err("No pending race network request for fetch event".to_owned()));
            };
            if buffer.lock().unwrap_or_else(PoisonError::into_inner).done.is_some() {
                let buf = rb.remove(&key).expect("checked");
                Some(buffer_to_response(s, &buf, "race network"))
            } else {
                RACE_WAITERS.with(|rw| {
                    rw.borrow_mut().insert(key);
                });
                None
            }
        });
        match ready {
            Some(Ok(response)) => {
                let out = s.object();
                out.set_atom("ready", s.boolean(true))?;
                out.set_atom("ok", s.boolean(true))?;
                out.set_atom("response", response)?;
                Ok(out.value())
            }
            Some(Err(msg)) => {
                let out = s.object();
                out.set_atom("ready", s.boolean(true))?;
                out.set_atom("ok", s.boolean(false))?;
                out.set_atom("error", s.string(&msg))?;
                Ok(out.value())
            }
            None => Ok(s.null()),
        }
    })?;
    native.set_atom("takeRaceResponse", take_race_fn.value())?;
    let drop_race_fn = s.function("dropRaceResponse", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let waiting = RACE_WAITERS.with(|rw| rw.borrow().contains(&key));
        if !waiting {
            RACE_BUFFERS.with(|rb| rb.borrow_mut().remove(&key));
        }
        Ok(s.undefined())
    })?;
    native.set_atom("dropRaceResponse", drop_race_fn.value())?;
    let p = poster.clone();
    let start_preload = s.function("startPreload", move |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let started = PENDING.with(|pending| {
            let pending = pending.borrow();
            let Some(job) = pending.get(&key) else { return false };
            let (Some(header), Some(request)) = (job.preload.as_deref(), job.request.as_ref()) else { return false };
            let Some(request) = preload_request(request, header) else { return false };
            let buffer = Arc::new(Mutex::new(PreloadBuffer::default()));
            let (sink_buffer, poster) = (buffer.clone(), p.clone());
            let sink: ResponseSink = Box::new(move |event| {
                if record_buffer_event(&sink_buffer, &event) {
                    poster(Box::new(move || deliver(version, SwUp::PreloadDone(key))));
                }
            });
            PRELOADS.with(|preloads| preloads.borrow_mut().insert(key, buffer));
            let sink = match crate::target::page_of(s) {
                Ok(page) => crate::resource_timing::timed_sink(
                    &page,
                    crate::resource_timing::Initiator::Navigation,
                    &request.url,
                    false,
                    sink,
                ),
                Err(_) => sink,
            };
            job.net.fetch_with_id(job.net.next_request_id(), request, sink);
            true
        });
        Ok(s.boolean(started))
    })?;
    native.set_atom("startPreload", start_preload.value())?;
    let p = poster.clone();
    let activity_fn = s.function("eventActivity", move |s, _, a| {
        let delta = a.get(0).to_number()? as i32;
        p(Box::new(move || deliver(version, SwUp::EventActivity(delta))));
        Ok(s.undefined())
    })?;
    native.set_atom("eventActivity", activity_fn.value())?;
    let has_fetch = s.function("hasFetchHandler", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let has = page.window_target().is_some_and(|window| page.dom.try_borrow().is_ok_and(|dom| dom.has_listener_for(window, "fetch")));
        Ok(s.boolean(has))
    })?;
    native.set_atom("hasFetchHandler", has_fetch.value())?;
    let passthrough = s.function("passthrough", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        if let Some(mut job) = PENDING.with(|p| p.borrow_mut().remove(&key)) {
            // Dropped undispatched: the request goes to the network. In a race the network
            // request is already running: the worker only gives up its side.
            if let Some(race) = job.race.take() {
                job.request.take();
                job.sink.take();
                race.worker_passes();
            }
            job.dispatched = false;
        }
        Ok(s.undefined())
    })?;
    native.set_atom("passthrough", passthrough.value())?;
    let fail = s.function("failFetch", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        if let Some(mut job) = PENDING.with(|p| p.borrow_mut().remove(&key)) {
            let reason = a.get(1).to_string().unwrap_or_default();
            job.request.take();
            if let Some(mut sink) = job.sink.take() {
                sink(ResponseEvent::Failed(NetError::Other(format!("The service worker's response failed: {reason}"))));
            }
        }
        Ok(s.undefined())
    })?;
    native.set_atom("failFetch", fail.value())?;
    let mark_fetch_start = s.function("markFetchStart", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        PENDING.with(|p| {
            if let Some(job) = p.borrow().get(&key) {
                let mut rt = job.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
                rt.fetch_start = Some(std::time::Instant::now());
            }
        });
        Ok(s.undefined())
    })?;
    native.set_atom("markFetchStart", mark_fetch_start.value())?;
    native.set_atom(
        "makeContentIndex",
        crate::navigator_extras::member(s, &crate::target::page_of(s)?, "makeContentIndex")?,
    )?;
    native.set_atom(
        "makePushManager",
        crate::navigator_extras::member(s, &crate::target::page_of(s)?, "makePushManager")?,
    )?;
    let info = s.object();
    info.set_atom("scope", s.string(&start.scope))?;
    info.set_atom("scriptURL", s.string(&start.script_url))?;
    info.set_atom("updateViaCache", s.string(&start.update_via_cache))?;
    info.set_atom("registrationId", s.number(start.registration as f64))?;
    info.set_atom("versionId", s.number(start.version as f64))?;
    info.set_atom("registration", s.string(&start.registration_state))?;
    let roots = (Persistent::new(s, native.value()), Persistent::new(s, info.value()));
    let factory =
        s.eval(include_str!("service_worker_scope.js"), Some("pyro://internal/service-worker-scope.js"), 1)?;
    let factory = factory.as_object().ok_or_else(|| JsError::Type("service worker glue".into()))?;
    let glue = factory.call(None, &[roots.0.get(s), roots.1.get(s)])?;
    GLUE.with(|g| *g.borrow_mut() = Some(Persistent::new(s, glue)));
    // `URL.createObjectURL()` / `revokeObjectURL()` are `[Exposed=(Window,DedicatedWorker,SharedWorker)]`: a service
    // worker has no blob URL store of its own to put them in or take them from (File API).
    s.eval(
        "delete URL.createObjectURL; delete URL.revokeObjectURL;",
        Some("pyro://internal/service-worker-url.js"),
        1,
    )?;
    Ok(())
}

/// The request a navigation preload sends for `navigation` (the navigation's own, as the page
/// sent it): "Handle Fetch" adds `Service-Worker-Navigation-Preload` (the registration's header
/// value, a ByteString); the redirect mode is manual, so a redirect is the preload response
/// (an opaque-redirect one) and not followed. Chrome's navigations carry
/// `Upgrade-Insecure-Requests`, which the preload then does too. `None` for a value that is not
/// a header value.
fn preload_request(navigation: &Request, header: &str) -> Option<Request> {
    let bytes: Vec<u8> = header.chars().map(|c| c as u32 as u8).collect();
    let value = HeaderValue::from_bytes(&bytes).ok()?;
    let mut request = navigation.clone();
    request.headers.insert(HeaderName::from_static("service-worker-navigation-preload"), value);
    request.headers.insert(HeaderName::from_static("upgrade-insecure-requests"), HeaderValue::from_static("1"));
    request.redirect = pyro_net::RedirectMode::Manual;
    Some(request)
}

fn buffer_to_response<'s>(
    s: &Scope<'s>,
    buffer: &Arc<Mutex<PreloadBuffer>>,
    label: &str,
) -> Result<Value<'s>, String> {
    let (head, body, done) = {
        let mut buffer = buffer.lock().unwrap_or_else(PoisonError::into_inner);
        (buffer.head.take(), std::mem::take(&mut buffer.body), buffer.done.take())
    };
    let (Some(head), Some(_)) = (head, done.clone()) else {
        return Err(match done {
            Some(Err(error)) => format!("The service worker {label} request failed with network error: {error}"),
            _ => format!("The service worker {label} request failed with network error: no response"),
        });
    };
    let kind = match head.kind {
        ResponseKind::Basic => "basic",
        ResponseKind::Cors => "cors",
        ResponseKind::Opaque => "opaque",
        ResponseKind::OpaqueRedirect => "opaqueredirect",
    };
    // What script sees of the response: no cookies, and nothing of an opaque one's headers.
    let internal_headers: Vec<(String, String)> = head
        .headers
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "set-cookie" | "set-cookie2"))
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().iter().map(|b| char::from(*b)).collect()))
        .collect();
    let headers: Vec<(String, String)> = if matches!(head.kind, ResponseKind::Opaque | ResponseKind::OpaqueRedirect) {
        Vec::new()
    } else {
        internal_headers.clone()
    };
    let body = (!matches!(head.kind, ResponseKind::OpaqueRedirect) || !body.is_empty()).then_some(body);
    let internal_head = (head.kind == ResponseKind::OpaqueRedirect).then_some((head.status.as_u16(), internal_headers));
    let corp = head.headers.get("cross-origin-resource-policy").and_then(|v| v.to_str().ok()).map(str::to_owned);
    crate::response::stored_with_internal_head(
        s,
        corp.as_deref(),
        kind,
        head.url.as_str(),
        head.status.as_u16(),
        head.status_text.clone(),
        headers,
        head.redirected,
        head.timing.timing_allow_failed,
        body,
        internal_head.as_ref(),
        None,
    )
    .map_err(|_| format!("The service worker {label} response could not be made"))
}

/// The navigation preload request of job `key` ended (the browser thread told the worker): its
/// `Response` (a network error rejects `preloadResponse`) goes to the glue.
pub(crate) fn preload_ready(s: &Scope<'_>, key: u64) {
    let Some(buffer) = PRELOADS.with(|p| p.borrow_mut().remove(&key)) else { return };
    match buffer_to_response(s, &buffer, "navigation preload") {
        Ok(response) => call(s, "preloadDone", &[s.number(key as f64), response]),
        Err(message) => call(s, "preloadFailed", &[s.number(key as f64), s.string(&message)]),
    }
}

/// The race network request of job `key` ended: if the handler called `fetch(event.request)`,
/// settle its promise with the shared network response (otherwise clean up if not waiting).
pub(crate) fn race_ready(s: &Scope<'_>, key: u64) {
    let waiting = RACE_WAITERS.with(|rw| rw.borrow_mut().remove(&key));
    if !waiting {
        return;
    }
    let Some(buffer) = RACE_BUFFERS.with(|p| p.borrow_mut().remove(&key)) else {
        call(s, "raceFailed", &[s.number(key as f64), s.string("The service worker race network request failed")]);
        return;
    };
    match buffer_to_response(s, &buffer, "race network") {
        Ok(response) => call(s, "raceDone", &[s.number(key as f64), response]),
        Err(message) => call(s, "raceFailed", &[s.number(key as f64), s.string(&message)]),
    }
}

/// The page aborted an intercepted `fetch()` whose `FetchEvent` may still be in flight:
/// abort `FetchEvent.request.signal` with the serialized abort reason and cancel streaming if
/// headers already went out.
pub(crate) fn abort_fetch(s: &Scope<'_>, request_id: u64, reason: &crate::structured_clone::WireMessage) {
    if let Some(sig) = FETCH_SIGNALS.with(|m| m.borrow_mut().remove(&request_id)) {
        let reason_val = crate::structured_clone::decode_with_ports(s, reason)
            .map(|(v, _)| v)
            .unwrap_or_else(|_| JsError::dom("AbortError", "Fetch aborted").to_value(s));
        if let Some(sig_data) = s.unwrap::<crate::abort::AbortSignal>(sig.get(s)) {
            sig_data.abort(s, reason_val);
        }
    }
    let cancel_key = PENDING.with(|p| {
        p.borrow()
            .iter()
            .find(|(_, job)| job.id.0 == request_id && job.head_sent)
            .map(|(k, _)| *k)
    });
    if let Some(key) = cancel_key {
        fetch_cancelled(s, key);
    }
}

/// The page cancelled the response job `key` streams: the job goes (its sink hears an abort) and
/// the glue cancels the body's reader.
pub(crate) fn fetch_cancelled(s: &Scope<'_>, key: u64) {
    let removed = PENDING.with(|p| p.borrow_mut().remove(&key));
    if let Some(mut job) = removed {
        if let Some(mut sink) = job.sink.take() {
            sink(ResponseEvent::Failed(NetError::Aborted));
        }
    }
    call(s, "cancelFetch", &[s.number(key as f64)]);
}

/// What `respondWith` may answer with `response`, read from its native state now: a TypeError for a
/// value that is not a Response, a network error, or one whose body was used. The glue's earlier
/// `respondCheck` only picks the error early; this is the decision.
fn respond_state(s: &Scope<'_>, response: Value<'_>) -> JsResult<crate::response::RespondInfo> {
    match crate::response::respond_check(s, response) {
        "not-response" => Err(JsError::Type("respondWith() was given a value that is not a Response".into())),
        "error" => Err(JsError::Type("respondWith() was given a network error".into())),
        "used" => Err(JsError::Type("respondWith() was given a Response whose body was used".into())),
        _ => crate::response::respond_info(s, response)
            .ok_or_else(|| JsError::Type("respondWith() was given a value that is not a Response".into())),
    }
}

/// The opaque response's bytes arrived (or failed): the page's answer is its head, the bytes, the
/// end ([`respond_head`], `respondChunk`, `respondEnd`). A job that is gone (the page cancelled, the
/// worker stopped) has nothing to answer.
fn relay_opaque(
    key: u64,
    version: u64,
    poster: &RemotePoster,
    info: &crate::response::RespondInfo,
    result: JsResult<Option<Vec<Bytes>>>,
) {
    let Some(mut job) = PENDING.with(|p| p.borrow_mut().remove(&key)) else { return };
    let chunks = match result {
        Ok(chunks) => chunks.unwrap_or_default(),
        Err(error) => {
            job.request.take();
            if let Some(mut sink) = job.sink.take() {
                sink(ResponseEvent::Failed(NetError::Other(format!("The service worker's response failed: {error}"))));
            }
            return;
        }
    };
    if !respond_head(&mut job, info, true, version, poster) {
        return;
    }
    let poster = poster.clone();
    job.net.on_cancel(job.id, Box::new(move || poster(Box::new(move || deliver(version, SwUp::CancelFetch(key))))));
    for bytes in chunks.into_iter().filter(|b| !b.is_empty()) {
        job.sent += bytes.len() as u64;
        if let Some(sink) = job.sink.as_mut() {
            sink(ResponseEvent::Data(bytes));
        }
    }
    let len = job.sent;
    if let Some(mut sink) = job.sink.take() {
        sink(ResponseEvent::Finished { encoded_len: len, decoded_len: len });
    }
}

/// The head of the `respondWith` response, as the network would have given it (`info`: the
/// Response's own type, status, status text, header list and URL). `true`: it went to the sink and
/// the job awaits `respondChunk`/`respondEnd`; `false`: refused (the request failed) or no longer there.
fn respond_head(
    job: &mut FetchJob,
    info: &crate::response::RespondInfo,
    relay: bool,
    version: u64,
    poster: &RemotePoster,
) -> bool {
    let (Some(request), Some(mut sink)) = (job.request.take(), job.sink.take()) else { return false };
    let fail = |mut sink: ResponseSink, reason: &str| {
        sink(ResponseEvent::Failed(NetError::Other(format!("The service worker's response failed: {reason}"))));
    };
    let mut kind = info.kind;
    // An opaque response's bytes only ever go on through the native relay, never with a head and a
    // body script streams.
    if info.opaque_with_bytes && !relay {
        fail(sink, "an opaque response's body is relayed natively");
        return false;
    }

    // Fetch's "handle fetch" checks: an opaque response only answers a no-cors
    // request, a CORS one not a same-origin request, an opaque redirect only a
    // manual-redirect one.
    let unsuitable = match kind {
        ResponseKind::Opaque => request.mode != pyro_net::RequestMode::NoCors,
        ResponseKind::Cors => request.mode == pyro_net::RequestMode::SameOrigin,
        ResponseKind::OpaqueRedirect => request.redirect != pyro_net::RedirectMode::Manual,
        ResponseKind::Basic => false,
    };
    if unsuitable {
        fail(sink, "its type does not suit the request's mode");
        return false;
    }
    if kind == ResponseKind::Opaque
        && matches!(info.internal_status, 206 | 416)
        && !request.headers.contains_key(pyro_net::http::header::RANGE)
    {
        fail(sink, "an opaque partial/416 response cannot answer a request without a Range header");
        return false;
    }
    let status = match (StatusCode::from_u16(info.status), kind) {
        // An opaque-redirect response keeps its redirect's own status: the
        // navigation it answers follows the redirect it names.
        (Ok(status), ResponseKind::OpaqueRedirect) if status.is_redirection() => status,
        (_, ResponseKind::Opaque | ResponseKind::OpaqueRedirect) => StatusCode::OK,
        (Ok(status), _) => status,
        (Err(_), _) => {
            fail(sink, "invalid status");
            return false;
        }
    };
    // Fetch "handle fetch": a redirected response does not answer a request whose redirect mode is
    // not "follow" (a navigation's is "manual"): its URL list has more than one entry.
    if info.redirected && request.redirect != pyro_net::RedirectMode::Follow {
        fail(sink, "a redirected response was used for a request whose redirect mode is not 'follow'");
        return false;
    }
    let navigation = request.mode == pyro_net::RequestMode::Navigate;
    // A navigation judges the internal response's header list; every other request sees the one
    // script can see.
    let listed = match (&info.internal_headers, navigation) {
        (Some(internal), true) => internal,
        _ => &info.headers,
    };
    let mut headers = HeaderMap::new();
    for (name, value) in listed {
        if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) {
            headers.append(name, value);
        }
    }
    let mut url = Some(info.url.as_str()).filter(|u| !u.is_empty()).and_then(|u| pyro_net::Url::parse(u).ok());
    // Fetch "main fetch": a non-navigation redirect response returned by a service worker
    // (such as `Response.redirect(...)` or a synthetic 301/302/303/307/308 + `Location`) must be
    // handled according to `request.redirect` (error -> fail, manual -> opaqueredirect, follow -> hop).
    let locations: Vec<&[u8]> = if !navigation
        && kind != ResponseKind::OpaqueRedirect
        && matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
    {
        headers.get_all(pyro_net::http::header::LOCATION).iter().map(|v| v.as_bytes()).collect()
    } else {
        Vec::new()
    };
    let mut redirected = info.redirected;
    if !locations.is_empty() {
        match request.redirect {
            pyro_net::RedirectMode::Error => {
                fail(sink, "cannot follow redirect with redirect mode 'error'");
                return false;
            }
            pyro_net::RedirectMode::Manual => {
                kind = ResponseKind::OpaqueRedirect;
                headers.clear();
                redirected = false;
            }
            pyro_net::RedirectMode::Follow => {
                if locations.len() != 1 {
                    fail(sink, "redirect response has multiple Location headers");
                    return false;
                }
                let Ok(loc_str) = std::str::from_utf8(locations[0]) else {
                    fail(sink, "redirect response has non-UTF-8 Location header");
                    return false;
                };
                let parsed = match url.as_ref() {
                    Some(base) => base.join(loc_str.trim()),
                    None => pyro_net::Url::parse(loc_str.trim()),
                };
                let Ok(mut next_url) = parsed else {
                    fail(sink, "redirect response has an invalid Location header");
                    return false;
                };
                if next_url.fragment().is_none() && request.url.fragment().is_some() {
                    next_url.set_fragment(request.url.fragment());
                }
                if !matches!(next_url.scheme(), "http" | "https") {
                    fail(sink, "cannot redirect to non-HTTP(S) URL");
                    return false;
                }
                if job.redirect_count >= 20 {
                    fail(sink, "too many redirects");
                    return false;
                }
                if request.csp.as_ref().is_some_and(|csp| !csp.allows_redirect(&next_url)) {
                    sink(ResponseEvent::Failed(NetError::Blocked(pyro_net::csp::BLOCKED_BY_CSP.into())));
                    return false;
                }
                let mut next_req = request.clone();
                let downgrade_to_get = (matches!(status.as_u16(), 301 | 302)
                    && next_req.method == pyro_net::http::Method::POST)
                    || (status.as_u16() == 303
                        && !matches!(
                            next_req.method,
                            pyro_net::http::Method::GET | pyro_net::http::Method::HEAD
                        ));
                if downgrade_to_get {
                    next_req.method = pyro_net::http::Method::GET;
                    next_req.body = None;
                    next_req.blob = None;
                    next_req.body_from_stream = false;
                    for name in [
                        pyro_net::http::header::CONTENT_TYPE,
                        pyro_net::http::header::CONTENT_LENGTH,
                        pyro_net::http::header::CONTENT_ENCODING,
                        pyro_net::http::header::CONTENT_LANGUAGE,
                        pyro_net::http::header::CONTENT_LOCATION,
                    ] {
                        next_req.headers.remove(name);
                    }
                } else if next_req.body_from_stream {
                    fail(sink, "cannot redirect request with stream body");
                    return false;
                }
                next_req.record_hop_site();
                if next_url.origin() != request.url.origin() {
                    if next_req.mode == pyro_net::RequestMode::SameOrigin {
                        fail(sink, "cannot redirect same-origin request cross-origin");
                        return false;
                    }
                    if next_req.mode == pyro_net::RequestMode::Cors
                        || !matches!(next_req.method, pyro_net::http::Method::GET | pyro_net::http::Method::HEAD)
                    {
                        next_req.origin = Some("null".to_owned());
                    }
                    next_req.headers.remove(pyro_net::http::header::AUTHORIZATION);
                    next_req.headers.remove(pyro_net::http::header::COOKIE);
                }
                next_req.url = next_url;
                let wrapped_sink: ResponseSink = Box::new(move |event| match event {
                    ResponseEvent::Response(mut head) => {
                        head.redirected = true;
                        sink(ResponseEvent::Response(head));
                    }
                    other => sink(other),
                });
                let client_id = job.client_id.clone();
                let resulting_client_id = job.resulting_client_id.clone();
                let net = job.net.clone();
                let id = job.id;
                let redirect_count = job.redirect_count + 1;
                poster(Box::new(move || {
                    deliver(
                        version,
                        SwUp::FollowRedirect {
                            client_id,
                            resulting_client_id,
                            net,
                            id,
                            request: next_req,
                            sink: wrapped_sink,
                            redirect_count,
                        },
                    );
                }));
                return false;
            }
        }
    }
    // An opaque response hides its headers and URL from script; the ones it came with decide the
    // check below. A response a script made (no source) has neither and is the worker's own.
    let mut checked = url.clone();
    let mut report_first_url: Option<pyro_net::Url> = None;
    if let Some((corp, source_url, first_url)) = info.source.as_ref().filter(|_| kind == ResponseKind::Opaque) {
        if let Some(value) = corp.as_deref().and_then(|c| HeaderValue::from_str(c).ok()) {
            headers.insert(HeaderName::from_static("cross-origin-resource-policy"), value);
        }
        checked = pyro_net::Url::parse(source_url).ok();
        report_first_url = first_url
            .as_deref()
            .and_then(|u| pyro_net::Url::parse(u).ok())
            .or_else(|| checked.clone());
    } else if let Some((_, source_url, first_url)) = info.source.as_ref() {
        report_first_url = first_url
            .as_deref()
            .and_then(|u| pyro_net::Url::parse(u).ok())
            .or_else(|| pyro_net::Url::parse(source_url).ok());
    }
    // Fetch "main fetch": a service worker response whose URL differs from the request's must pass
    // the request's CSP check (as a redirect, ignoring path components), and a no-cors request's
    // response goes through the cross-origin resource policy check whatever made it.
    if let Some(url) = &checked {
        if url != &request.url && request.csp.as_ref().is_some_and(|csp| !csp.allows_redirect(url)) {
            sink(ResponseEvent::Failed(NetError::Blocked(pyro_net::csp::BLOCKED_BY_CSP.into())));
            return false;
        }
        // HTML COEP/DIP `credentialless`: an opaque response loaded with credentials (e.g. by an
        // `unsafe-none` service worker) must still satisfy `Cross-Origin-Resource-Policy`.
        let credentialless_upgrade = kind == ResponseKind::Opaque
            && !info.credentialless_opaque
            && request.defaults.embedder_policy == pyro_net::EmbedderPolicy::Credentialless;
        let corp_request = if credentialless_upgrade || (report_first_url.is_some() && request.defaults.corp_report.is_some()) {
            let mut adjusted = request.clone();
            if credentialless_upgrade {
                adjusted.defaults.embedder_policy = pyro_net::EmbedderPolicy::RequireCorp;
            }
            if let (Some(first), Some(report)) = (report_first_url, adjusted.defaults.corp_report.as_mut()) {
                report.first_url = Some(first);
            }
            Some(adjusted)
        } else {
            None
        };
        if let Err(error) = pyro_net::client::corp_check(corp_request.as_ref().unwrap_or(&request), url, &headers) {
            sink(ResponseEvent::Failed(error));
            return false;
        }
    }
    // A navigation's document is at the request's URL, whatever URL list the worker's response has
    // (a script's, a cache's, a same-origin network response's, a redirected one's): the URL, the base
    // URL and the origin of the document are the ones it was asked for (Chrome).
    // (An opaque redirect is not a document: its own URL is what its `Location` is relative to.)
    if navigation && kind != ResponseKind::OpaqueRedirect {
        url = None;
    }
    let (mut mime, mut charset) = headers
        .get(pyro_net::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(pyro_net::parse_content_type)
        .unwrap_or_default();
    let mut multipart_boundary = pyro_net::extract_mime_boundary(&headers);
    // A navigation's document (and an opaque subresource's MIME check) uses the internal response's MIME.
    if navigation || kind == ResponseKind::Opaque {
        if let Some((internal_mime, internal_charset)) = &info.internal_mime {
            mime = internal_mime.clone();
            charset = internal_charset.clone();
        }
        if multipart_boundary.is_none() {
            if let Some(internal) = &info.internal_headers {
                multipart_boundary = internal
                    .iter()
                    .filter(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                    .filter_map(|(_, v)| pyro_net::parse_content_type_boundary(v))
                    .last();
            }
        }
    }
    // Timing-Allow-Origin check for filtered (opaque / CORS) responses returned by a service worker.
    let mut timing = pyro_net::NetTiming { response_start: Some(std::time::Instant::now()), ..Default::default() };
    if matches!(kind, ResponseKind::Opaque | ResponseKind::Cors) {
        let mut internal_map = HeaderMap::new();
        let tao_headers = if let Some(internal) = &info.internal_headers {
            for (name, value) in internal {
                if let (Ok(n), Ok(v)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) {
                    internal_map.append(n, v);
                }
            }
            &internal_map
        } else {
            &headers
        };
        let check_url = checked.as_ref().unwrap_or(&request.url);
        let req_origin = request.timing_origin.as_deref().or(request.origin.as_deref()).unwrap_or("null");
        let tao_ok = !info.timing_allow_failed && pyro_net::timing_allowed(check_url, tao_headers, req_origin);
        timing.timing_allow_checked = true;
        timing.timing_allow_failed = !tao_ok;
        if tao_ok && kind == ResponseKind::Opaque {
            for value in internal_map.get_all("server-timing") {
                headers.append(HeaderName::from_static("server-timing"), value.clone());
            }
        }
    } else if kind == ResponseKind::Basic {
        timing.timing_allow_checked = true;
        timing.timing_allow_failed = false;
    }
    let mut final_url = url.unwrap_or_else(|| request.url.clone());
    // Fetch "main fetch" step 21: if response's URL's fragment is null, set it to request's current URL's fragment.
    if final_url.fragment().is_none() && request.url.fragment().is_some() {
        final_url.set_fragment(request.url.fragment());
    }
    let head = ResponseHead {
        url: final_url,
        status,
        status_text: info.status_text.clone(),
        headers,
        mime,
        charset,
        multipart_boundary,
        redirected,
        from_cache: false,
        from_prefetch_cache: false,
        kind,
        remote_addr: None,
        protocol: pyro_net::http::Version::HTTP_11,
        // Made by the worker, not the network: no connection phases, and the head is the
        // response's start (Resource Timing: a delay in the handler shows at `responseStart`).
        timing,
    };
    sink(ResponseEvent::Response(head));
    job.sink = Some(sink);
    job.head_sent = true;
    true
}

/// Moves this worker's own `state` (the browser thread's lifecycle step).
pub(crate) fn extendable_event<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    glue(s)?.get_atom("ExtendableEvent")
}

/// Fire a functional event in the active worker, using the same extension
/// and lifetime-promise machinery as its install/activate events.
pub(crate) fn cookie_change(s: &Scope<'_>, page: &Rc<PageDom>, changes: &[pyro_net::cookies::CookieChange]) {
    match crate::cookie_store::events::cookie_event(s, page, true, changes) {
        Ok(event) => call_event(s, "dispatchCookieChange", &[event]),
        Err(err) => s.report_exception(&err),
    }
}

/// The registration's new snapshot (see `Registration::notify_versions`): this realm's
/// `self.registration` slots, the `statechange` of the workers that moved, and `updatefound`.
pub(crate) fn registration_state(s: &Scope<'_>, json: &str, update_found: bool) {
    call(s, "registrationState", &[s.string(json), s.boolean(update_found)]);
}

pub(crate) fn lifecycle(s: &Scope<'_>, kind: Lifecycle) {
    call_event(s, if kind == Lifecycle::Install { "install" } else { "activate" }, &[]);
}

pub(crate) fn background_fetch_event(s: &Scope<'_>, payload: crate::service_worker::BgFetchEventPayload) {
    let build = (|| -> JsResult<(Value<'_>, Value<'_>)> {
        let meta = s.object();
        meta.set_atom("regId", s.number(payload.reg_id as f64))?;
        meta.set_atom("id", s.string(&payload.id))?;
        meta.set_atom("eventType", s.string(&payload.event_type))?;
        meta.set_atom("uploadTotal", s.number(payload.upload_total as f64))?;
        meta.set_atom("uploaded", s.number(payload.uploaded as f64))?;
        meta.set_atom("downloadTotal", s.number(payload.download_total as f64))?;
        meta.set_atom("downloaded", s.number(payload.downloaded as f64))?;
        meta.set_atom("result", s.string(&payload.result))?;
        meta.set_atom("failureReason", s.string(&payload.failure_reason))?;

        fn make_headers<'a>(s: &Scope<'a>, pairs: &[(String, String)]) -> JsResult<Value<'a>> {
            let mut list = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let p = s.array(&[s.string(k), s.string(v)])?;
                list.push(p.value());
            }
            Ok(s.array(&list)?.value())
        }

        let mut recs = Vec::with_capacity(payload.records.len());
        for rec in &payload.records {
            let item = s.object();
            item.set_atom("reqUrl", s.string(&rec.req_url))?;
            item.set_atom("reqMethod", s.string(&rec.req_method))?;
            item.set_atom("reqHeaders", make_headers(s, &rec.req_headers)?)?;
            let req_body = match &rec.req_body {
                Some(bytes) => crate::encoding::uint8_array(s, bytes)?,
                None => s.null(),
            };
            item.set_atom("reqBody", req_body)?;
            item.set_atom("ok", s.boolean(rec.ok))?;
            item.set_atom("aborted", s.boolean(rec.aborted))?;
            item.set_atom("resUrl", s.string(&rec.res_url))?;
            item.set_atom("resStatus", s.number(f64::from(rec.res_status)))?;
            item.set_atom("resStatusText", s.string(&rec.res_status_text))?;
            item.set_atom("resKind", s.string(&rec.res_kind))?;
            item.set_atom("resHeaders", make_headers(s, &rec.res_headers)?)?;
            item.set_atom("resBody", crate::encoding::uint8_array(s, &rec.res_body)?)?;
            recs.push(item.value());
        }
        Ok((meta.value(), s.array(&recs)?.value()))
    })();
    match build {
        Ok((meta, recs)) => call_event(s, "dispatchBackgroundFetch", &[meta, recs]),
        Err(err) => s.report_exception(&err),
    }
}

pub(crate) fn reply(s: &Scope<'_>, id: u64, result: Result<String, (String, String)>) {
    QUERIES.with(|q| q.set(q.get().saturating_sub(1)));
    match result {
        Ok(json) => call(s, "reply", &[s.number(id as f64), s.boolean(true), s.string(&json)]),
        Err((name, message)) => call(
            s,
            "reply",
            &[s.number(id as f64), s.boolean(false), s.undefined(), s.string(&name), s.string(&message)],
        ),
    }
}

pub(crate) fn reply_notifications(
    s: &Scope<'_>,
    id: u64,
    items: &[crate::service_worker::NotificationItem],
) {
    QUERIES.with(|q| q.set(q.get().saturating_sub(1)));
    match crate::service_worker::notifications_to_js(s, items) {
        Ok(arr) => call(s, "replyValue", &[s.number(id as f64), arr]),
        Err(err) => call(
            s,
            "reply",
            &[
                s.number(id as f64),
                s.boolean(false),
                s.undefined(),
                s.string("DataCloneError"),
                s.string(&err.to_string()),
            ],
        ),
    }
}

/// A message to this worker. An absent client description denotes a
/// message posted by the service worker to itself.
pub(crate) fn message(
    s: &Scope<'_>,
    message: &crate::structured_clone::WireMessage,
    client: Option<&str>,
    origin_key: &str,
) {
    let source = client.and_then(|json| s.parse_json(json)).unwrap_or_else(|| s.null());
    let origin = s.string(crate::event::serialize_message_origin(origin_key));
    let key = s.string(origin_key);
    match crate::structured_clone::decode_with_ports(s, message) {
        Ok((data, ports)) => call_event(
            s,
            "dispatchMessage",
            &[data, ports.map_or_else(|| s.undefined(), |p| p.value()), source, origin, key],
        ),
        Err(JsError::Terminated) => {}
        Err(_) => call_event(s, "dispatchMessageError", &[source, origin, key]),
    }
}

fn mode_name(mode: pyro_net::RequestMode) -> &'static str {
    match mode {
        pyro_net::RequestMode::Navigate => "navigate",
        pyro_net::RequestMode::SameOrigin => "same-origin",
        pyro_net::RequestMode::NoCors => "no-cors",
        pyro_net::RequestMode::Cors => "cors",
    }
}

fn credentials_name(credentials: pyro_net::Credentials) -> &'static str {
    match credentials {
        pyro_net::Credentials::Omit => "omit",
        pyro_net::Credentials::SameOrigin => "same-origin",
        pyro_net::Credentials::Include => "include",
    }
}

fn cache_name(cache: pyro_net::CacheMode) -> &'static str {
    match cache {
        pyro_net::CacheMode::Default => "default",
        pyro_net::CacheMode::NoStore => "no-store",
        pyro_net::CacheMode::Reload => "reload",
        pyro_net::CacheMode::NoCache => "no-cache",
        pyro_net::CacheMode::ForceCache => "force-cache",
        pyro_net::CacheMode::OnlyIfCached => "only-if-cached",
    }
}

fn redirect_name(redirect: pyro_net::RedirectMode) -> &'static str {
    match redirect {
        pyro_net::RedirectMode::Follow => "follow",
        pyro_net::RedirectMode::Error => "error",
        pyro_net::RedirectMode::Manual => "manual",
    }
}

fn destination_name(destination: pyro_net::Destination) -> &'static str {
    if destination == pyro_net::Destination::CompressionDictionary {
        return "compression-dictionary";
    }
    match pyro_net::referrer::fetch_dest(destination) {
        "empty" => "",
        other => other,
    }
}

/// Fires a `fetch` event for `job`.
pub(crate) fn fetch(s: &Scope<'_>, mut job: FetchJob) {
    let Some(request) = job.request.as_ref() else { return };
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|(n, v)| (n.as_str().to_owned(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();
    // Fetch's "http-network-or-cache fetch" adds `Accept` before the network sees the request; the
    // worker's `Request` has the headers the page's request carries on its way, it included.
    if !request.headers.contains_key(pyro_net::http::header::ACCEPT) {
        headers.push(("accept".to_owned(), pyro_net::client::default_accept(request.destination).to_owned()));
    }
    let intercepted = crate::request::Intercepted {
        method: request.method.as_str().to_owned(),
        url: request.url.to_string(),
        mode: mode_name(request.mode),
        credentials: credentials_name(request.credentials),
        cache: cache_name(request.cache),
        redirect: redirect_name(request.redirect),
        // Fetch "main fetch" sets the request's referrer to the one its policy determines before a
        // service worker sees it (an `origin` policy: the origin only; `no-referrer`: none).
        referrer: request
            .referrer
            .as_ref()
            .and_then(|r| pyro_net::referrer::referrer_for(r, &request.url, request.referrer_policy))
            .unwrap_or_else(|| "no-referrer".to_owned()),
        referrer_policy: request.referrer_policy.as_str().to_owned(),
        integrity: request.integrity.clone(),
        keepalive: request.keepalive,
        is_reload_navigation: request.is_reload_navigation,
        is_history_navigation: request.is_history_navigation,
        destination: if request.destination == pyro_net::Destination::Iframe && request.is_frame_element {
            "frame"
        } else {
            destination_name(request.destination)
        },
        origin: request.origin.clone(),
        initiator_origin: request.initiator_origin.clone(),
        initial_site: request.initial_site,
        origin_tainted: request.origin_tainted,
        headers,
        body: request.body.clone(),
    };
    let request_id = job.id.0;
    let value = match crate::request::intercepted(s, intercepted) {
        Ok(value) => value,
        // The job drops undispatched: the request goes to the network.
        Err(_) => return,
    };
    if let Some(req_data) = s.unwrap::<crate::request::Request>(value) {
        if let Some(sig) = req_data.signal(s) {
            FETCH_SIGNALS.with(|m| m.borrow_mut().insert(request_id, Persistent::new(s, sig)));
        }
    }
    let is_navigation = request.mode == pyro_net::RequestMode::Navigate;
    let body_from_stream = request.body_from_stream;
    let preload = job.preload.clone();
    {
        let mut rt = job.router_timing.lock().unwrap_or_else(PoisonError::into_inner);
        if rt.fetch_start.is_none() {
            rt.fetch_start = Some(std::time::Instant::now());
        }
    }
    let key = next_key();
    let (client, resulting) = (job.client_id.clone(), job.resulting_client_id.clone());
    job.dispatched = true;
    PENDING.with(|p| p.borrow_mut().insert(key, job));
    // The glue's `dispatchFetch(job)`; `preload` is for navigation preload (sw-3).
    let described = (|| {
        let job = s.object();
        job.set_atom("id", s.number(key as f64))?;
        job.set_atom("request", value)?;
        job.set_atom("bodyFromStream", s.boolean(body_from_stream))?;
        job.set_atom("clientId", s.string(&client))?;
        job.set_atom("resultingClientId", s.string(&resulting))?;
        job.set_atom("isNavigation", s.boolean(is_navigation))?;
        job.set_atom("preload", preload.map_or_else(|| s.null(), |header| s.string(&header)))?;
        Ok::<_, JsError>(job)
    })();
    match described {
        Ok(job) => call_event(s, "dispatchFetch", &[job.value()]),
        // As an undispatched job: dropped, the request goes to the network.
        Err(_) => {
            let removed = PENDING.with(|p| p.borrow_mut().remove(&key));
            if let Some(mut job) = removed {
                job.dispatched = false;
            }
        }
    }
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if GLUE.with(|g| g.borrow().is_some()) {
        return Some("service_worker_scope::GLUE");
    }
    if PENDING.with(|p| !p.borrow().is_empty()) {
        return Some("service_worker_scope::PENDING");
    }
    if FETCH_SIGNALS.with(|m| !m.borrow().is_empty()) {
        return Some("service_worker_scope::FETCH_SIGNALS");
    }
    if QUERIES.get() != 0 {
        return Some("service_worker_scope::QUERIES");
    }
    // Navigation preloads belong to a fetch job; `tear_down` drops them with the job table.
    drop(PRELOADS.with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(RACE_BUFFERS.with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(RACE_WAITERS.with(|p| std::mem::take(&mut *p.borrow_mut())));
    NEXT_KEY.set(1);
    None
}
