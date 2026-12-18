//! Service workers (Service Workers spec), the browser-thread side:
//! registrations, their worker versions and lifecycle, the clients they
//! control, and the routing of a controlled client's requests to its worker.
//! `service_worker_scope` is the side that runs on a worker's thread, and
//! `service_worker.js` the page's `navigator.serviceWorker`,
//! `ServiceWorkerRegistration` and `ServiceWorker`, made on a realm's first use
//! of one of them.
//!
//! State: each browser context ([`ContextServices`]) has a [`Registry`] of
//! registrations (in memory, at most `MAX_REGISTRATIONS` per context) and of
//! the documents that are its clients. A document is a client once it touched
//! the API or was created in scope of a registration with an active worker,
//! which then controls it. That check is the only work a navigation does, and
//! only in a context that has registrations.
//!
//! Lifecycle: `register()` validates the URLs (http(s), same origin, no
//! encoded slashes), fetches the script on the page's network (CDP sees it;
//! `Service-Worker: script`), checks its JavaScript MIME type and the scope
//! against the script's directory or its `Service-Worker-Allowed` header, and
//! starts a version: a thread with its own VM, as a dedicated worker's. Once
//! its script ran, the version is `installing` (`updatefound`, and the
//! `register()` promise resolves), gets `install`, becomes `installed`
//! (`waiting`), and is activated when nothing is controlled by the previous
//! active worker or it called `skipWaiting()`: `activating`, `activate`, then
//! `activated`. A redundant version's thread is stopped. `clients.claim()`
//! makes the in-scope clients controlled (`controllerchange`). `update()`
//! fetches the script again and starts a new version only if it changed.
//! `unregister()` removes the registration at once; its versions go when no
//! client is controlled by them any more. In a context that blocks service
//! workers (Playwright's `serviceWorkers: 'block'`), `register()` registers
//! nothing and resolves with undefined.
//!
//! Requests: [`route`] is what `fetch()` and asynchronous XHR call instead of
//! the network, and [`subresource_route`] what the loader asks for a
//! document's scripts, stylesheets, images and other loads. For a document
//! that no worker controls it costs one flag test. A controlled document's
//! http(s) requests become `fetch` events of its controller (see
//! `service_worker_scope`); synchronous XHR bypasses the worker, which may need
//! the blocked thread to answer. Navigations ([`navigation_route`]) go to the
//! active worker of the registration their URL matches, with the id of the
//! client they create reserved under the frame's id: the new document takes
//! it (`resultingClientId`).
//!
//! Messages: `ServiceWorker.postMessage` and `Client.postMessage` cross as
//! serialized messages in the cross-VM format of dedicated workers
//! (`structured_clone::encode_message`): CryptoKeys and Blobs cross, and the
//! transfer list takes ArrayBuffers, MessagePorts (sides of a `port_link`
//! pipe, as for dedicated workers) and streams (over such ports). At most
//! `MAX_QUEUED_BYTES` wait for a worker.
//!
//! Gaps (explicit): no persistence (registrations live as long as the
//! context); requests of workers a controlled page starts do not go through
//! the worker; no Push, Background Sync or
//! `Clients.openWindow`; a worker does not stop when idle;
//! `clients.matchAll` and `claim` see the context's documents that are
//! clients (above), not every document; templates of `serve --fork` refuse
//! registration (NotSupportedError).
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use pyro_js::{WeakRealm, JsError, JsResult, Object, Persistent, Scope, Value};
use pyro_net::cookies::SiteContext;
use pyro_net::{Destination, NetClient, Request, RequestId, RequestMode, ResponseEvent, ResponseSink};
use pyro_runtime::LoopHandle;
use rustc_hash::FxHashMap;

use crate::navigator_extras::{quote, ContextServices};
use crate::page::{FrameContainer, PageDom};
use crate::service_worker_scope::{FetchJob, ServiceStart};
use crate::structured_clone::WireMessage;
use crate::window::WindowHost;
use crate::worker::{Shared, MAX_QUEUED_BYTES};
use crate::worker_scope::{WorkerLoop, WorkerStart};

/// Registrations one browser context may hold.
pub(crate) const MAX_REGISTRATIONS: usize = 32;
/// Register jobs that may wait for one registration's update.
const MAX_QUEUED_JOBS: usize = 16;
/// Navigations whose reserved client id waits for its document.
const MAX_RESERVED: usize = 64;
/// Live service worker versions of one browser thread (each is a thread).
pub(crate) const MAX_VERSIONS: usize = 64;
/// Largest service worker script.
const MAX_SCRIPT_BYTES: usize = 16 * 1024 * 1024;
/// Hidden property of the realm's navigator that holds the page module.
const KEY: &str = "lpServiceWorker";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_REGISTRY: AtomicU64 = AtomicU64::new(1);
static NEXT_WORKER_CONTAINER: AtomicU64 = AtomicU64::new(1);

struct PendingNavigate {
    frame_id: String,
    version_id: u64,
    query_id: u64,
    sw_origin: String,
}

thread_local! {
    /// This browser thread's live versions, for tasks their threads post back.
    static VERSIONS: RefCell<FxHashMap<u64, Weak<Version>>> = RefCell::default();
    /// Pending `WindowClient.navigate(url)` calls awaiting frame commit.
    static PENDING_NAVIGATES: RefCell<Vec<PendingNavigate>> = RefCell::default();
    /// Active SW-intercepted fetch requests by `RequestId.0` for abort propagation.
    static INFLIGHT_FETCHES: RefCell<FxHashMap<u64, Weak<Version>>> = RefCell::default();
    /// Messages posted to a reserved navigation client before its document commits.
    static PENDING_CLIENT_MESSAGES: RefCell<Vec<PendingClientMessage>> = RefCell::default();
    /// Worker-thread realm and PageDom for delivering `ServiceWorkerContainer` messages.
    static WORKER_SW_REALM: RefCell<Option<(pyro_js::WeakRealm, Weak<PageDom>)>> = const { RefCell::new(None) };
    /// Worker-thread routing context for `WorkerNavigator.serviceWorker` operations.
    static WORKER_SW_CONTEXT: RefCell<Option<WorkerSwContext>> = const { RefCell::new(None) };
    /// True once a worker's initial synchronous script evaluation finishes (`startMessages()`).
    static WORKER_SW_STARTED: Cell<bool> = const { Cell::new(false) };
    /// Browser-thread contexts indexed by `Registry::id`, for nested workers to register clients.
    static CONTEXTS: RefCell<FxHashMap<u64, Weak<ContextServices>>> = RefCell::default();
}

#[derive(Clone)]
struct WorkerSwContext {
    container_id: u64,
    browser_poster: crate::page::RemotePoster,
    worker_poster: Option<crate::page::RemotePoster>,
    registry_id: u64,
    url: String,
    origin: String,
    partition: Option<String>,
    site: SiteContext,
}

struct PendingClientMessage {
    client_id: String,
    origin: String,
    version_json: String,
    message: WireMessage,
    _queued: crate::service_worker_scope::Queued,
}

fn take_pending_client_messages(client_id: &str) -> Vec<PendingClientMessage> {
    PENDING_CLIENT_MESSAGES.with(|list| {
        let mut list = list.borrow_mut();
        let mut out = Vec::new();
        let mut i = 0;
        while i < list.len() {
            if list[i].client_id == client_id {
                out.push(list.remove(i));
            } else {
                i += 1;
            }
        }
        out
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lifecycle {
    Install,
    Activate,
}

/// A browser-thread request of a worker's script (`Clients`, `skipWaiting`, ...).
pub(crate) enum QueryKind {
    SkipWaiting,
    Claim,
    MatchAll { include_uncontrolled: bool, kind: String },
    Get(String),
    Unregister,
    Update,
    /// The registration's `NavigationPreloadManager`: `enable`, `disable`, `setHeaderValue` (with
    /// `value`) or `getState`.
    Preload { op: String, value: String },
    /// Persistent notifications on this registration (`showNotification`, `getNotifications`, `close`).
    ShowNotification {
        title: String,
        tag: String,
        options_json: String,
        data: Option<crate::structured_clone::WireMessage>,
    },
    GetNotifications { tag: String },
    CloseNotification(u64),
    ContentIndexAdd { id: String, json: String },
    ContentIndexDelete { id: String },
    ContentIndexGetAll,
    NavigateClient { client: String, url: String },
    Navigate { client_id: String, url: String },
}

pub(crate) struct BgFetchRecordPayload {
    pub req_url: String,
    pub req_method: String,
    pub req_headers: Vec<(String, String)>,
    pub req_body: Option<Vec<u8>>,
    pub ok: bool,
    pub aborted: bool,
    pub res_url: String,
    pub res_status: u16,
    pub res_status_text: String,
    pub res_kind: String,
    pub res_headers: Vec<(String, String)>,
    pub res_body: Vec<u8>,
}

pub(crate) struct BgFetchEventPayload {
    pub reg_id: u64,
    pub id: String,
    pub event_type: String,
    pub upload_total: u64,
    pub uploaded: u64,
    pub download_total: u64,
    pub downloaded: u64,
    pub result: String,
    pub failure_reason: String,
    pub records: Vec<BgFetchRecordPayload>,
}

/// What a worker's thread tells the browser thread.
pub(crate) enum SwUp {
    /// The script ran (`false`: it did not load or threw).
    Evaluated(bool),
    /// The `install`/`activate` event's lifetime promises settled.
    Done {
        kind: Lifecycle,
        ok: bool,
    },
    Query {
        id: u64,
        kind: QueryKind,
    },
    /// The page cancelled the response a `fetch` event streams (the worker's job key).
    CancelFetch(u64),
    /// The navigation preload request of the worker's job `key` ended.
    PreloadDone(u64),
    /// The race network request of the worker's job `key` ended.
    RaceDone(u64),
    /// Non-lifecycle extendable event `waitUntil` activity (+1/-1).
    EventActivity(i32),
    /// A `fetch` event answered with a redirect while `request.redirect == Follow`: dispatch next hop.
    FollowRedirect {
        client_id: String,
        resulting_client_id: String,
        net: NetClient,
        id: RequestId,
        request: Request,
        sink: ResponseSink,
        redirect_count: u8,
    },
    /// An imported classic or module script fetched during installation/evaluation.
    ImportedScript {
        url: String,
        bytes: Bytes,
        is_module: bool,
    },
    PostToClient {
        client: String,
        message: WireMessage,
        reserved_only: bool,
        /// Counted against the worker's budget until delivered or dropped.
        queued: crate::service_worker_scope::Queued,
    },
    /// `postMessage` of a `ServiceWorker` object in the worker's own `registration`: to another
    /// version of that registration.
    PostToVersion {
        target: u64,
        message: WireMessage,
        /// The sender's origin key (the event's origin).
        origin_key: String,
        queued: crate::service_worker_scope::Queued,
    },
    BackgroundFetchDone {
        reg_id: u64,
        id: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Parsed,
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Parsed => "parsed",
            State::Installing => "installing",
            State::Installed => "installed",
            State::Activating => "activating",
            State::Activated => "activated",
            State::Redundant => "redundant",
        }
    }
}

/// A browser context's registrations and clients.
struct WorkerContainerTarget {
    id: u64,
    poster: crate::page::RemotePoster,
    url: String,
    origin: String,
    partition: Option<String>,
    site: SiteContext,
}

#[derive(Default)]
pub struct Registry {
    id: Cell<u64>,
    registrations: RefCell<Vec<Rc<Registration>>>,
    /// Registrations that were unregistered while still controlling clients or
    /// running extendable events, kept alive until they can be cleared.
    uninstalling: RefCell<Vec<Rc<Registration>>>,
    clients: RefCell<Vec<Weak<ClientInner>>>,
    /// Navigations a worker handled: (frame id, the id reserved for the
    /// client the navigation creates, its `resultingClientId`). Taken when
    /// the frame's next document is created.
    /// Navigation-reserved client ids by frame id, with the reserved origin:
    /// a same-origin navigation keeps its reserved `resultingClientId` even if
    /// its final URL falls outside any registration's scope.
    reserved: RefCell<Vec<(String, url::Origin, String)>>,
    /// Documents created while the context had no registration (or none that covers them), with
    /// their creation URL and optional preserved client id.
    unregistered: RefCell<Vec<(Weak<PageDom>, pyro_net::Url, Option<String>)>>,
    /// The dedicated and shared workers of this context's documents (browser thread): clients too.
    worker_clients: RefCell<Vec<Weak<WorkerClient>>>,
    /// Browser-thread ownership of nested worker clients (whose creating `WorkerInner` lives on a worker thread).
    owned_worker_clients: RefCell<Vec<Rc<WorkerClient>>>,
    /// Active worker `ServiceWorkerContainer` targets subscribed to registration state updates.
    worker_containers: RefCell<Vec<WorkerContainerTarget>>,
    /// In a worker's own context (its thread): the link its requests take to the service worker that
    /// controls it. The browser thread's registry has none.
    remote: RefCell<Option<Arc<ControlLink>>>,
    /// Registration is blocked in this context
    /// ([`ContextServices::set_service_workers_blocked`]).
    blocked: Cell<bool>,
}

impl Registry {
    fn ensure_id(context: &Rc<ContextServices>) -> u64 {
        let registry = &context.service_workers;
        if registry.id.get() != 0 {
            return registry.id.get();
        }
        let id = NEXT_REGISTRY.fetch_add(1, Ordering::Relaxed);
        registry.id.set(id);
        let weak_ctx = Rc::downgrade(context);
        CONTEXTS.with(|m| {
            let mut m = m.borrow_mut();
            m.retain(|_, w| w.strong_count() > 0);
            m.insert(id, weak_ctx);
        });
        id
    }

    fn live_page_for_storage(
        &self,
        origin: &str,
        partition: Option<&str>,
        site: SiteContext,
    ) -> Option<Rc<PageDom>> {
        let mut fallback = None;
        for client in self.live_clients() {
            let Some(page) = client.page.upgrade().filter(|p| !p.is_disposed()) else {
                continue;
            };
            if client.origin == origin && client.partition.as_deref() == partition && client.site == site {
                return Some(page);
            }
            if fallback.is_none() {
                fallback = Some(page);
            }
        }
        fallback.or_else(|| {
            self.registrations.borrow().iter().find_map(|r| {
                r.newest().and_then(|v| v.owner.upgrade()).filter(|p| !p.is_disposed())
            })
        })
    }

    pub(crate) fn has_registrations(&self) -> bool {
        !self.registrations.borrow().is_empty()
    }

    fn live_clients(&self) -> Vec<Rc<ClientInner>> {
        // The documents that were created before a registration covered them are clients too,
        // with the URL they were created with.
        for (page, url, reserved_id) in self.unregistered.take() {
            if let Some(page) = page.upgrade().filter(|p| !p.is_disposed()) {
                client_made(&page, reserved_id, Some(&url));
            }
        }
        let mut clients = self.clients.borrow_mut();
        clients.retain(|c| c.upgrade().and_then(|c| c.page.upgrade()).is_some_and(|p| !p.is_disposed()));
        clients.iter().filter_map(Weak::upgrade).collect()
    }

    fn live_worker_clients(&self) -> Vec<Rc<WorkerClient>> {
        self.owned_worker_clients.borrow_mut().retain(|c| (c.alive)());
        let mut clients = self.worker_clients.borrow_mut();
        clients.retain(|c| c.upgrade().is_some_and(|c| (c.alive)()));
        clients.iter().filter_map(Weak::upgrade).collect()
    }

    /// "Match service worker registration": the longest scope that prefixes `url`.
    /// Estimated storage usage in bytes for active/installing/waiting service worker registrations
    /// matching `(origin, partition)` (`navigator.storage.estimate().usageDetails.serviceWorkerRegistrations`).
    pub(crate) fn storage_usage(&self, origin: &str, partition: Option<&str>) -> u64 {
        self.registrations
            .borrow()
            .iter()
            .filter(|r| !r.uninstalling.get() && r.origin == origin && r.partition.as_deref() == partition)
            .map(|r| {
                let script_bytes: usize = [r.active.borrow().clone(), r.waiting.borrow().clone(), r.installing.borrow().clone()]
                    .into_iter()
                    .flatten()
                    .map(|v| v.script.len())
                    .sum();
                1024 + script_bytes as u64
            })
            .sum()
    }

    fn matching(&self, url: &str, partition: Option<&str>, site: SiteContext) -> Option<Rc<Registration>> {
        let url = url.split('#').next().unwrap_or(url);
        self.registrations
            .borrow()
            .iter()
            .filter(|r| !r.uninstalling.get() && r.partition.as_deref() == partition && r.site == site && url.starts_with(r.scope.as_str()))
            .max_by_key(|r| r.scope.len())
            .cloned()
    }

    /// Reserves the id of the client a navigation of `frame` creates.
    fn reserve(&self, frame: &str, origin: url::Origin) -> String {
        let id = random_id();
        let mut reserved = self.reserved.borrow_mut();
        reserved.retain(|(f, _, _)| f != frame);
        // Navigations that never made a document (failed, downloads) leave
        // theirs behind; a frame's next navigation replaces its own.
        if reserved.len() >= MAX_RESERVED {
            reserved.remove(0);
        }
        reserved.push((frame.to_owned(), origin, id.clone()));
        id
    }

    /// The client a navigation of `frame` creates has the id `id` (a redirect hop that the same
    /// origin's worker handles keeps the id the navigation's earlier hop reserved).
    fn reserve_as(&self, frame: &str, origin: url::Origin, id: &str) {
        let mut reserved = self.reserved.borrow_mut();
        reserved.retain(|(f, _, _)| f != frame);
        reserved.push((frame.to_owned(), origin, id.to_owned()));
    }

    fn take_reserved(&self, frame: &str) -> Option<(url::Origin, String)> {
        let mut reserved = self.reserved.borrow_mut();
        let i = reserved.iter().position(|(f, _, _)| f == frame)?;
        let (_, origin, id) = reserved.swap_remove(i);
        Some((origin, id))
    }

    fn by_id(&self, id: u64) -> Option<Rc<Registration>> {
        self.registrations.borrow().iter().find(|r| r.id == id).cloned()
    }

    fn remove(&self, registration: &Rc<Registration>) {
        self.registrations.borrow_mut().retain(|r| !Rc::ptr_eq(r, registration));
        registration.cookies.clear();
    }
}

impl Registry {
    /// Ends every registration's workers. `report`: their threads tell this
    /// one when they have ended (`crate::worker::note_ended`).
    fn close(&self, report: bool) {
        for registration in self.registrations.take() {
            if report {
                registration.report_ends();
            }
            registration.clear();
        }
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        self.close(false);
    }
}

impl crate::navigator_extras::ContextServices {
    /// The browser context is closed: its service workers end now. The
    /// registry itself lives as long as a closed page's wrappers refer to
    /// it, which is until a later collection; measured after the close of a
    /// context with one controlled page, the worker's thread and its VM
    /// stayed for five seconds in an idle server.
    pub fn close(&self) {
        self.service_workers.close(true);
    }

    /// Bounce Tracking Mitigations: unregisters the registrations of the origins at `site`, as
    /// `ServiceWorkerRegistration.unregister()` does. Returns how many there were.
    pub fn unregister_site_service_workers(&self, site: &str) -> usize {
        self.unregister_service_workers_where(|origin| crate::bounce_tracking::site_of_url(origin).as_deref() == Some(site))
    }

    /// `Clear-Site-Data: "storage"`: removes the registrations of the one origin `origin` (serialized) at once:
    /// unlike `unregister()`, which lets the versions serve the clients they control until those go, the clients
    /// lose their controller now (`controllerchange`) and their requests go to the network, as in Chrome.
    pub fn unregister_origin_service_workers(&self, origin: &str) -> usize {
        let doomed: Vec<Rc<Registration>> = self
            .service_workers
            .registrations
            .borrow()
            .iter()
            .filter(|r| r.origin == origin)
            .cloned()
            .collect();
        let pending: Vec<Rc<Registration>> = self
            .service_workers
            .uninstalling
            .borrow()
            .iter()
            .filter(|r| r.origin == origin)
            .cloned()
            .collect();
        for registration in doomed.iter().chain(&pending) {
            release_clients(self, registration);
        }
        let mut count = 0;
        for registration in doomed.iter().chain(&pending) {
            if !registration.uninstalling.replace(true) {
                self.service_workers.remove(registration);
            }
            registration.clear_and_notify();
            count += 1;
        }
        count
    }

    fn unregister_service_workers_where(&self, matches: impl Fn(&str) -> bool) -> usize {
        let doomed: Vec<Rc<Registration>> =
            self.service_workers.registrations.borrow().iter().filter(|r| matches(&r.origin[..])).cloned().collect();
        doomed.iter().filter(|r| unregister(r)).count()
    }

    /// Playwright's `serviceWorkers: 'block'` for this context
    /// (`Target.createBrowserContext` `serviceWorkers`): while set,
    /// `navigator.serviceWorker.register()` (the prototype's method too)
    /// registers nothing and resolves with undefined after the console
    /// warning Playwright's init script gives in Chrome. With no registration
    /// there is no worker, so nothing intercepts the context's requests.
    /// Registrations made before stay.
    pub fn set_service_workers_blocked(&self, blocked: bool) {
        self.service_workers.blocked.set(blocked);
    }
}

/// A document that is a service worker client.
pub(crate) struct ClientInner {
    id: String,
    page: Weak<PageDom>,
    /// The creation URL (what scopes match).
    url: String,
    origin: String,
    partition: Option<String>,
    site: SiteContext,
    nested: bool,
    auxiliary: bool,
    controller: RefCell<Option<Rc<Version>>>,
}

/// What a worker's thread needs to send its requests through the service worker that controls it
/// (HTML/Service Workers "control and use worker client"): the browser thread owns the versions
/// (`Rc`), so the worker names its controller by id and asks the browser thread to dispatch.
pub(crate) struct ControlLink {
    /// The controlling version's id; 0: none. The browser thread sets it (a claim, an activation).
    version: AtomicU64,
    /// Snapshot JSON of the controlling version for `WorkerNavigator.serviceWorker.controller`.
    controller_json: std::sync::Mutex<Option<String>>,
    /// The worker client's id: the `clientId` of its fetch events.
    client_id: String,
    /// The creator client's id: `clientId` of the worker's own main script fetch.
    creator_client_id: String,
    /// Runs a task on the browser thread.
    poster: crate::page::RemotePoster,
    /// Runs a task on the worker thread (set once the worker loop starts).
    worker_poster: std::sync::Mutex<Option<crate::page::RemotePoster>>,
    /// Messages queued while the worker thread is still starting up.
    pending_messages: std::sync::Mutex<Vec<(String, String, WireMessage, crate::service_worker_scope::Queued)>>,
    /// Owning browser-thread `Registry::id` (0 if none), plus creator client metadata for nested workers.
    registry_id: u64,
    partition: Option<String>,
    site: SiteContext,
    origin: String,
    scope_url: String,
    /// True while a nested worker's registration lookup on the browser thread is still in flight.
    lookup_pending: AtomicBool,
}

/// A dedicated or shared worker as a service worker client (browser thread): `Clients` lists it
/// with type `worker` or `sharedworker`, and its requests go through its controller (`ControlLink`).
pub(crate) struct WorkerClient {
    id: String,
    /// The creation URL: the worker's script URL (a `blob:` URL stays one).
    url: String,
    /// The URL the registration is matched with: the script's, or for a `blob:` script its
    /// creator's (it inherits the creator's controller).
    scope_url: String,
    kind: &'static str,
    origin: String,
    partition: Option<String>,
    site: SiteContext,
    /// The worker still runs.
    alive: Box<dyn Fn() -> bool>,
    controller: RefCell<Option<Rc<Version>>>,
    link: Arc<ControlLink>,
}

impl WorkerClient {
    fn set_controller(&self, version: Option<Rc<Version>>) {
        self.link.version.store(version.as_ref().map_or(0, |v| v.id), Ordering::Release);
        *self.link.controller_json.lock().unwrap() = version.as_ref().map(|v| v.json());
        *self.controller.borrow_mut() = version;
    }

    /// The link the worker's thread keeps.
    pub(crate) fn link(&self) -> Arc<ControlLink> {
        self.link.clone()
    }

    fn json(&self) -> String {
        format!(
            "{{\"id\":{},\"url\":{},\"type\":\"{}\",\"frameType\":\"none\"}}",
            quote(&self.id),
            quote(&self.url),
            self.kind,
        )
    }
}

/// A new dedicated (`"worker"`) or shared (`"sharedworker"`) worker of `page`, whose script is
/// `url`: a client, controlled by the active worker of the registration its script URL matches (a
/// `blob:` script inherits its creator's controller). `None` for what is never a client (an opaque
/// origin, a `data:` script, no way back to this thread). The caller keeps the `Rc` as long as the
/// worker lives.
pub(crate) fn worker_client(
    page: &Rc<PageDom>,
    url: &pyro_net::Url,
    kind: &'static str,
    alive: Box<dyn Fn() -> bool>,
) -> Option<Rc<WorkerClient>> {
    if !matches!(url.scheme(), "http" | "https" | "blob") {
        return None;
    }
    let creator = client_of(page)?;
    let poster = page.remote_poster()?;
    let context = page.context_services();
    let registry = &context.service_workers;
    let registry_id = Registry::ensure_id(&context);
    let scope_url = if url.scheme() == "blob" { creator.url.clone() } else { url.to_string() };
    let controller = if url.scheme() == "blob" {
        creator.controller.borrow().clone()
    } else {
        registry
            .matching(url.as_str(), creator.partition.as_deref(), creator.site)
            .and_then(|r| r.active.borrow().clone())
    };
    let controller = controller.filter(|v| v.state.get() != State::Redundant);
    let link = Arc::new(ControlLink {
        version: AtomicU64::new(controller.as_ref().map_or(0, |v| v.id)),
        controller_json: std::sync::Mutex::new(controller.as_ref().map(|v| v.json())),
        client_id: random_id(),
        creator_client_id: creator.id.clone(),
        poster,
        worker_poster: std::sync::Mutex::new(None),
        pending_messages: std::sync::Mutex::new(Vec::new()),
        registry_id,
        partition: creator.partition.clone(),
        site: creator.site,
        origin: creator.origin.clone(),
        scope_url: scope_url.clone(),
        lookup_pending: AtomicBool::new(false),
    });
    let client = Rc::new(WorkerClient {
        id: link.client_id.clone(),
        url: url.to_string(),
        scope_url,
        kind,
        origin: creator.origin.clone(),
        partition: creator.partition.clone(),
        site: creator.site,
        alive,
        controller: RefCell::new(controller),
        link,
    });
    let mut clients = registry.worker_clients.borrow_mut();
    clients.retain(|c| c.upgrade().is_some_and(|c| (c.alive)()));
    clients.push(Rc::downgrade(&client));
    Some(client)
}

/// Registers a nested worker (`DedicatedWorker` started inside another worker) as a service
/// worker client on the owning browser thread, returning its `ControlLink` synchronously.
/// Requests posted through the returned link run on the browser thread's FIFO queue after the
/// registration task completes, so script/subresource fetches see the resolved controller.
pub(crate) fn nested_worker_client(
    page: &PageDom,
    url: &pyro_net::Url,
    kind: &'static str,
    alive: Box<dyn Fn() -> bool + Send>,
) -> Option<Arc<ControlLink>> {
    if !matches!(url.scheme(), "http" | "https" | "blob") {
        return None;
    }
    let parent = inherited_control(page)?;
    if parent.registry_id == 0 {
        return Some(parent);
    }
    let is_blob = url.scheme() == "blob";
    let url_str = url.to_string();
    let scope_url = if is_blob { parent.scope_url.clone() } else { url_str.clone() };
    let link = Arc::new(ControlLink {
        version: AtomicU64::new(0),
        controller_json: std::sync::Mutex::new(None),
        client_id: random_id(),
        creator_client_id: parent.client_id.clone(),
        poster: parent.poster.clone(),
        worker_poster: std::sync::Mutex::new(None),
        pending_messages: std::sync::Mutex::new(Vec::new()),
        registry_id: parent.registry_id,
        partition: parent.partition.clone(),
        site: parent.site,
        origin: parent.origin.clone(),
        scope_url: scope_url.clone(),
        lookup_pending: AtomicBool::new(true),
    });
    let child = link.clone();
    let parent_for_task = parent.clone();
    (parent.poster)(Box::new(move || {
        let context = CONTEXTS.with(|m| m.borrow().get(&parent_for_task.registry_id).and_then(Weak::upgrade));
        if let Some(context) = context {
            let registry = &context.service_workers;
            let controller = if is_blob {
                let pv = parent_for_task.version.load(Ordering::Acquire);
                VERSIONS.with(|v| v.borrow().get(&pv).and_then(Weak::upgrade))
            } else {
                registry
                    .matching(&url_str, child.partition.as_deref(), child.site)
                    .and_then(|r| r.active.borrow().clone())
            };
            let controller = controller.filter(|v| v.state.get() != State::Redundant);
            child.version.store(controller.as_ref().map_or(0, |v| v.id), Ordering::Release);
            *child.controller_json.lock().unwrap() = controller.as_ref().map(|v| v.json());
            let client = Rc::new(WorkerClient {
                id: child.client_id.clone(),
                url: url_str,
                scope_url,
                kind,
                origin: child.origin.clone(),
                partition: child.partition.clone(),
                site: child.site,
                alive: alive as Box<dyn Fn() -> bool>,
                controller: RefCell::new(controller),
                link: child.clone(),
            });
            let mut owned = registry.owned_worker_clients.borrow_mut();
            owned.retain(|c| (c.alive)());
            owned.push(client.clone());
            let mut clients = registry.worker_clients.borrow_mut();
            clients.retain(|c| c.upgrade().is_some_and(|c| (c.alive)()));
            clients.push(Rc::downgrade(&client));
        }
        child.lookup_pending.store(false, Ordering::Release);
    }));
    Some(link)
}

/// The link a worker created by a worker takes over from its creator (it shares its controller);
/// `None` when the creating page is a document.
pub(crate) fn inherited_control(page: &PageDom) -> Option<Arc<ControlLink>> {
    page.context_services().service_workers.remote.borrow().clone()
}

/// Gives a worker's own context its link (the worker's thread, before its script runs).
pub(crate) fn set_worker_control(page: &PageDom, link: Option<Arc<ControlLink>>) {
    *page.context_services().service_workers.remote.borrow_mut() = link;
}

pub(crate) struct Registration {
    id: u64,
    scope: String,
    origin: String,
    partition: Option<String>,
    site: SiteContext,
    cookies: Arc<crate::cookie_store::subscriptions::Subscriptions>,
    update_via_cache: RefCell<String>,
    /// Pending `updateViaCache` value while an update job from `register()` is in flight,
    /// committed only if the job succeeds (so failures or in-flight snapshots never expose it).
    pending_update_via_cache: RefCell<Option<String>>,
    module: Cell<bool>,
    installing: RefCell<Option<Rc<Version>>>,
    waiting: RefCell<Option<Rc<Version>>>,
    active: RefCell<Option<Rc<Version>>>,
    context: Weak<ContextServices>,
    uninstalling: Cell<bool>,
    /// Bumped on every change, so a page applies snapshots in order.
    seq: Cell<u64>,
    /// An update (script fetch, evaluation, install) is under way.
    updating: Cell<bool>,
    /// Register jobs waiting for it, oldest first.
    jobs: RefCell<VecDeque<(Weak<PageDom>, pyro_net::Url, bool, String, Settle)>>,
    /// The version whose script runs for the first time (before `installing`).
    evaluating: RefCell<Option<Rc<Version>>>,
    /// Navigation preload (`NavigationPreloadManager`): whether a navigation the active worker
    /// handles starts a preload request, and the value of its `Service-Worker-Navigation-Preload`
    /// header. They belong to the registration, not to a version.
    preload_enabled: Cell<bool>,
    preload_header: RefCell<String>,
    /// When the last update job a WORKER started began (`QueryKind::Update`): another one inside
    /// [`WORKER_UPDATE_COOLDOWN`] fetches nothing. A script that changes on every fetch and calls
    /// `update()` from `activate` would otherwise install a new version as fast as the network
    /// answers (Chrome limits it too: 4 fetches in 4 s where this made 398).
    last_worker_update: Cell<Option<std::time::Instant>>,
    /// Debounces navigation-triggered soft updates so immediate `register()` updates aren't raced.
    soft_update_scheduled: Cell<bool>,
    /// Persistent notifications shown on this registration (`showNotification` / `getNotifications`),
    /// shared across all windows/iframes of the registration and preserved across reloads.
    notifications: RefCell<Vec<StoredNotification>>,
    /// Content Index entries registered on this registration (`registration.index`).
    content_index: RefCell<Vec<(String, String)>>,
}

struct StoredNotification {
    id: u64,
    title: String,
    tag: String,
    options_json: String,
    data: Option<crate::structured_clone::WireMessage>,
}

pub(crate) struct NotificationItem {
    pub id: u64,
    pub title: String,
    pub options_json: String,
    pub data: Option<crate::structured_clone::WireMessage>,
}

fn store_notification(
    registration: &Registration,
    title: String,
    tag: String,
    options_json: String,
    data: Option<crate::structured_clone::WireMessage>,
) -> u64 {
    let nid = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut list = registration.notifications.borrow_mut();
    if !tag.is_empty() {
        list.retain(|n| n.tag != tag);
    }
    list.push(StoredNotification { id: nid, title, tag, options_json, data });
    nid
}

fn collect_notifications(registration: &Registration, tag: &str) -> Vec<NotificationItem> {
    registration
        .notifications
        .borrow()
        .iter()
        .filter(|n| tag.is_empty() || n.tag == tag)
        .map(|n| NotificationItem {
            id: n.id,
            title: n.title.clone(),
            options_json: n.options_json.clone(),
            data: n.data.as_ref().map(|w| w.clone_storage()),
        })
        .collect()
}

pub(crate) fn notifications_to_js<'s>(
    s: &Scope<'s>,
    items: &[NotificationItem],
) -> JsResult<pyro_js::Value<'s>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = s.object();
        obj.set_atom("id", s.number(item.id as f64))?;
        obj.set_atom("title", s.string(&item.title))?;
        let opts = s
            .parse_json(&item.options_json)
            .and_then(|v| v.as_object())
            .unwrap_or_else(|| s.object());
        if let Some(ref w) = item.data {
            let data = crate::structured_clone::decode_message(s, w)?;
            opts.set_atom("data", data)?;
        }
        obj.set_atom("options", opts.value())?;
        out.push(obj.value());
    }
    s.array(&out).map(|a| a.value())
}

/// The least time between two update jobs the workers of one registration start.
const WORKER_UPDATE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(1);

pub(crate) struct Version {
    id: u64,
    script_url: String,
    module: bool,
    script: Bytes,
    state: Cell<State>,
    registration: Weak<Registration>,
    thread: RefCell<Option<LoopHandle<WorkerLoop>>>,
    shared: Arc<Shared>,
    skip_waiting: Cell<bool>,
    active_events: Cell<u32>,
    /// Imported classic (`importScripts`) and module scripts for byte-for-byte update checks.
    imported_scripts: RefCell<Vec<(String, Bytes, bool)>>,
    /// What runs once the script was evaluated (the update job's continuation).
    evaluated: RefCell<Option<Evaluated>>,
    /// Message bytes on their way to the worker.
    queued: Arc<AtomicUsize>,
    /// The hooks that announced its CDP target (they outlive the page that
    /// registered it, which may go first), until the end is told.
    announced: RefCell<Option<Rc<dyn crate::page::PageHooks>>>,
    /// The document that registered it: the owner policy's violations of its module graph's static
    /// imports are reported there.
    owner: Weak<PageDom>,
    /// The `Connection-Allowlist` parsed from the service worker script's response headers.
    allowlist: Option<Arc<pyro_net::connection_allowlist::ConnectionPolicy>>,
}

type Evaluated = Box<dyn FnOnce(bool)>;

impl Drop for Version {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Version {
    fn post(&self, task: impl FnOnce(&mut WorkerLoop) + Send + 'static) {
        if let Some(thread) = self.thread.borrow().as_ref() {
            let _ = thread.post(task);
        }
    }

    /// Runs `f` with the worker's realm, as a task on its thread.
    fn run(&self, f: impl FnOnce(&Scope<'_>, &Rc<PageDom>) + Send + 'static) {
        self.post(move |state| state.service(f));
    }

    /// Queues a `message` task while holding `active_events` so an immediate `unregister()`
    /// waits for both delivery and any synchronous replies posted back through `UP`.
    fn enqueue_message(&self, f: impl FnOnce(&Scope<'_>, &Rc<PageDom>) + Send + 'static) {
        if self.thread.borrow().is_none() || self.shared.closing.load(Ordering::Acquire) {
            return;
        }
        self.active_events.set(self.active_events.get().saturating_add(1));
        self.run(move |s, page| {
            f(s, page);
            crate::service_worker_scope::finish_queued_message();
        });
    }

    fn stop(&self) {
        crate::worker::stop_thread(&self.shared);
        if let Some(thread) = self.thread.take() {
            let _ = thread.post(|_| {});
        }
        let id = self.id;
        let _ = VERSIONS.try_with(|v| v.borrow_mut().remove(&id));
        if let Some(hooks) = self.announced.take() {
            hooks.worker_event(crate::worker::WorkerEvent::Destroyed(id));
        }
    }

    /// The worker's realm learns the state with the registration's next snapshot
    /// ([`Registration::notify_versions`]), which every caller sends right after.
    fn set_state(&self, state: State) {
        self.state.set(state);
    }

    fn json(&self) -> String {
        format!(
            "{{\"id\":{},\"scriptURL\":{},\"state\":\"{}\"}}",
            self.id,
            quote(&self.script_url),
            self.state.get().name()
        )
    }

    /// Ends the version; its `ServiceWorker` objects in client pages, which no
    /// registration slot reaches any more, learn it (`statechange`).
    fn redundant(&self) {
        if self.state.get() == State::Redundant {
            return;
        }
        self.state.set(State::Redundant);
        self.stop();
        let Some(registration) = self.registration.upgrade() else { return };
        let Some(context) = registration.context.upgrade() else { return };
        let json = self.json();
        for client in context.service_workers.live_clients() {
            let Some(page) = client.page.upgrade().filter(|_| registration.shares_storage(&client)) else { continue };
            let json = json.clone();
            post_to_module(&page, false, move |s, glue| call(s, glue, "worker", &[s.string(&json)]));
        }
    }

    fn controls_any(self: &Rc<Self>) -> bool {
        let Some(registration) = self.registration.upgrade() else { return false };
        let Some(context) = registration.context.upgrade() else { return false };
        let clients = context.service_workers.live_clients();
        clients.iter().any(|c| c.controller.borrow().as_ref().is_some_and(|v| Rc::ptr_eq(v, self)))
            || context
                .service_workers
                .live_worker_clients()
                .iter()
                .any(|c| c.controller.borrow().as_ref().is_some_and(|v| Rc::ptr_eq(v, self)))
    }
}

impl Registration {
    fn is_busy(&self) -> bool {
        [&self.evaluating, &self.installing, &self.waiting, &self.active]
            .iter()
            .any(|slot| slot.borrow().as_ref().is_some_and(|v| v.controls_any() || v.active_events.get() > 0))
            || self.evaluating.borrow().is_some()
    }

    fn shares_storage_key(&self, origin: &str, partition: Option<&str>, site: SiteContext) -> bool {
        self.origin == origin && self.partition.as_deref() == partition && self.site == site
    }

    fn shares_storage(&self, client: &ClientInner) -> bool {
        self.shares_storage_key(&client.origin, client.partition.as_deref(), client.site)
    }

    fn newest(&self) -> Option<Rc<Version>> {
        self.installing
            .borrow()
            .clone()
            .or_else(|| self.waiting.borrow().clone())
            .or_else(|| self.active.borrow().clone())
    }

    fn bump(&self) {
        self.seq.set(self.seq.get() + 1);
    }

    fn effective_update_via_cache(&self) -> String {
        self.pending_update_via_cache
            .borrow()
            .clone()
            .unwrap_or_else(|| self.update_via_cache.borrow().clone())
    }

    fn set_pending_update_via_cache(&self, value: String) {
        *self.pending_update_via_cache.borrow_mut() = Some(value);
    }

    fn commit_update_via_cache(&self) -> bool {
        if let Some(next) = self.pending_update_via_cache.borrow_mut().take() {
            if *self.update_via_cache.borrow() != next {
                *self.update_via_cache.borrow_mut() = next;
                return true;
            }
        }
        false
    }

    fn rollback_update_via_cache(&self) {
        let _ = self.pending_update_via_cache.borrow_mut().take();
    }

    fn json(&self, matches: bool) -> String {
        let slot =
            |v: &RefCell<Option<Rc<Version>>>| v.borrow().as_ref().map_or_else(|| "null".to_owned(), |v| v.json());
        format!(
            "{{\"id\":{},\"seq\":{},\"scope\":{},\"updateViaCache\":{},\"installing\":{},\"waiting\":{},\"active\":{},\"matches\":{}}}",
            self.id,
            self.seq.get(),
            quote(&self.scope),
            quote(&self.update_via_cache.borrow()),
            slot(&self.installing),
            slot(&self.waiting),
            slot(&self.active),
            matches,
        )
    }

    /// Before [`Registration::clear`] for a closed browser context: each
    /// version's thread reports its end (`Shared::report_end`).
    fn report_ends(&self) {
        for slot in [&self.evaluating, &self.installing, &self.waiting, &self.active] {
            if let Some(version) = slot.borrow().as_ref() {
                version.shared.report_end.store(true, Ordering::Release);
            }
        }
    }

    /// Ends every version (the registration is gone).
    fn clear(&self) {
        self.cookies.clear();
        for slot in [&self.evaluating, &self.installing, &self.waiting, &self.active] {
            if let Some(version) = slot.take() {
                version.redundant();
            }
        }
        if let Some(context) = self.context.upgrade() {
            context.service_workers.uninstalling.borrow_mut().retain(|r| r.id != self.id);
        }
    }

    /// Clears slots and notifies client pages of null slots BEFORE firing `redundant`
    /// statechange events, so listeners on `statechange -> 'redundant'` observe null slots.
    fn clear_and_notify(self: &Rc<Self>) {
        self.cookies.clear();
        let mut versions = Vec::new();
        for slot in [&self.evaluating, &self.installing, &self.waiting, &self.active] {
            if let Some(version) = slot.take() {
                versions.push(version);
            }
        }
        if let Some(context) = self.context.upgrade() {
            context.service_workers.uninstalling.borrow_mut().retain(|r| r.id != self.id);
        }
        self.notify();
        for version in versions {
            if let Some(next) = version.evaluated.take() {
                next(false);
            }
            version.redundant();
        }
    }

    /// Tells each client page that touched the API about the new state.
    fn notify(self: &Rc<Self>) {
        self.bump();
        self.notify_clients(false);
    }

    /// Each running version's own `self.registration` (installing/waiting/active, and `updatefound`
    /// when a new worker starts installing): the same snapshot the client pages get.
    fn notify_versions(&self, update_found: bool) {
        let json = self.json(false);
        for slot in [&self.installing, &self.waiting, &self.active] {
            let Some(version) = slot.borrow().clone() else { continue };
            let json = json.clone();
            version.run(move |s, _| crate::service_worker_scope::registration_state(s, &json, update_found));
        }
    }

    fn notify_clients(self: &Rc<Self>, update_found: bool) {
        self.notify_versions(update_found);
        let Some(context) = self.context.upgrade() else { return };
        for client in context.service_workers.live_clients() {
            let Some(page) = client.page.upgrade() else { continue };
            if !self.shares_storage(&client) {
                continue;
            }
            let matches = context.service_workers.matching(&client.url, client.partition.as_deref(), client.site).is_some_and(|r| Rc::ptr_eq(&r, self));
            let json = self.json(matches);
            post_to_module(&page, false, move |s, glue| {
                call(s, glue, "registration", &[s.string(&json), s.boolean(update_found)]);
            });
        }
        for target in context.service_workers.worker_containers.borrow().iter() {
            if !self.shares_storage_key(&target.origin, target.partition.as_deref(), target.site) {
                continue;
            }
            let matches = context
                .service_workers
                .matching(&target.url, target.partition.as_deref(), target.site)
                .is_some_and(|r| Rc::ptr_eq(&r, self));
            let json = self.json(matches);
            (target.poster)(Box::new(move || {
                post_to_worker_module(move |s, glue| {
                    call(s, glue, "registration", &[s.string(&json), s.boolean(update_found)]);
                });
            }));
        }
    }
}

/// Runs `f` with the page's main-world module, in a task. `create` makes the
/// module if the realm has none (a message must reach it); otherwise a realm
/// without it is skipped.
fn post_to_module(page: &Rc<PageDom>, create: bool, f: impl FnOnce(&Scope<'_>, Object<'_>) + 'static) {
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        let Some(page) = weak.upgrade().filter(|p| !p.is_disposed()) else { return };
        let Some(realm) = page.main_world_realm() else { return };
        let Ok(s) = realm.scope() else { return };
        let module = if create { module(&s, &page).ok() } else { existing(&s, &page).ok().flatten() };
        if let Some(module) = module {
            f(&s, module);
        }
    }));
}

fn call(s: &Scope<'_>, glue: Object<'_>, name: &str, args: &[Value<'_>]) {
    let result = glue.get(name).and_then(|f| match f.as_object() {
        Some(f) => f.call(None, args),
        None => Ok(s.undefined()),
    });
    if let Err(error) = result {
        if !matches!(error, JsError::Terminated | JsError::ContextDestroyed) {
            s.report_exception(&error);
        }
    }
}

fn random_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn tuple_origin(url: &pyro_net::Url) -> Option<String> {
    let origin = url.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// A document whose origin is opaque although its URL's is not (a sandboxed
/// frame without `allow-same-origin`): it is never a client, and its
/// `navigator.serviceWorker` throws (as in Chromium).
fn opaque_origin(page: &PageDom) -> bool {
    page.has_opaque_origin() || page.main_world_realm().and_then(|r| r.origin()).is_some_and(|o| o == "null")
}

/// The document's service worker client id (Web Locks' `clientId`), or `None` when it is never a
/// client (an opaque origin).
pub fn client_id(page: &Rc<PageDom>) -> Option<String> {
    client_of(page).map(|c| c.id.clone())
}

/// The page's client, made on first need.
fn client_of(page: &Rc<PageDom>) -> Option<Rc<ClientInner>> {
    client_with_id(page, None)
}

/// The page's client; a new one takes `reserved` as its id (the
/// `resultingClientId` of the navigation that made the document).
fn client_with_id(page: &Rc<PageDom>, reserved: Option<String>) -> Option<Rc<ClientInner>> {
    client_made(page, reserved, None)
}

/// [`client_with_id`], with the URL the document was created with when that is known (it is
/// the client's creation URL, which later `pushState`s and fragment navigations do not change).
fn client_made(page: &Rc<PageDom>, reserved: Option<String>, created: Option<&pyro_net::Url>) -> Option<Rc<ClientInner>> {
    if let Some(client) = page.sw_client.borrow().clone() {
        return Some(client);
    }
    // A credentialless document is never a service worker client (it cannot register, and a worker of
    // the normal partition must not control it): see `register`.
    if opaque_origin(page) || page.is_credentialless() {
        return None;
    }
    let url = match created {
        Some(url) => url.clone(),
        None => page.document_url_parsed()?,
    };
    // An about:srcdoc or about:blank document has its creator's origin, and (HTML "initialize
    // the Document's service worker client") its creator's active worker.
    let mut inherited = None;
    let origin = if is_local_inherited(&url) {
        let creator = match page.container() {
            FrameContainer::Frame(parent, _) => client_made(&parent, None, None)?,
            _ => page.opener_page().and_then(|op| client_made(&op, None, None))?,
        };
        inherited = creator.controller.borrow().clone().filter(|v| v.state.get() != State::Redundant);
        creator.origin.clone()
    } else if url.scheme() == "blob" {
        let origin = tuple_origin(&url)?;
        if let FrameContainer::Frame(parent, _) = page.container() {
            if let Some(creator) = client_made(&parent, None, None) {
                if creator.origin == origin {
                    inherited = creator.controller.borrow().clone().filter(|v| v.state.get() != State::Redundant);
                }
            }
        }
        if inherited.is_none() {
            if let Some(owner_id) = page.blob_url_owner(url.as_str()) {
                let context = page.context_services();
                if let Some(creator) = context
                    .service_workers
                    .live_clients()
                    .into_iter()
                    .find(|c| c.page.upgrade().is_some_and(|p| p.id() == owner_id))
                {
                    if creator.origin == origin {
                        inherited = creator.controller.borrow().clone().filter(|v| v.state.get() != State::Redundant);
                    }
                }
            }
        }
        origin
    } else {
        tuple_origin(&url)?
    };
    let client = Rc::new(ClientInner {
        id: reserved.unwrap_or_else(random_id),
        page: Rc::downgrade(page),
        url: url.to_string(),
        origin,
        partition: page.cookie_partition_key(),
        site: page.cookie_site_context(),
        nested: page.is_nested_frame(),
        auxiliary: !page.is_nested_frame() && page.hooks().is_some_and(|h| h.is_auxiliary_browsing_context()),
        controller: RefCell::new(None),
    });
    *page.sw_client.borrow_mut() = Some(client.clone());
    {
        let context = page.context_services();
        let mut clients = context.service_workers.clients.borrow_mut();
        clients.retain(|c| c.strong_count() > 0);
        clients.push(Rc::downgrade(&client));
    }
    if inherited.is_some() {
        set_controller(&client, inherited);
    }
    if let Some(frame_id) = page.request_context().frame_id {
        let matched = take_pending_navigates(&frame_id);
        for nav in matched {
            if let Some(version) = VERSIONS.with(|v| v.borrow().get(&nav.version_id).and_then(Weak::upgrade)) {
                let json = if client.origin == nav.sw_origin { client_json(&client) } else { "null".to_owned() };
                version.run(move |s, _| crate::service_worker_scope::reply(s, nav.query_id, Ok(json)));
            }
        }
    }
    if page.main_world_realm().is_some() {
        for msg in take_pending_client_messages(&client.id) {
            if msg.origin != client.origin {
                continue;
            }
            let (json, origin, message, queued) = (msg.version_json, msg.origin, msg.message, msg._queued);
            post_to_module(page, true, move |s, glue| {
                drop(queued);
                deliver_window_message(s, glue, &json, origin, message);
            });
        }
    }
    Some(client)
}

fn is_srcdoc(url: &pyro_net::Url) -> bool {
    url.scheme() == "about" && url.path() == "srcdoc"
}

fn is_about_blank(url: &pyro_net::Url) -> bool {
    url.scheme() == "about" && url.path() == "blank"
}

fn is_local_inherited(url: &pyro_net::Url) -> bool {
    is_srcdoc(url) || is_about_blank(url)
}

/// The URL whose scheme and trustworthiness decide whether the document has a service worker
/// container: its own, an about:srcdoc or about:blank document's being its creator's.
fn effective_url(page: &PageDom) -> Option<pyro_net::Url> {
    let url = page.document_url_parsed()?;
    if !is_local_inherited(&url) {
        return Some(url);
    }
    match page.container() {
        FrameContainer::Frame(parent, _) => effective_url(&parent),
        _ => page.opener_page().and_then(|op| effective_url(&op)),
    }
}

/// A document whose frame is known (its hooks were just set): an about:srcdoc or about:blank one
/// becomes its creator's client at once, controlled by the creator's worker, so its first request
/// already goes through it. One scheme test for any other document.
pub(crate) fn frame_hooked(page: &Rc<PageDom>) {
    if page.document_url_parsed().is_some_and(|url| is_local_inherited(&url) || url.scheme() == "blob") {
        let _ = client_of(page);
    }
}

fn set_controller(client: &ClientInner, version: Option<Rc<Version>>) {
    let controlled = version.is_some();
    *client.controller.borrow_mut() = version;
    if let Some(page) = client.page.upgrade() {
        page.sw_controlled.set(controlled);
        page.sw_controller_epoch.set(page.sw_controller_epoch.get().wrapping_add(1));
    }
}

/// A new document of a context with registrations: in scope of one with an
/// active worker, it is controlled by that worker. One emptiness test otherwise.
pub(crate) fn document_created(page: &Rc<PageDom>) {
    let context = page.context_services();
    let registry = &context.service_workers;
    let none_yet = registry.registrations.borrow().is_empty();
    let reserved = if none_yet { None } else { page.request_context().frame_id.and_then(|f| registry.take_reserved(&f)) };
    let Some(url) = page.document_url_parsed() else { return };
    if !matches!(url.scheme(), "http" | "https" | "blob") && !is_local_inherited(&url) {
        return;
    }
    let reserved_id = reserved
        .as_ref()
        .and_then(|(orig, id)| (*orig == url.origin()).then(|| id.clone()));
    if url.scheme() == "blob" || is_local_inherited(&url) {
        client_with_id(page, reserved_id);
        return;
    }
    let active = if none_yet {
        None
    } else {
        registry
            .matching(url.as_str(), page.cookie_partition_key().as_deref(), page.cookie_site_context())
            .and_then(|r| r.active.borrow().clone())
    };
    let Some(active) = active else {
        // If a WindowClient.navigate() is awaiting this frame, materialize its client now.
        let has_pending_nav = page.request_context().frame_id.as_deref().is_some_and(|fid| {
            PENDING_NAVIGATES.with(|list| list.borrow().iter().any(|n| n.frame_id == fid))
        });
        if has_pending_nav {
            client_made(page, reserved_id, Some(&url));
            return;
        }
        // Not controlled, but still a client: made when the clients are first asked for.
        let mut unregistered = registry.unregistered.borrow_mut();
        if unregistered.len() >= 256 {
            unregistered.retain(|(page, _, _)| page.strong_count() > 0);
        }
        unregistered.push((Rc::downgrade(page), url, reserved_id));
        return;
    };
    if let Some(client) = client_with_id(page, reserved_id) {
        set_controller(&client, Some(active));
    }
}

/// Clears any reserved client id for `frame` when that frame is detached before committing.
pub fn drop_reserved(services: &crate::navigator_extras::ContextServices, frame: &str) {
    let mut reserved = services.service_workers.reserved.borrow_mut();
    let mut dropped = Vec::new();
    reserved.retain(|(f, _, id)| {
        if f == frame {
            dropped.push(id.clone());
            false
        } else {
            true
        }
    });
    for id in dropped {
        drop(take_pending_client_messages(&id));
    }
    fail_client_navigate(frame);
}

fn take_pending_navigates(frame_id: &str) -> Vec<PendingNavigate> {
    PENDING_NAVIGATES.with(|list| {
        let mut list = list.borrow_mut();
        let mut out = Vec::new();
        let mut i = 0;
        while i < list.len() {
            if list[i].frame_id == frame_id {
                out.push(list.remove(i));
            } else {
                i += 1;
            }
        }
        out
    })
}

/// Settles any pending `WindowClient.navigate()` on `frame_id` as failed (`TypeError`)
/// when its navigation fails or is detached before committing.
pub fn fail_client_navigate(frame_id: &str) {
    for nav in take_pending_navigates(frame_id) {
        if let Some(version) = VERSIONS.with(|v| v.borrow().get(&nav.version_id).and_then(Weak::upgrade)) {
            version.run(move |s, _| {
                crate::service_worker_scope::reply(s, nav.query_id, Err(("TypeError".into(), "Navigation failed.".into())))
            });
        }
    }
}

/// `PageDom::dispose`: the document stops being a client. A registration that
/// was unregistered goes once none of its versions controls a client.
pub(crate) fn client_gone(page: &PageDom) {
    let Some(client) = page.sw_client.take() else { return };
    page.sw_controlled.set(false);
    page.sw_controller_epoch.set(page.sw_controller_epoch.get().wrapping_add(1));
    let controller = client.controller.take();
    drop(client);
    let Some(registration) = controller.and_then(|v| v.registration.upgrade()) else { return };
    if registration.uninstalling.get() {
        if !registration.is_busy() {
            registration.clear();
        }
    } else if registration.waiting.borrow().is_some() {
        // "Try activate": the waiting worker may have been waiting for this client.
        try_activate(&registration);
    }
}

/// `fetch()` and asynchronous XHR: the controller's `fetch` event, or the network.
pub(crate) fn route(page: &PageDom, net: &NetClient, id: RequestId, request: Request, sink: ResponseSink) {
    // A controlled worker's thread cannot hold the version: its controller's id and the browser
    // thread's poster take the request there.
    let link = page.context_services().service_workers.remote.borrow().clone();
    if let Some(link) = link {
        let version = link.version.load(Ordering::Acquire);
        let pending = version == 0 && link.lookup_pending.load(Ordering::Acquire);
        let same_origin_blocked = request.mode == RequestMode::SameOrigin
            && request.origin.as_deref() != Some(request.url.origin().ascii_serialization().as_str());
        let is_worker_script = matches!(request.destination, Destination::Worker | Destination::SharedWorker);
        if (version != 0 || pending)
            && !same_origin_blocked
            && !request.skip_interception
            && matches!(request.url.scheme(), "http" | "https")
            && !is_embedded_content(&request)
        {
            let (client_id, resulting_client_id) = if is_worker_script {
                (link.creator_client_id.clone(), link.client_id.clone())
            } else {
                (link.client_id.clone(), String::new())
            };
            let net = net.clone();
            let link_for_route = link.clone();
            (link.poster)(Box::new(move || {
                let version = if version != 0 { version } else { link_for_route.version.load(Ordering::Acquire) };
                remote_route(version, client_id, resulting_client_id, net, id, request, sink);
            }));
            return;
        }
        net.fetch_with_id(id, request, sink);
        return;
    }
    match subresource_route(page, &request) {
        Some(route) => route.dispatch(net, id, request, sink),
        None => net.fetch_with_id(id, request, sink),
    }
}

/// A synchronous XHR's request: goes through the worker's `ControlLink` or the document's active
/// service worker (which runs on its own worker thread and answers `sink` directly).
pub(crate) fn route_blocking(page: &PageDom, net: &NetClient, id: RequestId, request: Request, sink: ResponseSink) {
    let link = page.context_services().service_workers.remote.borrow().clone();
    match link {
        Some(link) if (link.version.load(Ordering::Acquire) != 0 || link.lookup_pending.load(Ordering::Acquire)) && matches!(request.url.scheme(), "http" | "https") && !is_embedded_content(&request) => {
            let (version, client_id, net) = (link.version.load(Ordering::Acquire), link.client_id.clone(), net.clone());
            let link_for_route = link.clone();
            (link.poster)(Box::new(move || {
                let version = if version != 0 { version } else { link_for_route.version.load(Ordering::Acquire) };
                remote_route(version, client_id, String::new(), net, id, request, sink);
            }));
        }
        _ => match subresource_route_inner(page, &request, true) {
            Some(route) => route.dispatch(net, id, request, sink),
            None => net.fetch_with_id(id, request, sink),
        },
    }
}

/// A controlled worker's request, on the browser thread: the controller's `fetch` event, or the
/// network when the version is gone.
fn remote_route(version: u64, client_id: String, resulting_client_id: String, net: NetClient, id: RequestId, request: Request, sink: ResponseSink) {
    let version = VERSIONS.with(|v| v.borrow().get(&version).and_then(Weak::upgrade)).filter(|v| v.state.get() != State::Redundant);
    match version {
        Some(version) => LoadRoute { version, client_id, resulting_client_id, preload: None }
            .dispatch(&net, id, request, sink),
        None => net.fetch_with_id(id, request, sink),
    }
}

/// A request on its way to a service worker's `fetch` event (see
/// [`navigation_route`] and [`subresource_route`]).
pub struct LoadRoute {
    version: Rc<Version>,
    client_id: String,
    resulting_client_id: String,
    /// A navigation of a registration with navigation preload enabled: the value of the
    /// `Service-Worker-Navigation-Preload` header its preload request carries.
    preload: Option<String>,
}

impl LoadRoute {
    /// Fires the `fetch` event; without `respondWith` (or when the worker is
    /// gone before it ran) the request goes on to `net` with `sink`.
    pub fn dispatch(self, net: &NetClient, id: RequestId, request: Request, sink: ResponseSink) {
        self.dispatch_with_redirect(net, id, request, sink, 0);
    }

    pub(crate) fn dispatch_with_redirect(
        self,
        net: &NetClient,
        id: RequestId,
        request: Request,
        sink: ResponseSink,
        redirect_count: u8,
    ) {
        // Resource and Navigation Timing: the response's `workerStart` is when the worker was asked.
        let worker_start = std::time::Instant::now();
        // The origin the Timing-Allow-Origin check is made for, for a frame navigation only (as `pyro-net`'s own
        // hops: an iframe's is its parent's, i.e. the referrer's).
        let frame_timing_origin = (request.destination == pyro_net::Destination::Iframe).then(|| {
            request.timing_origin.clone().unwrap_or_else(|| {
                request.referrer.as_ref().map_or_else(|| "null".into(), |r| r.origin().ascii_serialization())
            })
        });
        let is_navigation = matches!(request.destination, Destination::Document | Destination::Iframe);
        let soft_update_info = if is_navigation {
            self.version.registration.upgrade().and_then(|reg| {
                let ctx = reg.context.upgrade()?;
                let poster = ctx
                    .service_workers
                    .live_clients()
                    .into_iter()
                    .find_map(|c| c.page.upgrade().filter(|p| !p.is_disposed()).and_then(|p| p.thread_poster()))?;
                Some((self.version.id, poster))
            })
        } else {
            None
        };
        let mut soft_update_info = soft_update_info;
        let sw_origin = self.version.registration.upgrade().map(|r| r.origin.clone());
        let router_timing = Arc::new(std::sync::Mutex::new(crate::service_worker_scope::RouterTiming::default()));
        let sink: ResponseSink = {
            let mut inner = sink;
            let router_timing = router_timing.clone();
            Box::new(move |event| match event {
                ResponseEvent::Response(mut head) => {
                    let rt = *router_timing.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    head.timing.worker_router_evaluation_start = rt.eval_start;
                    head.timing.worker_cache_lookup_start = rt.cache_lookup_start;
                    head.timing.worker_matched_router_source = rt.matched_source;
                    head.timing.worker_final_router_source = rt.final_source;
                    head.timing.worker_suppress_worker_start = rt.suppress_worker_start;
                    if !rt.suppress_worker_start {
                        head.timing.worker_start = Some(worker_start);
                    }
                    if let Some(fs) = rt.fetch_start {
                        head.timing.fetch_start = Some(head.timing.fetch_start.map_or(fs, |prev| prev.max(fs)));
                    }
                    // SECURITY (cross-origin timing): the iframe's entry is the parent's, and a navigation response
                    // that a worker of another origin handled either never went through the network client's TAO
                    // check or checked TAO against the worker's own origin instead of `frame_timing_origin`, so
                    // `workerStart` (that worker's activity) would reach a cross-origin parent without
                    // `Timing-Allow-Origin` (Resource Timing hides it, as Chrome).
                    if let Some(origin) = &frame_timing_origin {
                        let cross_origin_sw = sw_origin.as_deref() != Some(origin.as_str());
                        if (!head.timing.timing_allow_checked || cross_origin_sw)
                            && !pyro_net::timing_allowed(&head.url, &head.headers, origin)
                        {
                            head.timing.timing_allow_failed = true;
                            head.timing.worker_start = None;
                            head.timing.worker_router_evaluation_start = None;
                            head.timing.worker_cache_lookup_start = None;
                            head.timing.worker_matched_router_source = None;
                            head.timing.worker_final_router_source = None;
                        }
                    }
                    inner(ResponseEvent::Response(head));
                }
                ResponseEvent::Finished { encoded_len, decoded_len } => {
                    if let Some((version_id, poster)) = soft_update_info.take() {
                        poster(Box::new(move || trigger_soft_update(version_id)));
                    }
                    inner(ResponseEvent::Finished { encoded_len, decoded_len });
                }
                ResponseEvent::Failed(error) => {
                    if let Some((version_id, poster)) = soft_update_info.take() {
                        poster(Box::new(move || trigger_soft_update(version_id)));
                    }
                    inner(ResponseEvent::Failed(error));
                }
                other => inner(other),
            })
        };
        // CSP: the response, the worker's included (`respondWith` of another URL's response),
        // is checked against the request's policy by its URL.
        let mut sink = match &request.csp {
            Some(csp) => pyro_net::csp::guard_sink(csp.clone(), sink),
            None => sink,
        };
        // A request its initiator's check blocked never reaches the worker.
        if request.csp.as_ref().is_some_and(|csp| csp.blocks_request()) {
            sink(ResponseEvent::Failed(pyro_net::NetError::Blocked(pyro_net::csp::BLOCKED_BY_CSP.into())));
            return;
        }
        let mut request = request;
        if matches!(request.destination, pyro_net::Destination::Document | pyro_net::Destination::Iframe) && request.origin.is_none() {
            for (name, value) in net.navigation_client_hints(&request).iter() {
                request.headers.entry(name.clone()).or_insert_with(|| value.clone());
            }
        }
        let job = FetchJob {
            id,
            request: Some(request),
            sink: Some(sink),
            net: net.clone(),
            client_id: self.client_id,
            resulting_client_id: self.resulting_client_id,
            dispatched: false,
            observed: false,
            head_sent: false,
            sent: 0,
            race: None,
            preload: self.preload,
            router_timing,
            redirect_count,
        };
        // A worker that is gone drops the job, which then goes to the network.
        let req_key = id.0;
        INFLIGHT_FETCHES.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() >= 256 {
                m.retain(|_, v| v.strong_count() > 0);
            }
            m.insert(req_key, Rc::downgrade(&self.version));
        });
        self.version.run(move |s, _| crate::service_worker_scope::fetch(s, job));
    }
}

/// Propagates a `fetch()` `AbortSignal` abort + serialized reason to any active Service Worker
/// `FetchEvent` handling `id`.
pub(crate) fn abort_fetch(page: &PageDom, id: RequestId, reason: WireMessage) {
    let link = page.context_services().service_workers.remote.borrow().clone();
    if let Some(link) = link {
        (link.poster)(Box::new(move || abort_fetch_on_browser(id, reason)));
    } else {
        abort_fetch_on_browser(id, reason);
    }
}

fn abort_fetch_on_browser(id: RequestId, reason: WireMessage) {
    let version = INFLIGHT_FETCHES.with(|m| m.borrow_mut().remove(&id.0)).and_then(|v| v.upgrade());
    if let Some(version) = version {
        version.run(move |s, _| crate::service_worker_scope::abort_fetch(s, id.0, &reason));
    }
}

impl LoadRoute {
    /// The `resultingClientId` of this navigation's `fetch` event.
    pub fn resulting_client(&self) -> &str {
        &self.resulting_client_id
    }

    /// A redirect hop of a navigation within the origin of the hop before it creates the same
    /// client: its `resultingClientId` is `id`, and the document that commits is that client.
    pub fn keep_resulting_client(&mut self, services: &ContextServices, id: &str, frame: Option<&str>, origin: &url::Origin) {
        self.resulting_client_id = id.to_owned();
        if let Some(frame) = frame {
            services.service_workers.reserve_as(frame, origin.clone(), id);
        }
    }
}

impl LoadRoute {
    /// The route of a speculation-rules prefetch: its `fetch` event has the document that asked
    /// as `clientId` and no `resultingClientId` (the prefetch creates no client).
    pub fn for_prefetch(mut self, initiator: &Rc<PageDom>) -> Self {
        self.client_id = client_id(initiator).unwrap_or_default();
        self.resulting_client_id = String::new();
        self
    }
}

/// The scopes of the context's registrations with an active worker that a navigation to a URL
/// of their own site reaches (see `PrefetchRedirectStop`), for the redirects of a prefetch.
pub fn prefetch_redirect_stop(services: &ContextServices) -> pyro_net::PrefetchRedirectStop {
    let registrations = services.service_workers.registrations.borrow();
    let scopes = registrations
        .iter()
        .filter(|r| !r.uninstalling.get() && r.site == SiteContext::SameSite && r.active.borrow().is_some())
        .map(|r| (r.partition.clone(), r.scope.clone()))
        .collect();
    pyro_net::PrefetchRedirectStop { scopes, navigation: false, site_bound: false, initiator_site: None, speculation_tags: None, initiator_origin: None }
}

/// The scopes of the context's registrations with an active worker, for the redirects of a
/// navigation that no worker handled so far: a hop into one of them goes back to the loader
/// (`PrefetchRedirectStop::navigation`), which asks that registration's worker for the next hop.
pub fn navigation_redirect_stop(services: &ContextServices) -> pyro_net::PrefetchRedirectStop {
    let registrations = services.service_workers.registrations.borrow();
    let scopes = registrations
        .iter()
        .filter(|r| !r.uninstalling.get() && r.active.borrow().is_some())
        .map(|r| (r.partition.clone(), r.scope.clone()))
        .collect();
    pyro_net::PrefetchRedirectStop { scopes, navigation: true, site_bound: false, initiator_site: None, speculation_tags: None, initiator_origin: None }
}

/// A request of an `<embed>` or `<object>` (their content, a document included): the browser
/// loads it without the page's service worker (Chrome's "embed"/"object" request contexts are
/// not intercepted).
fn is_embedded_content(request: &Request) -> bool {
    matches!(request.destination, Destination::Embed | Destination::Object)
}

impl PageDom {
    /// A service worker controls this document (its requests go through the worker's `fetch` event).
    pub fn is_service_worker_controlled(&self) -> bool {
        self.sw_controlled.get()
    }

    /// How many times this document's service worker controller changed.
    pub fn service_worker_epoch(&self) -> u32 {
        self.sw_controller_epoch.get()
    }
}

/// A request `document` makes (its `fetch()`, XHR, scripts, stylesheets,
/// images, ...): its controller's route, if any. One flag test for a
/// document that no worker controls.
pub fn subresource_route(document: &PageDom, request: &Request) -> Option<LoadRoute> {
    subresource_route_inner(document, request, false)
}

fn subresource_route_inner(document: &PageDom, request: &Request, allow_skip_interception: bool) -> Option<LoadRoute> {
    if !document.sw_controlled.get()
        || (!allow_skip_interception && request.skip_interception)
        || is_embedded_content(request)
        || document.bypass_service_worker()
        || !matches!(request.url.scheme(), "http" | "https")
        || (request.mode == RequestMode::SameOrigin
            && request.origin.as_deref() != Some(request.url.origin().ascii_serialization().as_str()))
    {
        return None;
    }
    let client = document.sw_client.borrow();
    let client = client.as_ref()?;
    let version = client.controller.borrow().clone()?;
    if version.state.get() == State::Redundant {
        return None;
    }
    Some(LoadRoute { version, client_id: client.id.clone(), resulting_client_id: String::new(), preload: None })
}

/// A navigation request of a frame of `services`' context (mode `navigate`,
/// destination `document` or `iframe`): the route through the active worker
/// of the registration its URL matches, if any. The id of the client the
/// navigation creates is reserved under the request's frame id, so the new
/// document is the client the worker saw as `resultingClientId`. Callers test
/// [`ContextServices::may_route_loads`] first.
pub fn navigation_route(services: &ContextServices, request: &Request) -> Option<LoadRoute> {
    if request.skip_interception || is_embedded_content(request) || !matches!(request.url.scheme(), "http" | "https") {
        return None;
    }
    // A credentialless frame's navigation (it carries the ephemeral cookie jar) goes to the network, not
    // to a worker of the normal partition that would fetch it with the normal jar.
    if request.defaults.ephemeral_cookies.is_some() {
        return None;
    }
    let registry = &services.service_workers;
    let partition = if request.destination == Destination::Document {
        pyro_net::cookies::partition_key(&request.url)
    } else { request.top_level_site.clone() };
    let site = if request.destination == Destination::Document
        || (!request.cross_site_ancestor && partition.is_some() && partition == pyro_net::cookies::partition_key(&request.url)) {
        SiteContext::SameSite
    } else {
        SiteContext::CrossSite
    };
    let registration = registry.matching(request.url.as_str(), partition.as_deref(), site)?;
    let version = registration.active.borrow().clone()?;
    if version.state.get() == State::Redundant {
        return None;
    }
    // "Handle Fetch": a GET navigation of a registration with navigation preload enabled.
    let preload = (registration.preload_enabled.get() && request.method == pyro_net::http::Method::GET && request.mode == RequestMode::Navigate)
        .then(|| registration.preload_header.borrow().clone());
    let resulting_client_id = match request.frame_id.as_deref() {
        Some(frame) => {
            let existing_reserved = registry.reserved.borrow().iter().find(|(f, _, _)| f == frame).cloned();
            match existing_reserved {
                Some((_, orig, id)) if orig == request.url.origin() => id,
                Some(_) => registry.reserve(frame, request.url.origin()),
                None => {
                    let existing_blank = registry.live_clients().into_iter().find(|c| {
                        c.url == "about:blank"
                            && c.origin == request.url.origin().ascii_serialization()
                            && c.page.upgrade().is_some_and(|p| p.request_context().frame_id.as_deref() == Some(frame))
                    });
                    match existing_blank {
                        Some(c) => {
                            registry.reserve_as(frame, request.url.origin(), &c.id);
                            c.id.clone()
                        }
                        None => registry.reserve(frame, request.url.origin()),
                    }
                }
            }
        }
        None => random_id(),
    };
    Some(LoadRoute {
        version,
        // Fetch / Service Workers "Handle Fetch": `clientId` is the empty string for
        // non-subresource (navigation) requests; `resultingClientId` names the reserved client.
        client_id: String::new(),
        resulting_client_id,
        preload,
    })
}

/// Runs on the browser thread, as a task of its loop.
pub(crate) fn deliver(version: u64, up: SwUp) {
    let Some(version) = VERSIONS.with(|v| v.borrow().get(&version).and_then(Weak::upgrade)) else { return };
    match up {
        SwUp::Evaluated(ok) => {
            if let Some(next) = version.evaluated.take() {
                next(ok);
            }
        }
        SwUp::Done { kind, ok } => lifecycle_done(&version, kind, ok),
        SwUp::Query { id, kind } => {
            if let QueryKind::Navigate { client_id, url } = kind {
                if let Err(err) = start_client_navigate(&version, id, &client_id, url) {
                    version.run(move |s, _| crate::service_worker_scope::reply(s, id, Err(err)));
                }
                return;
            }
            if let QueryKind::GetNotifications { tag } = kind {
                let items = version
                    .registration
                    .upgrade()
                    .map(|r| collect_notifications(&r, &tag))
                    .unwrap_or_default();
                version.run(move |s, _| crate::service_worker_scope::reply_notifications(s, id, &items));
                return;
            }
            let result = query(&version, kind);
            version.run(move |s, _| crate::service_worker_scope::reply(s, id, result));
        }
        SwUp::PostToClient { client, message, reserved_only, queued } => {
            post_to_client(&version, &client, message, reserved_only, queued)
        }
        SwUp::PostToVersion { target, message, origin_key, queued } => {
            post_to_version(&version, target, message, &origin_key, queued)
        }
        SwUp::CancelFetch(key) => version.run(move |s, _| crate::service_worker_scope::fetch_cancelled(s, key)),
        SwUp::PreloadDone(key) => version.run(move |s, _| crate::service_worker_scope::preload_ready(s, key)),
        SwUp::RaceDone(key) => version.run(move |s, _| crate::service_worker_scope::race_ready(s, key)),
        SwUp::FollowRedirect { client_id, resulting_client_id, net, id, request, sink, redirect_count } => {
            if matches!(request.destination, Destination::Worker | Destination::SharedWorker) {
                if !matches!(request.url.scheme(), "http" | "https") {
                    net.fetch_with_id(id, request, sink);
                    return;
                }
                let next_version = version.registration.upgrade().and_then(|reg| {
                    let ctx = reg.context.upgrade()?;
                    let matched = ctx.service_workers.matching(
                        request.url.as_str(),
                        reg.partition.as_deref(),
                        reg.site,
                    )?;
                    let next = matched.active.borrow().clone()?;
                    if next.id != version.id {
                        for worker in ctx.service_workers.live_worker_clients() {
                            if worker.id == resulting_client_id || worker.id == client_id {
                                worker.set_controller(Some(next.clone()));
                                break;
                            }
                        }
                    }
                    Some(next)
                });
                match next_version {
                    Some(next) => {
                        LoadRoute { version: next, client_id, resulting_client_id, preload: None }
                            .dispatch_with_redirect(&net, id, request, sink, redirect_count);
                    }
                    None => net.fetch_with_id(id, request, sink),
                }
            } else if version.state.get() != State::Redundant
                && matches!(request.url.scheme(), "http" | "https")
                && !is_embedded_content(&request)
            {
                LoadRoute { version, client_id, resulting_client_id, preload: None }
                    .dispatch_with_redirect(&net, id, request, sink, redirect_count);
            } else {
                net.fetch_with_id(id, request, sink);
            }
        }
        SwUp::EventActivity(delta) => {
            let prev = version.active_events.get();
            let next = if delta >= 0 { prev.saturating_add(delta as u32) } else { prev.saturating_sub((-delta) as u32) };
            version.active_events.set(next);
            if next == 0 {
                if let Some(registration) = version.registration.upgrade() {
                    if registration.uninstalling.get() {
                        if !registration.is_busy() {
                            registration.clear_and_notify();
                        }
                    } else if registration.waiting.borrow().is_some() {
                        try_activate(&registration);
                    }
                }
            }
        }
        SwUp::ImportedScript { url, bytes, is_module } => {
            let mut list = version.imported_scripts.borrow_mut();
            if let Some(entry) = list.iter_mut().find(|(u, _, _)| u == &url) {
                entry.1 = bytes;
                entry.2 = is_module;
            } else {
                list.push((url, bytes, is_module));
            }
        }
        SwUp::BackgroundFetchDone { reg_id, id } => {
            if let Some(reg) = version.registration.upgrade() {
                if let Some(context) = reg.context.upgrade() {
                    for client in context.service_workers.live_clients() {
                        let Some(page) = client.page.upgrade() else { continue };
                        if !reg.shares_storage(&client) {
                            continue;
                        }
                        let id = id.clone();
                        post_to_module(&page, false, move |s, glue| {
                            call(s, glue, "bgFetchDone", &[s.number(reg_id as f64), s.string(&id)]);
                        });
                    }
                }
            }
        }
    }
}

pub fn next_focus_seq() -> u64 {
    static NEXT_FOCUS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_FOCUS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn reply_error(name: &str, message: &str) -> Result<String, (String, String)> {
    Err((name.to_owned(), message.to_owned()))
}

fn client_json(client: &ClientInner) -> String {
    let page = client.page.upgrade();
    let hidden = page.as_ref().is_some_and(|p| p.is_hidden());
    // `WindowClient.focused` reflects whether the browsing context has focus (the document or a
    // descendant frame is focused in a visible, focused top-level window).
    let focused = !hidden && page.as_ref().is_some_and(|p| p.hooks().is_none_or(|h| h.window_has_focus()));
    let ancestors = page
        .as_ref()
        .and_then(|p| p.hooks())
        .map_or_else(Vec::new, |h| h.ancestor_origins())
        .into_iter()
        .map(|o| quote(&o))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"id\":{},\"url\":{},\"type\":\"window\",\"frameType\":\"{}\",\"visibilityState\":\"{}\",\"focused\":{},\"ancestorOrigins\":[{}]}}",
        quote(&client.id),
        quote(&client.url),
        if client.nested { "nested" } else if client.auxiliary { "auxiliary" } else { "top-level" },
        if hidden { "hidden" } else { "visible" },
        focused,
        ancestors,
    )
}

fn query(version: &Rc<Version>, kind: QueryKind) -> Result<String, (String, String)> {
    let Some(registration) = version.registration.upgrade() else {
        // An unregistered registration nobody else holds (a worker's own update(): Chrome's TypeError).
        if matches!(kind, QueryKind::Update) {
            return reply_error("TypeError", "Failed to update a ServiceWorker: The registration is gone.");
        }
        return reply_error("InvalidStateError", "The service worker is gone.");
    };
    let Some(context) = registration.context.upgrade() else {
        return reply_error("InvalidStateError", "The browser context is gone.");
    };
    let registry = &context.service_workers;
    match kind {
        QueryKind::SkipWaiting => {
            version.skip_waiting.set(true);
            if registration.waiting.borrow().as_ref().is_some_and(|w| Rc::ptr_eq(w, version)) {
                try_activate(&registration);
            }
            Ok(String::new())
        }
        QueryKind::Claim => {
            let is_active = registration.active.borrow().as_ref().is_some_and(|a| Rc::ptr_eq(a, version));
            if !is_active || !matches!(version.state.get(), State::Activating | State::Activated) {
                return reply_error("InvalidStateError", "Only the active worker can claim clients.");
            }
            let mut losers: Vec<Rc<Registration>> = Vec::new();
            for client in registry.live_clients() {
                if !registration.shares_storage(&client) {
                    continue;
                }
                if !registry.matching(&client.url, client.partition.as_deref(), client.site).is_some_and(|r| Rc::ptr_eq(&r, &registration)) {
                    continue;
                }
                if client.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, version)) {
                    continue;
                }
                if client.page.upgrade().is_some_and(|p| p.bfcache_gate().evict_if_bfcached("serviceworker-clients-claim")) {
                    if let Some(old) = client.controller.borrow().as_ref().and_then(|v| v.registration.upgrade()) {
                        if !losers.iter().any(|r| Rc::ptr_eq(r, &old)) {
                            losers.push(old);
                        }
                    }
                    set_controller(&client, None);
                    continue;
                }
                // The registration that controlled it until now (Clients.claim step 3.2.3).
                if let Some(old) = client.controller.borrow().as_ref().and_then(|v| v.registration.upgrade()) {
                    if !losers.iter().any(|r| Rc::ptr_eq(r, &old)) {
                        losers.push(old);
                    }
                }
                set_controller(&client, Some(version.clone()));
                if let Some(page) = client.page.upgrade() {
                    let json = version.json();
                    post_to_module(&page, false, move |s, glue| {
                        call(s, glue, "controller", &[s.string(&json), s.boolean(true)]);
                    });
                }
            }
            // Its dedicated and shared workers whose script URL it covers, too.
            for worker in registry.live_worker_clients() {
                if worker.origin != registration.origin || worker.partition != registration.partition || worker.site != registration.site {
                    continue;
                }
                if !registry.matching(&worker.scope_url, worker.partition.as_deref(), worker.site).is_some_and(|r| Rc::ptr_eq(&r, &registration)) {
                    continue;
                }
                if worker.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, version)) {
                    continue;
                }
                if let Some(old) = worker.controller.borrow().as_ref().and_then(|v| v.registration.upgrade()) {
                    if !losers.iter().any(|r| Rc::ptr_eq(r, &old)) {
                        losers.push(old);
                    }
                }
                worker.set_controller(Some(version.clone()));
            }
            // A registration that lost a controllee may have a waiting worker that was waiting for it.
            for old in losers {
                if old.waiting.borrow().is_some() {
                    try_activate(&old);
                }
            }
            Ok(String::new())
        }
        QueryKind::MatchAll { include_uncontrolled, kind } => {
            let mut out = String::from("[");
            if matches!(kind.as_str(), "window" | "all") {
                let mut windows: Vec<Rc<ClientInner>> = registry
                    .live_clients()
                    .into_iter()
                    .filter(|client| {
                        client.page.upgrade().is_some_and(|p| !p.bfcache_gate().is_in_bfcache())
                            && registration.shares_storage(client)
                            && (include_uncontrolled
                                || client.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, version)))
                    })
                    .collect();
                windows.sort_by_key(|client| {
                    let (focus_seq, created_id) =
                        client.page.upgrade().map_or((0, u64::MAX), |p| (p.sw_focus_seq(), p.id()));
                    (focus_seq == 0, std::cmp::Reverse(focus_seq), created_id)
                });
                for client in windows {
                    if out.len() > 1 {
                        out.push(',');
                    }
                    out.push_str(&client_json(&client));
                }
            }
            if matches!(kind.as_str(), "worker" | "sharedworker" | "all") {
                for worker in registry.live_worker_clients() {
                    if (kind != "all" && worker.kind != kind)
                        || worker.origin != registration.origin
                        || worker.partition != registration.partition
                        || worker.site != registration.site
                    {
                        continue;
                    }
                    let controlled = worker.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, version));
                    if !include_uncontrolled && !controlled {
                        continue;
                    }
                    if out.len() > 1 {
                        out.push(',');
                    }
                    out.push_str(&worker.json());
                }
            }
            out.push(']');
            Ok(out)
        }
        QueryKind::Get(id) => Ok(registry
            .reserved
            .borrow()
            .iter()
            .find(|(_, orig, res_id)| *res_id == id && orig.ascii_serialization() == registration.origin)
            .map(|(_, _, res_id)| {
                format!(
                    "{{\"id\":{},\"url\":\"\",\"type\":\"window\",\"frameType\":\"nested\",\"visibilityState\":\"visible\",\"focused\":false,\"ancestorOrigins\":[],\"reserved\":true}}",
                    quote(res_id)
                )
            })
            .or_else(|| {
                registry
                    .live_clients()
                    .iter()
                    .find(|c| {
                        c.id == id
                            && registration.shares_storage(c)
                            && c.page.upgrade().is_some_and(|p| !p.bfcache_gate().is_in_bfcache())
                    })
                    .map(|c| client_json(c))
            })
            .or_else(|| {
                registry
                    .live_worker_clients()
                    .iter()
                    .find(|w| w.id == id && w.origin == registration.origin && w.partition == registration.partition && w.site == registration.site)
                    .map(|w| w.json())
            })
            .unwrap_or_else(|| "null".to_owned())),
        QueryKind::Unregister => Ok(unregister(&registration).to_string()),
        QueryKind::NavigateClient { client: id, url } => {
            let Some(c) = registry
                .live_clients()
                .into_iter()
                .find(|c| c.id == id && registration.shares_storage(c))
            else {
                return reply_error("TypeError", "Failed to execute 'navigate' on 'WindowClient': Client is gone.");
            };
            let Some(page) = c.page.upgrade() else {
                return reply_error("TypeError", "Failed to execute 'navigate' on 'WindowClient': Client is gone.");
            };
            let same_origin = pyro_net::Url::parse(&url)
                .ok()
                .is_some_and(|u| u.origin().ascii_serialization() == registration.origin);
            page.navigate(crate::page::NavigationRequest {
                url,
                target: None,
                method: "GET".into(),
                body: None,
                content_type: None,
                opener: false,
                popup: None,
                window_features: Default::default(),
                referrer_policy: None,
                source: None,
                form_entries: None,
                replace: false,
                user_initiated: false,
                creator_base_url: None,
            });
            Ok(if same_origin { client_json(&c) } else { "null".into() })
        }
        // The Update algorithm for the registration, started by one of its workers. Ignored while a
        // job is under way (the registering job's own script evaluation, an earlier update). The job
        // fetches on the network of the document that registered the worker, which a worker has no
        // other way to reach; with that document gone nothing is fetched. The promise settles when
        // this answer arrives, not when the job ends (Chrome settles it after the job, and rejects
        // with a TypeError when the script fails): the worker has no settle path for a job that
        // outlives the query. A call inside the cooldown fetches nothing and resolves.
        QueryKind::Update => {
            // The registration was unregistered: Chrome rejects with a TypeError and fetches nothing.
            if registration.uninstalling.get() {
                return reply_error("TypeError", "Failed to update a ServiceWorker: The registration is uninstalling.");
            }
            // Update step 5: the installing worker itself may not.
            if version.state.get() == State::Installing {
                return reply_error("InvalidStateError", "Failed to update a ServiceWorker: The installing worker cannot update.");
            }
            let cooled = registration.last_worker_update.get().is_none_or(|t| t.elapsed() >= WORKER_UPDATE_COOLDOWN);
            if !registration.updating.get() && cooled {
                let page = version.owner.upgrade().filter(|p| !p.is_disposed());
                let newest = registration.newest().and_then(|v| pyro_net::Url::parse(&v.script_url).ok());
                if let (Some(page), Some(url)) = (page, newest) {
                    registration.last_worker_update.set(Some(std::time::Instant::now()));
                    update(&page, &registration, url, Settle::none(), false);
                }
            }
            Ok(String::new())
        }
        QueryKind::Preload { op, value } => preload_op(&registration, &op, &value),
        QueryKind::ShowNotification { title, tag, options_json, data } => {
            if registration.site == SiteContext::CrossSite {
                return Err(("TypeError".into(), "No notification permission has been granted for this origin.".into()));
            }
            let granted = registration
                .context
                .upgrade()
                .is_some_and(|ctx| ctx.state(Some(&registration.origin), "notifications") == crate::navigator_extras::PermissionSetting::Granted);
            if !granted {
                return Err(("TypeError".into(), "No notification permission has been granted for this origin.".into()));
            }
            store_notification(&registration, title, tag, options_json, data);
            Ok(String::new())
        }
        QueryKind::GetNotifications { .. } => Ok(String::new()),
        QueryKind::CloseNotification(nid) => {
            registration.notifications.borrow_mut().retain(|n| n.id != nid);
            Ok(String::new())
        }
        QueryKind::ContentIndexAdd { id, json } => {
            content_index_add(&registration, id, json);
            Ok(String::new())
        }
        QueryKind::ContentIndexDelete { id } => {
            content_index_delete(&registration, &id);
            Ok(String::new())
        }
        QueryKind::ContentIndexGetAll => Ok(content_index_get_all(&registration)),
        QueryKind::Navigate { .. } => reply_error("TypeError", "Navigation is not supported."),
    }
}

fn start_client_navigate(
    version: &Rc<Version>,
    query_id: u64,
    client_id: &str,
    url: String,
) -> Result<(), (String, String)> {
    let Some(registration) = version.registration.upgrade() else {
        return Err(("TypeError".into(), "The service worker is gone.".into()));
    };
    let is_active = registration.active.borrow().as_ref().is_some_and(|a| Rc::ptr_eq(a, version));
    if !is_active || !matches!(version.state.get(), State::Activating | State::Activated) {
        return Err(("TypeError".into(), "Only the active service worker can navigate clients.".into()));
    }
    let Some(context) = registration.context.upgrade() else {
        return Err(("TypeError".into(), "The browser context is gone.".into()));
    };
    let registry = &context.service_workers;
    let Some(client) = registry.live_clients().into_iter().find(|c| c.id == client_id && registration.shares_storage(c)) else {
        return Err(("TypeError".into(), "Could not locate window client.".into()));
    };
    let controlled = client.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, version));
    if !controlled {
        return Err(("TypeError".into(), "This client is not controlled by the active service worker.".into()));
    }
    let Some(page) = client.page.upgrade().filter(|p| !p.is_disposed()) else {
        return Err(("TypeError".into(), "The window client is closed.".into()));
    };
    if page.is_prerendering() && !page.is_nested_frame() {
        return Err(("TypeError".into(), "Failed to execute 'navigate' on 'WindowClient': Cannot navigate a prerendered page.".into()));
    }
    let parsed_url = pyro_net::Url::parse(&url).map_err(|_| ("TypeError".into(), "Invalid URL.".into()))?;
    if version.allowlist.as_ref().is_some_and(|policy| policy.check(&parsed_url, &parsed_url, false).blocked) {
        return Err(("TypeError".into(), "Navigation blocked by Service Worker Connection-Allowlist.".into()));
    }
    if crate::csp::allowlist_guard(&page, &parsed_url).is_some_and(|guard| guard.blocks_request()) {
        return Err(("TypeError".into(), "Navigation blocked by Document Connection-Allowlist.".into()));
    }
    let Some(frame_id) = page.request_context().frame_id else {
        return Err(("TypeError".into(), "The window client has no frame.".into()));
    };
    PENDING_NAVIGATES.with(|list| {
        list.borrow_mut().push(PendingNavigate {
            frame_id,
            version_id: version.id,
            query_id,
            sw_origin: registration.origin.clone(),
        });
    });
    page.navigate(crate::page::NavigationRequest {
        url,
        target: None,
        method: "GET".into(),
        body: None,
        content_type: None,
        opener: false,
        popup: None,
        window_features: Default::default(),
        referrer_policy: None,
        source: None,
        form_entries: None,
        replace: false,
        user_initiated: false,
        creator_base_url: None,
    });
    Ok(())
}

/// `NavigationPreloadManager` of `registration` (https://w3c.github.io/ServiceWorker/#navigation-preload-manager):
/// `getState` answers the state as JSON; `enable`, `disable` and `setHeaderValue` (`value`: a
/// ByteString, one char per byte) change it and need an active worker ("InvalidStateError").
fn preload_op(registration: &Registration, op: &str, value: &str) -> Result<String, (String, String)> {
    if op == "getState" {
        return Ok(format!(
            "{{\"enabled\":{},\"headerValue\":{}}}",
            registration.preload_enabled.get(),
            quote(&registration.preload_header.borrow())
        ));
    }
    if registration.active.borrow().is_none() {
        return reply_error("InvalidStateError", "The registration has no active worker.");
    }
    match op {
        "enable" => registration.preload_enabled.set(true),
        "disable" => registration.preload_enabled.set(false),
        "setHeaderValue" => *registration.preload_header.borrow_mut() = value.to_owned(),
        other => return reply_error("TypeError", &format!("unknown navigation preload operation {other}")),
    }
    Ok(String::new())
}

fn deliver_window_message(s: &Scope<'_>, glue: Object<'_>, json: &str, origin: String, message: WireMessage) {
    let (ty, payload) = match crate::structured_clone::decode_with_ports(s, &message) {
        Ok(payload) => ("message", Some(payload)),
        Err(JsError::Terminated) => return,
        Err(_) => ("messageerror", None),
    };
    let Ok(page) = crate::target::page_of(s) else { return };
    let event = crate::event::EventCore::trusted(&page, crate::event::EventInterface::MessageEvent, ty, false, false);
    {
        let mut fields = event.fields.borrow_mut();
        fields.set_sender_origin(origin);
        if let Some((data, ports)) = payload {
            fields.message_data = Some(Persistent::new(s, data));
            fields.message_ports = ports.map(|p| Persistent::new(s, p.value()));
        }
    }
    match crate::event::wrap_event(s, &event) {
        Ok(object) => call(s, glue, "message", &[s.string(json), object.value()]),
        Err(error) => s.report_exception(&error),
    }
}

fn post_to_client(
    version: &Rc<Version>,
    client: &str,
    message: WireMessage,
    reserved_only: bool,
    queued: crate::service_worker_scope::Queued,
) {
    let Some(registration) = version.registration.upgrade() else { return };
    let Some(context) = registration.context.upgrade() else { return };
    let reserved_matches = || {
        context
            .service_workers
            .reserved
            .borrow()
            .iter()
            .any(|(_, orig, res_id)| res_id == client && orig.ascii_serialization() == registration.origin)
    };
    if reserved_only && reserved_matches() {
        let json = version.json();
        let origin = registration.origin.clone();
        let client_id = client.to_owned();
        PENDING_CLIENT_MESSAGES.with(|list| {
            let mut list = list.borrow_mut();
            if list.len() >= 128 {
                list.remove(0);
            }
            list.push(PendingClientMessage {
                client_id,
                origin,
                version_json: json,
                message,
                _queued: queued,
            });
        });
        return;
    }
    if let Some(client) = context.service_workers.live_clients().into_iter().find(|c| c.id == client) {
        if !registration.shares_storage(&client) {
            return;
        }
        let Some(page) = client.page.upgrade() else { return };
        if page.bfcache_gate().evict_if_bfcached("serviceworker-client-postmessage") {
            return;
        }
        let (json, origin) = (version.json(), registration.origin.clone());
        post_to_module(&page, true, move |s, glue| {
            drop(queued);
            deliver_window_message(s, glue, &json, origin, message);
        });
        return;
    }
    if let Some(worker) = context.service_workers.live_worker_clients().into_iter().find(|w| w.id == client) {
        if worker.origin != registration.origin || worker.partition != registration.partition || worker.site != registration.site {
            return;
        }
        let (json, origin) = (version.json(), registration.origin.clone());
        let link = worker.link.clone();
        let poster = link.worker_poster.lock().unwrap().clone();
        if let Some(poster) = poster {
            poster(Box::new(move || {
                drop(queued);
                deliver_worker_sw_message(&json, origin, message);
            }));
        } else {
            link.pending_messages.lock().unwrap().push((json, origin, message, queued));
        }
        return;
    }
    if reserved_matches() {
        let json = version.json();
        let origin = registration.origin.clone();
        let client_id = client.to_owned();
        PENDING_CLIENT_MESSAGES.with(|list| {
            let mut list = list.borrow_mut();
            if list.len() >= 128 {
                list.remove(0);
            }
            list.push(PendingClientMessage {
                client_id,
                origin,
                version_json: json,
                message,
                _queued: queued,
            });
        });
    }
}

/// A worker's `registration.waiting.postMessage(...)`: delivered to that version's realm as an
/// `ExtendableMessageEvent` whose `source` is the sender's `ServiceWorker`. Only a version of the
/// sender's own registration is reachable (its `registration` object lists no other), and a
/// redundant one is gone.
fn post_to_version(
    from: &Rc<Version>,
    target: u64,
    message: WireMessage,
    origin_key: &str,
    queued: crate::service_worker_scope::Queued,
) {
    let Some(target) = VERSIONS.with(|v| v.borrow().get(&target).and_then(Weak::upgrade)) else { return };
    let same = match (from.registration.upgrade(), target.registration.upgrade()) {
        (Some(a), Some(b)) => Rc::ptr_eq(&a, &b),
        _ => false,
    };
    if !same || target.state.get() == State::Redundant {
        return;
    }
    let (source, origin_key) = (format!("{{\"worker\":{}}}", from.json()), origin_key.to_owned());
    target.enqueue_message(move |s, _page| {
        drop(queued);
        crate::service_worker_scope::message(s, &message, Some(&source), &origin_key);
    });
}

fn lifecycle_done(version: &Rc<Version>, kind: Lifecycle, ok: bool) {
    let Some(registration) = version.registration.upgrade() else { return };
    match kind {
        Lifecycle::Install => {
            if !registration.installing.borrow().as_ref().is_some_and(|v| Rc::ptr_eq(v, version)) {
                return;
            }
            registration.installing.take();
            if !ok {
                registration.notify();
                version.redundant();
                end_update(&registration);
                return;
            }
            let old = registration.waiting.replace(Some(version.clone()));
            version.set_state(State::Installed);
            registration.notify();
            if let Some(old) = old {
                old.redundant();
            }
            try_activate(&registration);
            end_update(&registration);
        }
        Lifecycle::Activate => {
            if !registration.active.borrow().as_ref().is_some_and(|v| Rc::ptr_eq(v, version)) {
                return;
            }
            version.set_state(State::Activated);
            registration.cookies.activated();
            registration.notify();
        }
    }
}

fn try_activate(registration: &Rc<Registration>) {
    let Some(waiting) = registration.waiting.borrow().clone() else { return };
    if let Some(active) = registration.active.borrow().clone() {
        if active.state.get() == State::Activating || active.active_events.get() > 0 {
            return;
        }
        if !waiting.skip_waiting.get() && active.controls_any() {
            return;
        }
    }
    let Some(context) = registration.context.upgrade() else { return };
    registration.waiting.take();
    let old = registration.active.replace(Some(waiting.clone()));
    waiting.state.set(State::Activating);
    if let Some(handle) = waiting.thread.borrow().clone() { registration.cookies.activating(waiting.id, handle); }
    // The registrations' clients see the new active worker before `controllerchange` fires
    // (Activate: "set registration's active worker", then "Handle ... controllerchange").
    registration.notify();
    if let Some(old) = &old {
        // Its clients move to the new worker.
        for client in context.service_workers.live_clients() {
            if client.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, old)) {
                set_controller(&client, Some(waiting.clone()));
                if let Some(page) = client.page.upgrade() {
                    let json = waiting.json();
                    post_to_module(&page, false, move |s, glue| {
                        call(s, glue, "controller", &[s.string(&json), s.boolean(true)]);
                    });
                }
            }
        }
        for worker in context.service_workers.live_worker_clients() {
            if worker.controller.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, old)) {
                worker.set_controller(Some(waiting.clone()));
            }
        }
        old.redundant();
        registration.notify();
    }
    waiting.run(|s, _| crate::service_worker_scope::lifecycle(s, Lifecycle::Activate));
}

/// The update job ended: the next queued register job runs; with none, a
/// registration that holds no version goes away.
fn end_update(registration: &Rc<Registration>) {
    registration.updating.set(false);
    loop {
        let Some((page, url, module, update_via_cache, settle)) = registration.jobs.borrow_mut().pop_front() else { break };
        let Some(page) = page.upgrade().filter(|p| !p.is_disposed()) else { continue };
        let same = registration.newest().is_some_and(|v| v.script_url == url.as_str() && v.module == module)
            && *registration.update_via_cache.borrow() == update_via_cache;
        if same {
            settle.registration(registration);
            continue;
        }
        if *registration.update_via_cache.borrow() != update_via_cache {
            registration.set_pending_update_via_cache(update_via_cache);
        }
        registration.module.set(module);
        update(&page, registration, url, settle, true);
        if registration.updating.get() {
            return;
        }
    }
    forget_if_empty(registration);
}

/// A registration whose every version failed goes away.
fn forget_if_empty(registration: &Rc<Registration>) {
    if registration.newest().is_none() {
        if let Some(context) = registration.context.upgrade() {
            context.service_workers.remove(registration);
        }
    }
}

/// Every client controlled by a version of `registration` loses its controller, and its page hears of it
/// (`controllerchange`).
fn release_clients(context: &crate::navigator_extras::ContextServices, registration: &Registration) {
    let versions: Vec<Rc<Version>> =
        [&registration.installing, &registration.waiting, &registration.active].iter().filter_map(|slot| slot.borrow().clone()).collect();
    let ours = |controller: &RefCell<Option<Rc<Version>>>| {
        controller.borrow().as_ref().is_some_and(|c| versions.iter().any(|v| Rc::ptr_eq(v, c)))
    };
    for client in context.service_workers.live_clients() {
        if !ours(&client.controller) {
            continue;
        }
        set_controller(&client, None);
        if let Some(page) = client.page.upgrade() {
            post_to_module(&page, false, move |s, glue| call(s, glue, "controller", &[s.null(), s.boolean(true)]));
        }
    }
    for worker in context.service_workers.live_worker_clients() {
        if ours(&worker.controller) {
            worker.set_controller(None);
        }
    }
}

fn unregister(registration: &Rc<Registration>) -> bool {
    if registration.uninstalling.replace(true) {
        return false;
    }
    let Some(context) = registration.context.upgrade() else { return false };
    for client in context.service_workers.live_clients() {
        let controlled_by_reg = client
            .controller
            .borrow()
            .as_ref()
            .and_then(|v| v.registration.upgrade())
            .is_some_and(|r| r.id == registration.id);
        if controlled_by_reg
            && client.page.upgrade().is_some_and(|p| p.bfcache_gate().evict_if_bfcached("serviceworker-unregister"))
        {
            set_controller(&client, None);
        }
    }
    context.service_workers.remove(registration);
    if !registration.is_busy() {
        registration.clear_and_notify();
    } else {
        context.service_workers.uninstalling.borrow_mut().push(registration.clone());
    }
    true
}

// ---------------------------------------------------------------------------
// Register and update.

/// A registration's operation from a document that is no longer fully active (its frame was
/// removed or navigated) would settle in a task that never runs: it rejects at once instead, with
/// Chromium's InvalidStateError.
fn not_fully_active(page: &PageDom, what: &str) -> JsResult<()> {
    if page.is_fully_active() {
        return Ok(());
    }
    Err(JsError::dom("InvalidStateError", &format!("Failed to {what}: No associated provider is available.")))
}

/// Settles one page-side request (`register`, `update`, ...) in a task.
#[derive(Clone)]
struct Settle {
    page: Weak<PageDom>,
    id: u64,
    /// The realm whose module made the promise: an isolated world's calls
    /// settle there, not in the main world. None: nobody waits for the answer (a worker's own
    /// `update()`, which its realm answers at once).
    realm: Option<WeakRealm>,
    /// When set, settles on a worker thread via `WORKER_SW_REALM` instead of `page`.
    worker_poster: Option<crate::page::RemotePoster>,
    match_ctx: Option<(String, Option<String>, SiteContext)>,
}

impl Settle {
    fn none() -> Self {
        Self { page: Weak::new(), id: 0, realm: None, worker_poster: None, match_ctx: None }
    }

    fn window(page: &Rc<PageDom>, id: u64, realm: WeakRealm) -> Self {
        Self { page: Rc::downgrade(page), id, realm: Some(realm), worker_poster: None, match_ctx: None }
    }

    fn worker(
        id: u64,
        poster: crate::page::RemotePoster,
        url: String,
        partition: Option<String>,
        site: SiteContext,
    ) -> Self {
        Self {
            page: Weak::new(),
            id,
            realm: None,
            worker_poster: Some(poster),
            match_ctx: Some((url, partition, site)),
        }
    }

    fn done(&self, result: Result<String, (String, String)>) {
        let id = self.id;
        if let Some(poster) = &self.worker_poster {
            (poster)(Box::new(move || {
                post_to_worker_module(move |s, glue| settle(s, glue, id, result));
            }));
            return;
        }
        let Some(page) = self.page.upgrade() else { return };
        let realm = self.realm.clone();
        let weak = Rc::downgrade(&page);
        page.post_task(Box::new(move || {
            let Some(page) = weak.upgrade().filter(|p| !p.is_disposed()) else { return };
            let Some(realm) = realm.and_then(|realm| realm.upgrade()) else { return };
            let Ok(s) = realm.scope() else { return };
            let Some(glue) = existing(&s, &page).ok().flatten() else { return };
            settle(&s, glue, id, result);
        }));
    }

    fn registration(&self, registration: &Registration) {
        let matches = if let Some((url, partition, site)) = &self.match_ctx {
            registration
                .context
                .upgrade()
                .and_then(|ctx| ctx.service_workers.matching(url, partition.as_deref(), *site))
                .is_some_and(|r| r.id == registration.id)
        } else {
            self.page.upgrade().and_then(|p| p.sw_client.borrow().clone()).is_some_and(|c| {
                registration
                    .context
                    .upgrade()
                    .and_then(|ctx| ctx.service_workers.matching(&c.url, c.partition.as_deref(), c.site))
                    .is_some_and(|r| r.id == registration.id)
            })
        };
        self.done(Ok(format!("{{\"reg\":{}}}", registration.json(matches))));
    }
}

/// Settles promise `id` of a realm's module (`settle` of its glue).
fn settle(s: &Scope<'_>, glue: Object<'_>, id: u64, result: Result<String, (String, String)>) {
    match result {
        Ok(json) => call(s, glue, "settle", &[s.number(id as f64), s.boolean(true), s.string(&json)]),
        Err((name, message)) => call(
            s,
            glue,
            "settle",
            &[s.number(id as f64), s.boolean(false), s.undefined(), s.string(&name), s.string(&message)],
        ),
    }
}

fn type_error(message: String) -> JsError {
    JsError::Type(message.into())
}

fn has_encoded_slash(url: &pyro_net::Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    path.contains("%2f") || path.contains("%5c")
}

/// `register(scriptURL, options)`: validated now (a throw rejects the
/// promise), then the update job runs and settles request `id`.
fn register(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    id: u64,
    script: &str,
    scope: Option<String>,
    module: bool,
    update_via_cache: String,
) -> JsResult<()> {
    let prefix = "Failed to register a ServiceWorker";
    // A credentialless document is in an ephemeral partition: Chrome keys its registrations by the
    // partition's nonce, which this registry (matched by site) cannot do. A registration made here
    // would be shared with the normal partition and its worker would fetch with the normal cookie
    // jar, so the partition has no service workers at all.
    if page.is_credentialless() {
        return Err(JsError::dom(
            "SecurityError",
            format!("{prefix}: Service workers are not available to a credentialless document."),
        ));
    }
    if page.is_window_closed() || !page.is_active_document() {
        return Err(JsError::dom(
            "SecurityError",
            format!("{prefix}: The document is in an invalid state."),
        ));
    }
    let client = client_of(page)
        .ok_or_else(|| JsError::dom("SecurityError", format!("{prefix}: The document is in an invalid state.")))?;
    let base = page.dom.borrow().document_base_url(page.document()).ok().map(str::to_owned);
    let base = base.and_then(|b| pyro_net::Url::parse(&b).ok());
    let parse = |input: &str, base: Option<&pyro_net::Url>| pyro_net::Url::options().base_url(base).parse(input);
    let mut script_url =
        parse(script, base.as_ref()).map_err(|_| type_error(format!("{prefix}: The URL '{script}' is invalid.")))?;
    // Register: the script URL's fragment is dropped (the worker's `scriptURL` has none).
    script_url.set_fragment(None);
    if !matches!(script_url.scheme(), "http" | "https") {
        return Err(type_error(format!("{prefix}: The URL protocol of the script ('{script_url}') is not supported.")));
    }
    if has_encoded_slash(&script_url) {
        return Err(type_error(format!(
            "{prefix}: The provided scriptURL ('{script_url}') includes a disallowed escape character."
        )));
    }
    let mut scope_url = match &scope {
        Some(scope) => {
            parse(scope, base.as_ref()).map_err(|_| type_error(format!("{prefix}: The URL '{scope}' is invalid.")))?
        }
        None => parse("./", Some(&script_url)).map_err(|_| type_error(format!("{prefix}: invalid scope")))?,
    };
    scope_url.set_fragment(None);
    if !matches!(scope_url.scheme(), "http" | "https") {
        return Err(type_error(format!("{prefix}: The URL protocol of the scope ('{scope_url}') is not supported.")));
    }
    if has_encoded_slash(&scope_url) {
        return Err(type_error(format!(
            "{prefix}: The provided scope ('{scope_url}') includes a disallowed escape character."
        )));
    }
    if tuple_origin(&script_url).as_deref() != Some(client.origin.as_str()) {
        return Err(JsError::dom(
            "SecurityError",
            format!(
                "{prefix}: The origin of the provided scriptURL ('{}') does not match the current origin ('{}').",
                script_url.origin().ascii_serialization(),
                client.origin
            ),
        ));
    }
    if tuple_origin(&scope_url).as_deref() != Some(client.origin.as_str()) {
        return Err(JsError::dom(
            "SecurityError",
            format!(
                "{prefix}: The origin of the provided scope ('{}') does not match the current origin ('{}').",
                scope_url.origin().ascii_serialization(),
                client.origin
            ),
        ));
    }
    // CSP3 "Does request violate policy?" for the registering document's policies, as for
    // `new Worker`: `worker-src`, then `child-src`, `script-src`, `default-src`. A blocked script
    // is a SecurityError (Chrome) and the violation is reported at the document. The script
    // fetch's own redirects are an error mode here, so no guard is needed past this check.
    // The creator's `Connection-Allowlist` is not part of this check: it governs the script's
    // fetch (`allowlist_guard` in `update`), which fails the registration with a TypeError.
    let blocked = crate::csp::policy_list(page).is_some_and(|list| {
        let mut policies = (*list).clone();
        policies.allowlist = None;
        !policies.is_empty()
            && crate::csp::check_request_with(
                page,
                std::sync::Arc::new(policies),
                pyro_net::csp::CspRequest::new(script_url.clone(), pyro_net::csp::RequestDest::ServiceWorker),
                None,
            )
            .is_err()
    });
    if blocked {
        return Err(JsError::dom(
            "SecurityError",
            format!(
                "{prefix}: Refused to load the service worker script '{script_url}' because it violates the document's Content Security Policy."
            ),
        ));
    }
    if crate::worker::is_held() {
        return Err(JsError::dom(
            "NotSupportedError",
            format!("{prefix}: Service workers cannot start in a prepared template."),
        ));
    }
    let settle = Settle::window(page, id, s.realm().downgrade());
    let context = page.context_services();
    finish_register(
        page,
        &context,
        &client.origin,
        &client.partition,
        client.site,
        script_url,
        scope_url,
        module,
        update_via_cache,
        settle,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_register(
    page: &Rc<PageDom>,
    context: &Rc<ContextServices>,
    origin: &str,
    partition: &Option<String>,
    site: SiteContext,
    script_url: pyro_net::Url,
    scope_url: pyro_net::Url,
    module: bool,
    update_via_cache: String,
    settle: Settle,
) -> JsResult<()> {
    let prefix = "Failed to register a ServiceWorker";
    let registry = &context.service_workers;
    let scope = scope_url.to_string();
    let existing = registry
        .registrations
        .borrow()
        .iter()
        .find(|r| r.scope == scope && r.shares_storage_key(origin, partition.as_deref(), site) && !r.uninstalling.get())
        .cloned();
    let registration = match existing {
        Some(registration) => {
            let same = registration.newest().is_some_and(|v| v.script_url == script_url.as_str() && v.module == module)
                && *registration.update_via_cache.borrow() == update_via_cache;
            if registration.updating.get() {
                // Jobs on one registration run one after another.
                if registration.jobs.borrow().len() >= MAX_QUEUED_JOBS {
                    return Err(JsError::dom(
                        "QuotaExceededError",
                        format!("{prefix}: Too many pending registrations."),
                    ));
                }
                registration.jobs.borrow_mut().push_back((Rc::downgrade(page), script_url, module, update_via_cache, settle));
                return Ok(());
            }
            if same {
                settle.registration(&registration);
                return Ok(());
            }
            if *registration.update_via_cache.borrow() != update_via_cache {
                registration.set_pending_update_via_cache(update_via_cache);
            }
            registration
        }
        None => {
            if registry.registrations.borrow().len() >= MAX_REGISTRATIONS {
                return Err(JsError::dom("QuotaExceededError", format!("{prefix}: Too many registrations.")));
            }
            let registration = Rc::new(Registration {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                scope,
                origin: origin.to_owned(),
                partition: partition.clone(),
                site,
                cookies: crate::cookie_store::subscriptions::Subscriptions::new(
                    scope_url, partition.clone(), site, page.net.borrow().as_ref().map(|net| net.cookies()),
                ),
                update_via_cache: RefCell::new(update_via_cache),
                pending_update_via_cache: RefCell::new(None),
                module: Cell::new(module),
                installing: RefCell::new(None),
                waiting: RefCell::new(None),
                active: RefCell::new(None),
                context: Rc::downgrade(context),
                uninstalling: Cell::new(false),
                seq: Cell::new(0),
                updating: Cell::new(false),
                jobs: RefCell::new(VecDeque::new()),
                evaluating: RefCell::new(None),
                preload_enabled: Cell::new(false),
                preload_header: RefCell::new("true".to_owned()),
                last_worker_update: Cell::new(None),
                soft_update_scheduled: Cell::new(false),
                notifications: RefCell::new(Vec::new()),
                content_index: RefCell::new(Vec::new()),
            });
            registry.registrations.borrow_mut().push(registration.clone());
            registration
        }
    };
    registration.module.set(module);
    update(page, &registration, script_url, settle, true);
    Ok(())
}

/// The Update algorithm: fetches the script on `page`'s network and, when it
/// is new, starts a version and installs it.
fn update(
    page: &Rc<PageDom>,
    registration: &Rc<Registration>,
    script_url: pyro_net::Url,
    settle: Settle,
    from_register: bool,
) {
    let Some(net) = page.net.borrow().clone() else {
        settle.done(reply_error("InvalidStateError", "The page has no network."));
        end_update(registration);
        return;
    };
    // Not the page's poster: the job outlives a navigation of the page.
    let Some(poster) = page.thread_poster() else {
        settle.done(reply_error("InvalidStateError", "The page cannot receive tasks."));
        end_update(registration);
        return;
    };
    registration.updating.set(true);
    let mut request = Request::get(script_url.clone(), Destination::ServiceWorker);
    request.mode = RequestMode::SameOrigin;
    request.credentials = if registration.module.get() {
        pyro_net::Credentials::Omit
    } else {
        pyro_net::Credentials::SameOrigin
    };
    request.origin = Some(registration.origin.clone());
    request.referrer = page.document_url_parsed();
    request.referrer_policy = page.referrer_policy();
    request.frame_id = page.request_context().frame_id;
    request.max_body = Some(MAX_SCRIPT_BYTES);
    // The creator's `Connection-Allowlist` governs the script's fetch, as a navigation's.
    request.csp = crate::csp::allowlist_guard(page, &script_url);
    // A redirect would take the body from a URL the max scope was not computed for.
    request.redirect = pyro_net::RedirectMode::Error;
    request.cache =
        if registration.effective_update_via_cache() == "all" { pyro_net::CacheMode::Default } else { pyro_net::CacheMode::NoCache };
    request.headers.insert("service-worker", pyro_net::http::HeaderValue::from_static("script"));
    page.apply_request_defaults(&mut request);
    // The script is fetched by the browser, not a document: no UA client hints go with it (an empty
    // set is "overridden without metadata": the low-entropy ones are not added) unless the page has
    // its own metadata override. Its headers are what the update tests read back from the worker.
    if request.defaults.client_hints.is_none() {
        request.defaults.client_hints = Some(Arc::new(Vec::new()));
    }
    request.top_level_site = registration.partition.clone();
    request.cross_site_ancestor = registration.site == SiteContext::CrossSite;
    #[derive(Default)]
    struct Fetched {
        head: Option<pyro_net::ResponseHead>,
        body: Vec<u8>,
        done: bool,
    }
    let fetched = Arc::new(Mutex::new(Fetched::default()));
    let (page_weak, registration_weak) = (Rc::downgrade(page), Rc::downgrade(registration));
    // The continuation runs on this thread; the sink, on the I/O thread.
    let finish: Finisher = Rc::new(RefCell::new(Some(Box::new(move |result| {
        let Some(registration) = registration_weak.upgrade() else { return };
        match page_weak.upgrade().filter(|p| !p.is_disposed()) {
            Some(page) => fetched_script(&page, &registration, script_url, result, settle, from_register),
            // The page that started the job is gone: the job ends, and the next one runs.
            None => end_update(&registration),
        }
    }))));
    let token = FINISHERS.with(|f| {
        let mut f = f.borrow_mut();
        let token = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        f.insert(token, finish);
        token
    });
    let sink_state = fetched.clone();
    // Answers the job once; a sink dropped unanswered fails it.
    let mut report = Some(Report { poster, token, result: None });
    net.fetch(
        request,
        Box::new(move |event| {
            let result = {
                let mut state = sink_state.lock().unwrap_or_else(|e| e.into_inner());
                if state.done {
                    return;
                }
                match event {
                    ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. } => {
                        state.done = true;
                        Err("redirected".to_owned())
                    }
                    ResponseEvent::Response(head) => {
                        state.head = Some(head);
                        return;
                    }
                    ResponseEvent::Data(bytes) => {
                        state.body.extend_from_slice(&bytes);
                        return;
                    }
                    ResponseEvent::Finished { .. } => {
                        state.done = true;
                        match state.head.take() {
                            Some(head) => Ok((head, Bytes::from(std::mem::take(&mut state.body)))),
                            None => Err("no response".to_owned()),
                        }
                    }
                    ResponseEvent::Failed(error) => {
                        state.done = true;
                        // The redirect mode "error": the script is behind a redirect.
                        Err(if matches!(error, pyro_net::NetError::RedirectNotAllowed) { "redirected".to_owned() } else { error.to_string() })
                    }
                }
            };
            if let Some(mut report) = report.take() {
                report.result = Some(result);
            }
        }),
    );
}

/// The end of a script fetch, posted to the browser thread when dropped.
struct Report {
    poster: crate::page::RemotePoster,
    token: u64,
    result: Option<Result<(pyro_net::ResponseHead, Bytes), String>>,
}

impl Drop for Report {
    fn drop(&mut self) {
        let result = self.result.take().unwrap_or_else(|| Err("cancelled".to_owned()));
        let token = self.token;
        (self.poster)(Box::new(move || {
            let finish = FINISHERS.with(|f| f.borrow_mut().remove(&token));
            if let Some(finish) = finish.and_then(|f| f.take()) {
                finish(result);
            }
        }));
    }
}

type Finisher = Rc<RefCell<Option<Box<dyn FnOnce(Result<(pyro_net::ResponseHead, Bytes), String>)>>>>;

thread_local! {
    /// Script fetches waiting for their answer on this thread.
    static FINISHERS: RefCell<FxHashMap<u64, Finisher>> = RefCell::default();
}

fn is_javascript_mime(mime: &str) -> bool {
    matches!(
        mime,
        "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "application/ecmascript"
            | "application/x-ecmascript"
            | "text/ecmascript"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
    )
}

/// The directory of `url`'s path: the default maximum scope.
fn directory(url: &pyro_net::Url) -> String {
    let path = url.path();
    match path.rfind('/') {
        Some(i) => path[..=i].to_owned(),
        None => "/".to_owned(),
    }
}

fn fetched_script(
    page: &Rc<PageDom>,
    registration: &Rc<Registration>,
    script_url: pyro_net::Url,
    result: Result<(pyro_net::ResponseHead, Bytes), String>,
    settle: Settle,
    from_register: bool,
) {
    let prefix =
        format!("Failed to register a ServiceWorker for scope ('{}') with script ('{script_url}')", registration.scope);
    let fail = |error: Result<String, (String, String)>| {
        registration.rollback_update_via_cache();
        settle.done(error);
        end_update(registration);
    };
    if registration.uninstalling.get() {
        return fail(reply_error(
            "AbortError",
            &format!("{prefix}: The service worker installation was aborted."),
        ));
    }
    let (head, body) = match result {
        Ok(found) => found,
        // Fetch with the redirect mode "error": `register()` rejects redirects with SecurityError, while `update()` rejects with TypeError.
        Err(error) if error == "redirected" => {
            return fail(reply_error(
                if from_register { "SecurityError" } else { "TypeError" },
                &format!("{prefix}: The script resource is behind a redirect, which is disallowed."),
            ))
        }
        Err(_) => {
            return fail(reply_error(
                "TypeError",
                &format!("{prefix}: An unknown error occurred when fetching the script."),
            ))
        }
    };
    if !head.status.is_success() {
        return fail(reply_error(
            "TypeError",
            &format!(
                "{prefix}: A bad HTTP response code ({}) was received when fetching the script.",
                head.status.as_u16()
            ),
        ));
    }
    if !is_javascript_mime(&head.mime) {
        return fail(reply_error(
            "SecurityError",
            &format!("{prefix}: The script has an unsupported MIME type ('{}').", head.mime),
        ));
    }
    let max_scope = match head.headers.get("service-worker-allowed").and_then(|v| v.to_str().ok()) {
        Some(allowed) => match script_url.join(allowed) {
            // The header's value is parsed against the script's URL and must stay on its origin.
            Ok(url) if url.origin() != script_url.origin() => {
                return fail(reply_error(
                    "SecurityError",
                    &format!("{prefix}: The Service-Worker-Allowed header value ('{allowed}') is cross-origin to the script."),
                ))
            }
            Ok(url) => url.path().to_owned(),
            Err(_) => {
                return fail(reply_error(
                    "SecurityError",
                    &format!("{prefix}: The Service-Worker-Allowed header value ('{allowed}') is invalid."),
                ))
            }
        },
        None => directory(&script_url),
    };
    let scope_path = pyro_net::Url::parse(&registration.scope).map(|u| u.path().to_owned()).unwrap_or_default();
    if !scope_path.starts_with(&max_scope) {
        return fail(reply_error(
            "SecurityError",
            &format!("{prefix}: The path of the provided scope ('{scope_path}') is not under the max scope allowed ('{max_scope}'). Adjust the scope, move the Service Worker script, or use the Service-Worker-Allowed HTTP header to allow the scope."),
        ));
    }
    if let Some(newest) = registration.newest() {
        if newest.script_url == script_url.as_str()
            && newest.module == registration.module.get()
            && newest.script == body
        {
            let imports = newest.imported_scripts.borrow().clone();
            if imports.is_empty() {
                if registration.commit_update_via_cache() {
                    registration.notify();
                }
                settle.registration(registration);
                end_update(registration);
                return;
            }
            let (Some(net), Some(poster)) = (page.net.borrow().clone(), page.thread_poster()) else {
                if registration.commit_update_via_cache() {
                    registration.notify();
                }
                settle.registration(registration);
                end_update(registration);
                return;
            };
            check_imported_scripts(page, registration, script_url, head, body, imports, net, poster, settle);
            return;
        }
    }
    install_fetched_script(page, registration, script_url, head, body, settle);
}

fn soft_update_page(registration: &Registration) -> Option<Rc<PageDom>> {
    let context = registration.context.upgrade()?;
    let clients = context.service_workers.live_clients();
    clients
        .iter()
        .filter(|c| registration.shares_storage(c))
        .filter_map(|c| c.page.upgrade().filter(|p| !p.is_disposed()))
        .next()
        .or_else(|| {
            clients
                .iter()
                .filter_map(|c| c.page.upgrade().filter(|p| !p.is_disposed()))
                .next()
        })
}

fn run_soft_update(version_id: u64) {
    let Some(version) = VERSIONS.with(|v| v.borrow().get(&version_id).and_then(Weak::upgrade)) else { return };
    let Some(registration) = version.registration.upgrade() else { return };
    registration.soft_update_scheduled.set(false);
    if version.state.get() != State::Activated || registration.updating.get() || registration.uninstalling.get() {
        return;
    }
    let Some(page) = soft_update_page(&registration) else { return };
    let Some(newest) = registration.newest() else { return };
    let Ok(script_url) = pyro_net::Url::parse(&newest.script_url) else { return };
    update(&page, &registration, script_url, Settle::none(), false);
}

fn trigger_soft_update(version_id: u64) {
    let Some(version) = VERSIONS.with(|v| v.borrow().get(&version_id).and_then(Weak::upgrade)) else { return };
    let Some(registration) = version.registration.upgrade() else { return };
    if version.state.get() != State::Activated
        || registration.updating.get()
        || registration.uninstalling.get()
        || registration.soft_update_scheduled.get()
    {
        return;
    }
    let Some(page) = soft_update_page(&registration) else { return };
    if let Some(hooks) = page.hooks() {
        registration.soft_update_scheduled.set(true);
        if hooks.set_media_timer(std::time::Duration::from_millis(200), Box::new(move || run_soft_update(version_id))).is_some() {
            return;
        }
        registration.soft_update_scheduled.set(false);
    }
    run_soft_update(version_id);
}

thread_local! {
    static IMPORT_FINISHERS: RefCell<FxHashMap<u64, Box<dyn FnOnce(bool, bool)>>> = RefCell::default();
}

fn check_imported_scripts(
    page: &Rc<PageDom>,
    registration: &Rc<Registration>,
    script_url: pyro_net::Url,
    head: pyro_net::ResponseHead,
    body: Bytes,
    imports: Vec<(String, Bytes, bool)>,
    net: NetClient,
    poster: crate::RemotePoster,
    settle: Settle,
) {
    let total = imports.len();
    let shared = Arc::new(Mutex::new((total, false, false)));
    let (page_weak, reg_weak) = (Rc::downgrade(page), Rc::downgrade(registration));
    let on_done: Box<dyn FnOnce(bool, bool)> = Box::new(move |changed, any_failed| {
        let Some(registration) = reg_weak.upgrade() else { return };
        if !changed {
            if registration.commit_update_via_cache() {
                registration.notify();
            }
            settle.registration(&registration);
            end_update(&registration);
            return;
        }
        if any_failed {
            registration.rollback_update_via_cache();
            settle.done(reply_error("TypeError", "An imported script failed to load during service worker update."));
            end_update(&registration);
            return;
        }
        match page_weak.upgrade().filter(|p| !p.is_disposed()) {
            Some(page) => install_fetched_script(&page, &registration, script_url, head, body, settle),
            None => end_update(&registration),
        }
    });
    let token = IMPORT_FINISHERS.with(|f| {
        let token = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        f.borrow_mut().insert(token, on_done);
        token
    });
    let cache_mode = if registration.effective_update_via_cache() == "none" {
        pyro_net::CacheMode::NoCache
    } else {
        pyro_net::CacheMode::Default
    };
    let origin = registration.origin.clone();
    let partition = registration.partition.clone();
    let cross_site = registration.site == SiteContext::CrossSite;
    let referrer = pyro_net::Url::parse(&registration.newest().map(|v| v.script_url.clone()).unwrap_or_default()).ok();

    for (import_url_str, old_bytes, is_module) in imports {
        let Ok(import_url) = pyro_net::Url::parse(&import_url_str) else {
            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
            g.2 = true;
            g.0 -= 1;
            if g.0 == 0 {
                let (changed, failed) = (g.1, g.2);
                drop(g);
                let poster = poster.clone();
                poster(Box::new(move || {
                    if let Some(cb) = IMPORT_FINISHERS.with(|m| m.borrow_mut().remove(&token)) {
                        cb(changed, failed);
                    }
                }));
            }
            continue;
        };
        let dest = if is_module { Destination::ServiceWorker } else { Destination::Script };
        let mut req = Request::get(import_url, dest);
        req.mode = if is_module { RequestMode::Cors } else { RequestMode::NoCors };
        req.credentials = if is_module { pyro_net::Credentials::Omit } else { pyro_net::Credentials::SameOrigin };
        req.origin = Some(origin.clone());
        req.referrer = referrer.clone();
        req.cache = cache_mode;
        req.max_body = Some(MAX_SCRIPT_BYTES);
        req.top_level_site = partition.clone();
        req.cross_site_ancestor = cross_site;
        let shared_c = shared.clone();
        let poster_c = poster.clone();
        let mut ok_status = false;
        let mut buf = Vec::new();
        let mut finished = false;
        net.fetch(
            req,
            Box::new(move |ev| {
                if finished {
                    return;
                }
                match ev {
                    ResponseEvent::Response(h) => {
                        ok_status = h.status.is_success();
                    }
                    ResponseEvent::Data(b) => {
                        if ok_status {
                            buf.extend_from_slice(&b);
                        }
                    }
                    ResponseEvent::Finished { .. } | ResponseEvent::Failed(_) => {
                        finished = true;
                        let failed = !ok_status;
                        let is_diff = ok_status && buf.as_slice() != old_bytes.as_ref();
                        let mut g = shared_c.lock().unwrap_or_else(|e| e.into_inner());
                        if is_diff {
                            g.1 = true;
                        }
                        if failed {
                            g.2 = true;
                        }
                        g.0 -= 1;
                        if g.0 == 0 {
                            let (changed, any_failed) = (g.1, g.2);
                            drop(g);
                            poster_c(Box::new(move || {
                                if let Some(cb) = IMPORT_FINISHERS.with(|m| m.borrow_mut().remove(&token)) {
                                    cb(changed, any_failed);
                                }
                            }));
                        }
                    }
                    _ => {}
                }
            }),
        );
    }
}

fn install_fetched_script(
    page: &Rc<PageDom>,
    registration: &Rc<Registration>,
    script_url: pyro_net::Url,
    head: pyro_net::ResponseHead,
    body: Bytes,
    settle: Settle,
) {
    // The worker's own `Connection-Allowlist` is its script response's.
    let allowlist = {
        let header = |name: &str| {
            let values: Vec<&str> = head.headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).collect();
            (!values.is_empty()).then(|| values.join(", "))
        };
        pyro_net::connection_allowlist::ConnectionPolicy::from_headers(
            header("connection-allowlist").as_deref(),
            header("connection-allowlist-report-only").as_deref(),
            &head.url,
        )
    };
    // The worker's own embedder policy is its script response's (HTML "run a worker"): its fetches
    // and the `Cache` it reads are subject to it. Document-Isolation-Policy does not apply to a
    // service worker (only its Cross-Origin-Embedder-Policy).
    let embedder = crate::coep_report::obtain_coep(&head.headers, &head.url);
    // ... and so is its CSP list (CSP3 §4.2.2): `eval`, `importScripts`, `fetch` and WebAssembly in the
    // worker follow it, and a service worker inherits nothing from the page that registered it.
    let csp = crate::csp::response_policies(&head.headers);
    let referrer_policy = pyro_net::ReferrerPolicy::from_header(
        head.headers.get_all("referrer-policy").iter().filter_map(|v| v.to_str().ok()),
    );
    start_version(page, registration, script_url, body, allowlist, embedder, csp, referrer_policy, settle);
}

fn start_version(
    page: &Rc<PageDom>,
    registration: &Rc<Registration>,
    script_url: pyro_net::Url,
    script: Bytes,
    allowlist: Option<Arc<pyro_net::connection_allowlist::ConnectionPolicy>>,
    embedder: (pyro_net::EmbedderPolicy, pyro_net::EmbedderReporting),
    csp: (String, String),
    referrer_policy: Option<pyro_net::ReferrerPolicy>,
    settle: Settle,
) {
    if registration.uninstalling.get() {
        registration.rollback_update_via_cache();
        settle.done(reply_error(
            "AbortError",
            &format!("Failed to register a ServiceWorker for scope ('{}') with script ('{script_url}'): The service worker installation was aborted.", registration.scope),
        ));
        end_update(registration);
        return;
    }
    if VERSIONS.with(|v| v.borrow().len()) >= MAX_VERSIONS {
        registration.rollback_update_via_cache();
        settle.done(reply_error("QuotaExceededError", "Too many service workers are running."));
        end_update(registration);
        return;
    }
    // A version's id is drawn from the workers' counter: it is a key of the up-messages that
    // `worker::deliver_up` routes, which a dedicated worker's id must not share.
    let id = crate::worker::NEXT_WORKER.fetch_add(1, Ordering::Relaxed);
    let shared = crate::worker::new_shared();
    let service = ServiceStart {
        version: id,
        registration: registration.id,
        registry_id: registration.context.upgrade().map_or(0, |c| Registry::ensure_id(&c)),
        partition_key: registration.partition.clone(),
        cookie_site_context: registration.site,
        cookies: registration.cookies.clone(),
        scope: registration.scope.clone(),
        script_url: script_url.to_string(),
        update_via_cache: registration.effective_update_via_cache(),
        csp_enforce: csp.0,
        csp_report_only: csp.1,
        referrer_policy,
        registration_state: registration.json(false),
    };
    let start = WorkerStart::for_service(
        id,
        page,
        script_url.clone(),
        registration.origin.clone(),
        shared.clone(),
        script.clone(),
        service,
        registration.module.get(),
    );
    let Some(mut start) = start else {
        settle.done(reply_error("InvalidStateError", "The page cannot start workers."));
        end_update(registration);
        return;
    };
    let sw_allowlist = allowlist.clone();
    start.csp.inherited_allowlist = allowlist;
    // The static imports of a module service worker answer to the registering document's policies
    // (`worker-src`), as a dedicated worker's do; it inherits no policy from it otherwise.
    if let Some(list) = crate::csp::policy_list(page) {
        start.csp.owner = Some(list);
        start.csp.dest = pyro_net::csp::RequestDest::ServiceWorker;
    }
    (start.embedder_policy, start.embedder_reporting) = embedder;
    let version = Rc::new(Version {
        id,
        script_url: script_url.to_string(),
        module: registration.module.get(),
        script,
        state: Cell::new(State::Parsed),
        registration: Rc::downgrade(registration),
        thread: RefCell::new(None),
        shared,
        skip_waiting: Cell::new(false),
        active_events: Cell::new(0),
        imported_scripts: RefCell::new(Vec::new()),
        evaluated: RefCell::new(None),
        queued: Arc::new(AtomicUsize::new(0)),
        announced: RefCell::new(None),
        owner: Rc::downgrade(page),
        allowlist: sw_allowlist,
    });
    VERSIONS.with(|v| v.borrow_mut().insert(id, Rc::downgrade(&version)));
    // The registration holds it until the job decides, then its slots do.
    if let Some(old) = registration.evaluating.replace(Some(version.clone())) {
        old.redundant();
    }
    let (registration_weak, version_weak) = (Rc::downgrade(registration), Rc::downgrade(&version));
    *version.evaluated.borrow_mut() = Some(Box::new(move |ok| {
        let (Some(registration), Some(version)) = (registration_weak.upgrade(), version_weak.upgrade()) else {
            return;
        };
        if registration.evaluating.borrow().as_ref().is_some_and(|v| Rc::ptr_eq(v, &version)) {
            registration.evaluating.take();
        }
        if !ok {
            version.redundant();
            registration.rollback_update_via_cache();
            let (name, msg) = if registration.uninstalling.get() {
                (
                    "AbortError",
                    format!("Failed to register a ServiceWorker for scope ('{}') with script ('{}'): The service worker installation was aborted.", registration.scope, version.script_url),
                )
            } else {
                (
                    "TypeError",
                    format!("Failed to register a ServiceWorker for scope ('{}') with script ('{}'): ServiceWorker script evaluation failed", registration.scope, version.script_url),
                )
            };
            settle.done(reply_error(name, &msg));
            end_update(&registration);
            return;
        }
        let _ = registration.commit_update_via_cache();
        if registration.uninstalling.get() {
            version.set_state(State::Installing);
            if let Some(old) = registration.installing.replace(Some(version.clone())) {
                old.redundant();
            }
            registration.bump();
            settle.registration(&registration);
            registration.notify_clients(true);
            registration.clear_and_notify();
            end_update(&registration);
            return;
        }
        install(&registration, &version, settle);
    }));
    match crate::worker_scope::spawn(start) {
        Ok((handle, thread, _early)) => {
            crate::worker::track_thread(thread);
            *version.thread.borrow_mut() = Some(handle);
            if let Some(hooks) = page.hooks() {
                *version.announced.borrow_mut() = Some(hooks.clone());
                hooks.worker_event(crate::worker::WorkerEvent::ServiceCreated(crate::worker::WorkerHandle::service(
                    id,
                    version.script_url.clone(),
                    handle_of(&version),
                )));
            }
        }
        Err(_) => {
            if let Some(next) = version.evaluated.take() {
                next(false);
            }
        }
    }
}

/// Violations of the registering document's CSP that version `id`'s thread found, reported at
/// that document (if it is still there).
pub(crate) fn deliver_violations(id: u64, violations: Vec<pyro_net::csp::Violation>) {
    let version = VERSIONS.with(|v| v.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(page) = version.and_then(|v| v.owner.upgrade()).filter(|p| !p.is_disposed()) {
        crate::csp::report(&page, violations, None);
    }
}

fn handle_of(version: &Version) -> Option<LoopHandle<WorkerLoop>> {
    version.thread.borrow().clone()
}

fn install(registration: &Rc<Registration>, version: &Rc<Version>, settle: Settle) {
    if let Some(old) = registration.installing.replace(Some(version.clone())) {
        old.redundant();
    }
    version.state.set(State::Installing);
    // Service Workers "Install": update the installing state, resolve the
    // register/update job, then queue updatefound on the client event loops.
    registration.bump();
    settle.registration(registration);
    registration.notify_clients(true);
    version.run(|s, _| crate::service_worker_scope::lifecycle(s, Lifecycle::Install));
}

// ---------------------------------------------------------------------------
// The page module (service_worker.js).

/// Registration `id` when it belongs to the page's origin.
fn same_origin_registration(page: &Rc<PageDom>, id: u64) -> Option<Rc<Registration>> {
    let client = client_of(page)?;
    page.context_services().service_workers.by_id(id).filter(|r| r.shares_storage(&client))
}

fn content_index_add(reg: &Rc<Registration>, id: String, json: String) {
    let mut list = reg.content_index.borrow_mut();
    if let Some(existing) = list.iter_mut().find(|(k, _)| *k == id) {
        existing.1 = json;
    } else {
        list.push((id, json));
    }
}

fn content_index_delete(reg: &Rc<Registration>, id: &str) {
    reg.content_index.borrow_mut().retain(|(k, _)| k != id);
}

fn content_index_get_all(reg: &Rc<Registration>) -> String {
    let out: Vec<serde_json::Value> = reg
        .content_index
        .borrow()
        .iter()
        .filter_map(|(_, json)| serde_json::from_str(json).ok())
        .collect();
    serde_json::Value::Array(out).to_string()
}

fn existing<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Option<Object<'s>>> {
    let holder = crate::worker_scope::module_holder(s, page)?;
    Ok(s.get_hidden(holder, KEY)?.and_then(|v| v.as_object()))
}

fn unavailable() -> JsError {
    JsError::Type("service workers are unavailable in this realm".into())
}

/// This realm's module, made on first use.
fn module<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Object<'s>> {
    if let Some(module) = existing(s, page)? {
        return Ok(module);
    }
    let holder = crate::worker_scope::module_holder(s, page)?;
    let client = client_of(page);
    let native = s.object();
    native.set_atom("deliverMessage", s.function("deliverMessage", |s, _, args| {
        crate::cookie_store::events::dispatch_trusted(s, args.get(0), args.get(1))?;
        Ok(s.undefined())
    })?.value())?;
    let f = s.function("cookieManager", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let cookies = if let Some(registration) = same_origin_registration(&page, id) {
            registration.cookies.clone()
        } else {
            let scope = pyro_net::Url::parse(&a.get(1).to_string()?).map_err(|_| JsError::ContextDestroyed)?;
            let list = crate::cookie_store::subscriptions::Subscriptions::new(scope, page.cookie_partition_key(), page.cookie_site_context(), None);
            list.clear();
            list
        };
        crate::cookie_store::subscriptions::manager(s, &page, cookies, None)
    })?;
    native.set_atom("cookieManager", f.value())?;
    native.set_atom("registrationCookies", crate::streams::shared_slot(s, page, "ServiceWorkerRegistration.cookies")?)?;
    native.set_atom("containers", crate::streams::shared_slot(s, page, "ServiceWorkerContainer.methods")?)?;
    let f = s.function("register", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let script = a.get(1).to_string()?;
        let scope = if a.get(2).is_undefined() { None } else { Some(a.get(2).to_string()?) };
        let module = a.get(3).to_string()? == "module";
        if module && !pyro_js::Capabilities::detect().modules {
            return Err(JsError::dom(
                "NotSupportedError",
                "Failed to register a ServiceWorker: Module service workers are not supported.",
            ));
        }
        let update_via_cache = a.get(4).to_string()?;
        if page.is_prerendering() {
            let page_cb = page.clone();
            let realm = s.realm().downgrade();
            let _ = page.when_activated(Box::new(move || {
                if let Some(realm) = realm.upgrade() {
                    if let Ok(s) = realm.scope() {
                        let _ = register(&s, &page_cb, id, &script, scope, module, update_via_cache);
                    }
                }
            }));
            return Ok(s.undefined());
        }
        register(s, &page, id, &script, scope, module, update_via_cache)?;
        Ok(s.undefined())
    })?;
    native.set_atom("register", f.value())?;
    // Trusted Types: `register(scriptURL)` takes a TrustedScriptURL ("ServiceWorkerContainer register"); the JS wrapper
    // calls this inside its try block so a violation rejects the promise with the TypeError.
    let f = s.function("trustedScriptURL", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = crate::trusted_types::compliant_string(s, &page, crate::trusted_types::Kind::ScriptUrl, a.get(0), "ServiceWorkerContainer register", false)?;
        Ok(s.string(&url))
    })?;
    native.set_atom("trustedScriptURL", f.value())?;
    let f = s.function("blocked", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(page.context_services().service_workers.blocked.get()))
    })?;
    native.set_atom("blocked", f.value())?;
    let f = s.function("getRegistration", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let client = client_of(&page).ok_or_else(|| JsError::dom("SecurityError", "The document is in an invalid state."))?;
        let url = if a.get(1).is_undefined() {
            client.url.clone()
        } else {
            let input = a.get(1).to_string()?;
            let base = page.dom.borrow().document_base_url(page.document()).ok().map(str::to_owned);
            let base = base.and_then(|b| pyro_net::Url::parse(&b).ok());
            let url = pyro_net::Url::options()
                .base_url(base.as_ref())
                .parse(&input)
                .map_err(|_| JsError::Type(format!("Failed to execute 'getRegistration' on 'ServiceWorkerContainer': The URL provided ('{input}') is invalid.").into()))?;
            if tuple_origin(&url).as_deref() != Some(client.origin.as_str()) {
                return Err(JsError::dom("SecurityError", "Failed to execute 'getRegistration' on 'ServiceWorkerContainer': The origin of the provided documentURL does not match the current origin."));
            }
            url.to_string()
        };
        let settle = Settle::window(&page, id, s.realm().downgrade());
        match page.context_services().service_workers.matching(&url, client.partition.as_deref(), client.site) {
            Some(registration) => settle.registration(&registration),
            None => settle.done(Ok("{\"reg\":null}".into())),
        }
        Ok(s.undefined())
    })?;
    native.set_atom("getRegistration", f.value())?;
    let f = s.function("getRegistrations", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let client =
            client_of(&page).ok_or_else(|| JsError::dom("SecurityError", "The document is in an invalid state."))?;
        let context = page.context_services();
        let registry = &context.service_workers;
        let mine = registry.matching(&client.url, client.partition.as_deref(), client.site);
        let mut out = String::from("{\"regs\":[");
        for registration in
            registry.registrations.borrow().iter().filter(|r| r.shares_storage(&client) && !r.uninstalling.get())
        {
            if out.len() > 10 {
                out.push(',');
            }
            out.push_str(&registration.json(mine.as_ref().is_some_and(|m| Rc::ptr_eq(m, registration))));
        }
        out.push_str("]}");
        Settle::window(&page, id, s.realm().downgrade()).done(Ok(out));
        Ok(s.undefined())
    })?;
    native.set_atom("getRegistrations", f.value())?;
    let f = s.function("unregister", |s, _, a| {
        let page = crate::target::page_of(s)?;
        not_fully_active(&page, "unregister a ServiceWorkerRegistration")?;
        let id = a.get(0).to_number()? as u64;
        let reg_id = a.get(1).to_number()? as u64;
        let settle = Settle::window(&page, id, s.realm().downgrade());
        if page.is_prerendering() {
            let page_cb = page.clone();
            let _ = page.when_activated(Box::new(move || {
                let registration = same_origin_registration(&page_cb, reg_id);
                let done = registration.is_some_and(|r| unregister(&r));
                settle.done(Ok(format!("{{\"value\":{done}}}")));
            }));
            return Ok(s.undefined());
        }
        let registration = same_origin_registration(&page, reg_id);
        let done = registration.is_some_and(|r| unregister(&r));
        settle.done(Ok(format!("{{\"value\":{done}}}")));
        Ok(s.undefined())
    })?;
    native.set_atom("unregister", f.value())?;
    let f = s.function("update", |s, _, a| {
        let page = crate::target::page_of(s)?;
        not_fully_active(&page, "update a ServiceWorkerRegistration")?;
        let id = a.get(0).to_number()? as u64;
        let settle = Settle::window(&page, id, s.realm().downgrade());
        let reg_id = a.get(1).to_number()? as u64;
        if page.is_prerendering() {
            let page_cb = page.clone();
            let _ = page.when_activated(Box::new(move || {
                let registration = same_origin_registration(&page_cb, reg_id);
                let Some(registration) = registration.filter(|r| !r.uninstalling.get()) else {
                    settle.done(reply_error(
                        "InvalidStateError",
                        "Failed to update a ServiceWorker: The registration is not active.",
                    ));
                    return;
                };
                match registration.newest() {
                    Some(newest) if !registration.updating.get() => {
                        if let Ok(url) = pyro_net::Url::parse(&newest.script_url) {
                            update(&page_cb, &registration, url, settle, false);
                        }
                    }
                    _ => settle.registration(&registration),
                }
            }));
            return Ok(s.undefined());
        }
        let registration = same_origin_registration(&page, reg_id);
        let Some(registration) = registration.filter(|r| !r.uninstalling.get()) else {
            settle.done(reply_error(
                "TypeError",
                "Failed to update a ServiceWorker: The registration is not active.",
            ));
            return Ok(s.undefined());
        };
        match registration.newest() {
            Some(newest) if !registration.updating.get() => {
                let url = pyro_net::Url::parse(&newest.script_url).map_err(|_| unavailable())?;
                update(&page, &registration, url, settle, false);
            }
            _ => settle.registration(&registration),
        }
        Ok(s.undefined())
    })?;
    native.set_atom("update", f.value())?;
    let f = s.function("preload", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let settle = Settle::window(&page, id, s.realm().downgrade());
        let op = a.get(2).to_string()?;
        let value = if a.get(3).is_undefined() { String::new() } else { a.get(3).to_string()? };
        let registration = same_origin_registration(&page, a.get(1).to_number()? as u64).filter(|r| !r.uninstalling.get());
        let result = match registration {
            Some(registration) => preload_op(&registration, &op, &value).map(|json| {
                // A settled promise's value rides in `value` (see the page glue's `settle`).
                if op == "getState" { format!("{{\"value\":{json}}}") } else { "{}".to_owned() }
            }),
            None => reply_error("InvalidStateError", "The registration is gone."),
        };
        settle.done(result);
        Ok(s.undefined())
    })?;
    native.set_atom("preload", f.value())?;
    // Whether the document is detached (its frame was removed): it has no controller then, and
    // posts nothing.
    let f = s.function("detached", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(!page.is_fully_active()))
    })?;
    native.set_atom("detached", f.value())?;
    let f = s.function("postMessage", |s, _, a| {
        let page = crate::target::page_of(s)?;
        if !page.is_fully_active() {
            return Err(JsError::dom(
                "InvalidStateError",
                "Failed to execute 'postMessage' on 'ServiceWorker': Cannot post a message from a detached context.",
            ));
        }
        let version = a.get(0).to_number()? as u64;
        let options = crate::structured_clone::transfer_options(s, a.opt(2))?;
        // Serialized (and its errors thrown) even when the worker is gone.
        let message = crate::structured_clone::encode_message(s, a.get(1), options)?;
        let Some(version) = VERSIONS.with(|v| v.borrow().get(&version).and_then(Weak::upgrade)) else {
            return Ok(s.undefined());
        };
        if version.state.get() == State::Redundant {
            return Ok(s.undefined());
        }
        let Some(client) = client_of(&page) else { return Ok(s.undefined()) };
        if !version.registration.upgrade().is_some_and(|r| r.shares_storage(&client)) {
            return Ok(s.undefined());
        }
        let size = message.size();
        let queued = version.queued.load(Ordering::Acquire);
        if queued > 0 && queued.saturating_add(size) > MAX_QUEUED_BYTES {
            return Err(JsError::dom("DataCloneError", "The service worker's message queue is full"));
        }
        version.queued.fetch_add(size, Ordering::AcqRel);
        let (source, origin_key, counter) = (client_json(&client), page.origin_key(), version.queued.clone());
        if page.is_prerendering() {
            let _ = page.when_activated(Box::new(move || {
                version.enqueue_message(move |s, _page| {
                    counter.fetch_sub(size, Ordering::AcqRel);
                    crate::service_worker_scope::message(s, &message, Some(&source), &origin_key);
                });
            }));
            return Ok(s.undefined());
        }
        version.enqueue_message(move |s, _page| {
            counter.fetch_sub(size, Ordering::AcqRel);
            crate::service_worker_scope::message(s, &message, Some(&source), &origin_key);
        });
        Ok(s.undefined())
    })?;
    native.set_atom("postMessage", f.value())?;
    native.set_atom("fetchImage", crate::fetch::internal_fetch(s, pyro_net::csp::RequestDest::Image)?.value())?;
    let add_notif = s.function("addNotification", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        let title = a.get(1).to_string()?;
        let tag = a.get(2).to_string()?;
        let options_json = a.get(3).to_string()?;
        let data = match a.opt(4) {
            Some(v) if !v.is_undefined() => Some(crate::structured_clone::encode_for_storage(s, v)?),
            _ => None,
        };
        let nid = same_origin_registration(&page, reg_id)
            .map_or(0, |reg| store_notification(&reg, title, tag, options_json, data));
        Ok(s.number(nid as f64))
    })?;
    native.set_atom("addNotification", add_notif.value())?;
    let list_notifs = s.function("listNotifications", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        let tag = a.get(1).to_string()?;
        let items = same_origin_registration(&page, reg_id)
            .map(|reg| collect_notifications(&reg, &tag))
            .unwrap_or_default();
        notifications_to_js(s, &items)
    })?;
    native.set_atom("listNotifications", list_notifs.value())?;
    let remove_notif = s.function("removeNotification", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        let nid = a.get(1).to_number()? as u64;
        if let Some(reg) = same_origin_registration(&page, reg_id) {
            reg.notifications.borrow_mut().retain(|n| n.id != nid);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("removeNotification", remove_notif.value())?;
    let clear_notifs = s.function("clearNotifications", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        if let Some(reg) = same_origin_registration(&page, reg_id) {
            reg.notifications.borrow_mut().clear();
        }
        Ok(s.undefined())
    })?;
    native.set_atom("clearNotifications", clear_notifs.value())?;
    native.set_atom("makeContentIndex", crate::navigator_extras::member(s, &page, "makeContentIndex")?)?;
    native.set_atom("makePushManager", crate::navigator_extras::member(s, &page, "makePushManager")?)?;
    let ci_add = s.function("contentIndexAdd", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        let id = a.get(1).to_string()?;
        let json = a.get(2).to_string()?;
        if let Some(reg) = same_origin_registration(&page, reg_id) {
            content_index_add(&reg, id, json);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("contentIndexAdd", ci_add.value())?;
    let ci_del = s.function("contentIndexDelete", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        let id = a.get(1).to_string()?;
        if let Some(reg) = same_origin_registration(&page, reg_id) {
            content_index_delete(&reg, &id);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("contentIndexDelete", ci_del.value())?;
    let ci_all = s.function("contentIndexGetAll", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let reg_id = a.get(0).to_number()? as u64;
        let json = same_origin_registration(&page, reg_id)
            .map(|reg| content_index_get_all(&reg))
            .unwrap_or_else(|| "[]".to_owned());
        Ok(s.string(&json))
    })?;
    native.set_atom("contentIndexGetAll", ci_all.value())?;
    let when_activated = s.function("whenActivated", |s, _, a| {
        let page = crate::target::page_of(s)?;
        crate::lifecycle::defer_js_until_activated(s, &page, a.get(0))
    })?;
    native.set_atom("whenActivated", when_activated.value())?;
    native.set_atom("makeBackgroundFetchRegistration", crate::navigator_extras::member(s, &page, "makeBackgroundFetchRegistration")?)?;
    native.set_atom("makeBackgroundFetchRecord", crate::navigator_extras::member(s, &page, "makeBackgroundFetchRecord")?)?;
    native.set_atom("makeBgResponse", s.function("makeBgResponse", |s, _, a| make_bg_response(s, &a))?.value())?;
    native.set_atom(
        "dispatchBackgroundFetchEvent",
        s.function("dispatchBackgroundFetchEvent", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let reg_id = a.get(0).to_number()? as u64;
            let payload = read_bg_fetch_payload(s, reg_id, a.get(1))?;
            if let Some(active) = same_origin_registration(&page, reg_id).and_then(|reg| reg.active.borrow().clone()) {
                active.run(move |s, _| crate::service_worker_scope::background_fetch_event(s, payload));
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;
    let initial = s.object();
    let controller = client.as_ref().and_then(|c| c.controller.borrow().clone());
    initial.set_atom("controller", controller.map_or_else(|| s.null(), |v| s.string(&v.json())))?;
    let ready = client.as_ref()
        .and_then(|c| page.context_services().service_workers.matching(&c.url, c.partition.as_deref(), c.site));
    initial.set_atom("ready", ready.map_or_else(|| s.null(), |r| s.string(&r.json(true))))?;
    initial.set_atom("clientId", client.as_ref().map_or_else(|| s.string(""), |c| s.string(&c.id)))?;
    initial.set_atom("url", client.as_ref().map_or_else(|| s.string(""), |c| s.string(&c.url)))?;
    let roots = (Persistent::new(s, native.value()), Persistent::new(s, initial.value()));
    let factory = s.eval(include_str!("service_worker.js"), Some("pyro://internal/service-worker.js"), 1)?;
    let module = factory.as_object().ok_or_else(unavailable)?.call(None, &[roots.0.get(s), roots.1.get(s)])?;
    s.set_hidden(holder, KEY, module)?;
    let module_obj = module.as_object().ok_or_else(unavailable)?;
    if let Some(client) = client {
        for msg in take_pending_client_messages(&client.id) {
            if msg.origin != client.origin {
                continue;
            }
            drop(msg._queued);
            deliver_window_message(s, module_obj, &msg.version_json, msg.origin, msg.message);
        }
    }
    Ok(module_obj)
}

pub(crate) fn make_bg_response<'s>(s: &Scope<'s>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    let url = a.get(0).to_string()?;
    let status = a.get(1).to_number()? as u16;
    let status_text = a.get(2).to_string()?;
    let kind = a.get(3).to_string()?;
    let headers = read_header_pairs(a.get(4))?;
    let body_bytes = crate::encoding::buffer_source_bytes(s, a.get(5))?.unwrap_or_default();
    let body = (!body_bytes.is_empty()).then(|| vec![Bytes::from(body_bytes)]);
    crate::response::stored_with_internal_head(
        s,
        None,
        &kind,
        &url,
        status,
        status_text,
        headers,
        false,
        false,
        body,
        None,
        None,
    )
}

fn read_header_pairs(val: Value<'_>) -> JsResult<Vec<(String, String)>> {
    let Some(arr) = val.as_object() else { return Ok(Vec::new()) };
    let len = arr.get_atom("length")?.to_number()? as u32;
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        let pair = arr.get_index(i)?;
        let Some(pair_obj) = pair.as_object() else { continue };
        out.push((pair_obj.get_index(0)?.to_string()?, pair_obj.get_index(1)?.to_string()?));
    }
    Ok(out)
}

fn read_bg_fetch_payload(s: &Scope<'_>, reg_id: u64, val: Value<'_>) -> JsResult<BgFetchEventPayload> {
    let obj = val.as_object().ok_or(JsError::Type("Expected background fetch payload".into()))?;
    let recs_val = obj.get_atom("records")?;
    let recs_arr = recs_val.as_object().ok_or(JsError::Type("Expected records array".into()))?;
    let len = recs_arr.get_atom("length")?.to_number()? as u32;
    let mut records = Vec::with_capacity(len as usize);
    for i in 0..len {
        let item = recs_arr.get_index(i)?.as_object().ok_or(JsError::Type("Expected record object".into()))?;
        let req_body = {
            let v = item.get_atom("reqBody")?;
            if v.is_nullish() { None } else { crate::encoding::buffer_source_bytes(s, v)? }
        };
        let res_body = {
            let v = item.get_atom("resBody")?;
            if v.is_nullish() { Vec::new() } else { crate::encoding::buffer_source_bytes(s, v)?.unwrap_or_default() }
        };
        records.push(BgFetchRecordPayload {
            req_url: item.get_atom("reqUrl")?.to_string()?,
            req_method: item.get_atom("reqMethod")?.to_string()?,
            req_headers: read_header_pairs(item.get_atom("reqHeaders")?)?,
            req_body,
            ok: item.get_atom("ok")?.to_bool(),
            aborted: item.get_atom("aborted")?.to_bool(),
            res_url: item.get_atom("resUrl")?.to_string()?,
            res_status: item.get_atom("resStatus")?.to_number()? as u16,
            res_status_text: item.get_atom("resStatusText")?.to_string()?,
            res_kind: item.get_atom("resKind")?.to_string()?,
            res_headers: read_header_pairs(item.get_atom("resHeaders")?)?,
            res_body,
        });
    }
    Ok(BgFetchEventPayload {
        reg_id,
        id: obj.get_atom("id")?.to_string()?,
        event_type: obj.get_atom("eventType")?.to_string()?,
        upload_total: obj.get_atom("uploadTotal")?.to_number()? as u64,
        uploaded: obj.get_atom("uploaded")?.to_number()? as u64,
        download_total: obj.get_atom("downloadTotal")?.to_number()? as u64,
        downloaded: obj.get_atom("downloaded")?.to_number()? as u64,
        result: obj.get_atom("result")?.to_string()?,
        failure_reason: obj.get_atom("failureReason")?.to_string()?,
        records,
    })
}

/// `navigator.serviceWorker`: the realm's container in a secure context,
/// undefined elsewhere (as the interface is `[SecureContext]`).
pub(crate) fn container<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let url = effective_url(page);
    if !url.as_ref().is_some_and(pyro_net::is_potentially_trustworthy_url)
        || !matches!(url.as_ref().map(|u| u.scheme()), Some("http" | "https" | "blob"))
    {
        return Ok(s.undefined());
    }
    if opaque_origin(page) {
        return Err(JsError::dom(
            "SecurityError",
            "Failed to read the 'serviceWorker' property from 'Navigator': Service worker is disabled because the context is sandboxed and lacks the 'allow-same-origin' flag.",
        ));
    }
    module(s, page)?.get_atom("container")
}

/// `WorkerNavigator.serviceWorker`: exposes the realm's `ServiceWorkerContainer` on worker
/// threads in secure contexts with its inherited `.controller` snapshot.
pub(crate) fn worker_container<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    if s.global_data::<crate::worker_scope::WorkerGlobalScope>().is_none() {
        return Ok(s.undefined());
    }
    if crate::worker_scope::secure_worker(s) != Some(true) {
        return Ok(s.undefined());
    }
    let page = crate::target::page_of(s)?;
    worker_module(s, &page)?.get_atom("container")
}

fn worker_module<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Object<'s>> {
    let holder = crate::worker_scope::module_holder(s, page)?;
    if let Some(existing) = s.get_hidden(holder, KEY)?.and_then(|v| v.as_object()) {
        return Ok(existing);
    }
    let native = s.object();
    native.set_atom("deliverMessage", s.function("deliverMessage", |s, _, args| {
        crate::cookie_store::events::dispatch_trusted(s, args.get(0), args.get(1))?;
        Ok(s.undefined())
    })?.value())?;
    native.set_atom("blocked", s.function("blocked", |s, _, _| Ok(s.boolean(false)))?.value())?;
    native.set_atom("detached", s.function("detached", |s, _, _| Ok(s.boolean(false)))?.value())?;
    native.set_atom("trustedScriptURL", s.function("trustedScriptURL", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = crate::trusted_types::compliant_string(
            s,
            &page,
            crate::trusted_types::Kind::ScriptUrl,
            a.get(0),
            "ServiceWorkerContainer register",
            false,
        )?;
        Ok(s.string(&url))
    })?.value())?;
    native.set_atom("clearNotifications", s.function("clearNotifications", |s, _, _| Ok(s.undefined()))?.value())?;
    native.set_atom("cookieManager", s.function("cookieManager", |s, _, _| Ok(s.undefined()))?.value())?;
    native.set_atom("registrationCookies", crate::streams::shared_slot(s, &page, "ServiceWorkerRegistration.cookies")?)?;
    native.set_atom("containers", crate::streams::shared_slot(s, &page, "ServiceWorkerContainer.methods")?)?;
    let f = s.function("register", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let script = a.get(1).to_string()?;
        let scope = if a.get(2).is_undefined() { None } else { Some(a.get(2).to_string()?) };
        let module = a.get(3).to_string()? == "module";
        let prefix = "Failed to register a ServiceWorker";
        if module && !pyro_js::Capabilities::detect().modules {
            return Err(JsError::dom(
                "NotSupportedError",
                format!("{prefix}: Module service workers are not supported."),
            ));
        }
        let update_via_cache = a.get(4).to_string()?;
        let ctx = worker_sw_context()
            .ok_or_else(|| JsError::dom("SecurityError", format!("{prefix}: The worker is in an invalid state.")))?;
        let base = pyro_net::Url::parse(&ctx.url).ok();
        let parse = |input: &str, base: Option<&pyro_net::Url>| pyro_net::Url::options().base_url(base).parse(input);
        let mut script_url =
            parse(&script, base.as_ref()).map_err(|_| type_error(format!("{prefix}: The URL '{script}' is invalid.")))?;
        script_url.set_fragment(None);
        if !matches!(script_url.scheme(), "http" | "https") {
            return Err(type_error(format!(
                "{prefix}: The URL protocol of the script ('{script_url}') is not supported."
            )));
        }
        if has_encoded_slash(&script_url) {
            return Err(type_error(format!(
                "{prefix}: The provided scriptURL ('{script_url}') includes a disallowed escape character."
            )));
        }
        let mut scope_url = match &scope {
            Some(scope) => {
                parse(scope, base.as_ref()).map_err(|_| type_error(format!("{prefix}: The URL '{scope}' is invalid.")))?
            }
            None => parse("./", Some(&script_url)).map_err(|_| type_error(format!("{prefix}: invalid scope")))?,
        };
        scope_url.set_fragment(None);
        if !matches!(scope_url.scheme(), "http" | "https") {
            return Err(type_error(format!(
                "{prefix}: The URL protocol of the scope ('{scope_url}') is not supported."
            )));
        }
        if has_encoded_slash(&scope_url) {
            return Err(type_error(format!(
                "{prefix}: The provided scope ('{scope_url}') includes a disallowed escape character."
            )));
        }
        if tuple_origin(&script_url).as_deref() != Some(ctx.origin.as_str()) {
            return Err(JsError::dom(
                "SecurityError",
                format!(
                    "{prefix}: The origin of the provided scriptURL ('{}') does not match the current origin ('{}').",
                    script_url.origin().ascii_serialization(),
                    ctx.origin
                ),
            ));
        }
        if tuple_origin(&scope_url).as_deref() != Some(ctx.origin.as_str()) {
            return Err(JsError::dom(
                "SecurityError",
                format!(
                    "{prefix}: The origin of the provided scope ('{}') does not match the current origin ('{}').",
                    scope_url.origin().ascii_serialization(),
                    ctx.origin
                ),
            ));
        }
        let blocked = crate::csp::policy_list(&page).is_some_and(|list| {
            let mut policies = (*list).clone();
            policies.allowlist = None;
            !policies.is_empty()
                && crate::csp::check_request_with(
                    &page,
                    std::sync::Arc::new(policies),
                    pyro_net::csp::CspRequest::new(script_url.clone(), pyro_net::csp::RequestDest::ServiceWorker),
                    None,
                )
                .is_err()
        });
        if blocked {
            return Err(JsError::dom(
                "SecurityError",
                format!(
                    "{prefix}: Refused to load the service worker script '{script_url}' because it violates the worker's Content Security Policy."
                ),
            ));
        }
        let Some(ws) = worker_settle(&ctx, id) else {
            return Err(JsError::dom("SecurityError", format!("{prefix}: The worker is in an invalid state.")));
        };
        let registry_id = ctx.registry_id;
        let origin = ctx.origin.clone();
        let partition = ctx.partition.clone();
        let site = ctx.site;
        (ctx.browser_poster)(Box::new(move || {
            let settle = ws.into_settle();
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                settle.done(reply_error("SecurityError", "Failed to register a ServiceWorker: The worker context is unavailable."));
                return;
            };
            let Some(browser_page) = context.service_workers.live_page_for_storage(&origin, partition.as_deref(), site) else {
                settle.done(reply_error("SecurityError", "Failed to register a ServiceWorker: No active client page."));
                return;
            };
            if let Err(err) = finish_register(
                &browser_page,
                &context,
                &origin,
                &partition,
                site,
                script_url,
                scope_url,
                module,
                update_via_cache,
                settle.clone(),
            ) {
                let (name, msg) = match err {
                    JsError::Dom(dom) => (dom.name.into_owned(), dom.message.to_string()),
                    JsError::Type(msg) => ("TypeError".to_owned(), msg.to_string()),
                    other => ("Error".to_owned(), other.to_string()),
                };
                settle.done(Err((name, msg)));
            }
        }));
        Ok(s.undefined())
    })?;
    native.set_atom("register", f.value())?;
    let f = s.function("getRegistration", |_s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let ctx = worker_sw_context()
            .ok_or_else(|| JsError::dom("SecurityError", "The worker is in an invalid state."))?;
        let url = if a.get(1).is_undefined() {
            ctx.url.clone()
        } else {
            let input = a.get(1).to_string()?;
            let base = pyro_net::Url::parse(&ctx.url).ok();
            let url = pyro_net::Url::options()
                .base_url(base.as_ref())
                .parse(&input)
                .map_err(|_| JsError::Type(format!("Failed to execute 'getRegistration' on 'ServiceWorkerContainer': The URL provided ('{input}') is invalid.").into()))?;
            if tuple_origin(&url).as_deref() != Some(ctx.origin.as_str()) {
                return Err(JsError::dom("SecurityError", "Failed to execute 'getRegistration' on 'ServiceWorkerContainer': The origin of the provided documentURL does not match the current origin."));
            }
            url.to_string()
        };
        let Some(ws) = worker_settle(&ctx, id) else {
            return Err(JsError::dom("SecurityError", "The worker is in an invalid state."));
        };
        let registry_id = ctx.registry_id;
        let partition = ctx.partition.clone();
        let site = ctx.site;
        (ctx.browser_poster)(Box::new(move || {
            let settle = ws.into_settle();
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                settle.done(Ok("{\"reg\":null}".into()));
                return;
            };
            match context.service_workers.matching(&url, partition.as_deref(), site) {
                Some(registration) => settle.registration(&registration),
                None => settle.done(Ok("{\"reg\":null}".into())),
            }
        }));
        Ok(_s.undefined())
    })?;
    native.set_atom("getRegistration", f.value())?;
    let f = s.function("getRegistrations", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let ctx = worker_sw_context()
            .ok_or_else(|| JsError::dom("SecurityError", "The worker is in an invalid state."))?;
        let Some(ws) = worker_settle(&ctx, id) else {
            return Err(JsError::dom("SecurityError", "The worker is in an invalid state."));
        };
        let registry_id = ctx.registry_id;
        let url = ctx.url.clone();
        let origin = ctx.origin.clone();
        let partition = ctx.partition.clone();
        let site = ctx.site;
        (ctx.browser_poster)(Box::new(move || {
            let settle = ws.into_settle();
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                settle.done(Ok("{\"regs\":[]}".into()));
                return;
            };
            let registry = &context.service_workers;
            let mine = registry.matching(&url, partition.as_deref(), site);
            let mut out = String::from("{\"regs\":[");
            for registration in registry
                .registrations
                .borrow()
                .iter()
                .filter(|r| r.shares_storage_key(&origin, partition.as_deref(), site) && !r.uninstalling.get())
            {
                if out.len() > 10 {
                    out.push(',');
                }
                out.push_str(&registration.json(mine.as_ref().is_some_and(|m| Rc::ptr_eq(m, registration))));
            }
            out.push_str("]}");
            settle.done(Ok(out));
        }));
        Ok(s.undefined())
    })?;
    native.set_atom("getRegistrations", f.value())?;
    let f = s.function("unregister", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let reg_id = a.get(1).to_number()? as u64;
        let ctx = worker_sw_context()
            .ok_or_else(|| JsError::dom("SecurityError", "The worker is in an invalid state."))?;
        let Some(ws) = worker_settle(&ctx, id) else {
            return Err(JsError::dom("SecurityError", "The worker is in an invalid state."));
        };
        let registry_id = ctx.registry_id;
        let origin = ctx.origin.clone();
        let partition = ctx.partition.clone();
        let site = ctx.site;
        (ctx.browser_poster)(Box::new(move || {
            let settle = ws.into_settle();
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                settle.done(Ok("{\"value\":false}".into()));
                return;
            };
            let registration = context
                .service_workers
                .registrations
                .borrow()
                .iter()
                .find(|r| r.id == reg_id && r.shares_storage_key(&origin, partition.as_deref(), site))
                .cloned();
            let done = registration.is_some_and(|r| unregister(&r));
            settle.done(Ok(format!("{{\"value\":{done}}}")));
        }));
        Ok(s.undefined())
    })?;
    native.set_atom("unregister", f.value())?;
    let f = s.function("update", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let reg_id = a.get(1).to_number()? as u64;
        let ctx = worker_sw_context()
            .ok_or_else(|| JsError::dom("SecurityError", "The worker is in an invalid state."))?;
        let Some(ws) = worker_settle(&ctx, id) else {
            return Err(JsError::dom("SecurityError", "The worker is in an invalid state."));
        };
        let registry_id = ctx.registry_id;
        let origin = ctx.origin.clone();
        let partition = ctx.partition.clone();
        let site = ctx.site;
        (ctx.browser_poster)(Box::new(move || {
            let settle = ws.into_settle();
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                settle.done(reply_error("TypeError", "Failed to update a ServiceWorker: The registration is not active."));
                return;
            };
            let registration = context
                .service_workers
                .registrations
                .borrow()
                .iter()
                .find(|r| r.id == reg_id && r.shares_storage_key(&origin, partition.as_deref(), site) && !r.uninstalling.get())
                .cloned();
            let Some(registration) = registration else {
                settle.done(reply_error("TypeError", "Failed to update a ServiceWorker: The registration is not active."));
                return;
            };
            match registration.newest() {
                Some(newest) if !registration.updating.get() => {
                    let Some(browser_page) = context.service_workers.live_page_for_storage(&origin, partition.as_deref(), site) else {
                        settle.registration(&registration);
                        return;
                    };
                    if let Ok(url) = pyro_net::Url::parse(&newest.script_url) {
                        update(&browser_page, &registration, url, settle, false);
                    }
                }
                _ => settle.registration(&registration),
            }
        }));
        Ok(s.undefined())
    })?;
    native.set_atom("update", f.value())?;
    let f = s.function("preload", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let reg_id = a.get(1).to_number()? as u64;
        let op = a.get(2).to_string()?;
        let value = if a.get(3).is_undefined() { String::new() } else { a.get(3).to_string()? };
        let ctx = worker_sw_context()
            .ok_or_else(|| JsError::dom("SecurityError", "The worker is in an invalid state."))?;
        let Some(ws) = worker_settle(&ctx, id) else {
            return Err(JsError::dom("SecurityError", "The worker is in an invalid state."));
        };
        let registry_id = ctx.registry_id;
        let origin = ctx.origin.clone();
        let partition = ctx.partition.clone();
        let site = ctx.site;
        (ctx.browser_poster)(Box::new(move || {
            let settle = ws.into_settle();
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                settle.done(reply_error("InvalidStateError", "The registration is gone."));
                return;
            };
            let registration = context
                .service_workers
                .registrations
                .borrow()
                .iter()
                .find(|r| r.id == reg_id && r.shares_storage_key(&origin, partition.as_deref(), site) && !r.uninstalling.get())
                .cloned();
            let result = match registration {
                Some(registration) => preload_op(&registration, &op, &value).map(|json| {
                    if op == "getState" { format!("{{\"value\":{json}}}") } else { "{}".to_owned() }
                }),
                None => reply_error("InvalidStateError", "The registration is gone."),
            };
            settle.done(result);
        }));
        Ok(s.undefined())
    })?;
    native.set_atom("preload", f.value())?;
    let f = s.function("postMessage", |s, _, _| Ok(s.undefined()))?;
    native.set_atom("postMessage", f.value())?;
    let remote = page.context_services().service_workers.remote.borrow().clone();
    let controller_json = remote.as_ref().and_then(|c| c.controller_json.lock().unwrap().clone());
    let client_id = remote.as_ref().map_or_else(String::new, |c| c.client_id.clone());
    let initial = s.object();
    initial.set_atom("controller", controller_json.as_deref().map_or_else(|| s.null(), |j| s.string(j)))?;
    initial.set_atom("ready", s.null())?;
    initial.set_atom("clientId", s.string(&client_id))?;
    initial.set_atom("url", s.string(&page.document_url()))?;
    initial.set_atom("started", s.boolean(WORKER_SW_STARTED.with(|b| b.get())))?;
    let roots = (Persistent::new(s, native.value()), Persistent::new(s, initial.value()));
    let factory = s.eval(include_str!("service_worker.js"), Some("pyro://internal/service-worker.js"), 1)?;
    let module = factory.as_object().ok_or_else(unavailable)?.call(None, &[roots.0.get(s), roots.1.get(s)])?;
    s.set_hidden(holder, KEY, module)?;
    module.as_object().ok_or_else(unavailable)
}

fn worker_sw_context() -> Option<WorkerSwContext> {
    WORKER_SW_CONTEXT.with(|c| c.borrow().clone())
}

struct WorkerSettle {
    id: u64,
    poster: crate::page::RemotePoster,
    url: String,
    partition: Option<String>,
    site: SiteContext,
}

impl WorkerSettle {
    fn into_settle(self) -> Settle {
        Settle::worker(self.id, self.poster, self.url, self.partition, self.site)
    }
}

fn worker_settle(ctx: &WorkerSwContext, id: u64) -> Option<WorkerSettle> {
    let poster = ctx.worker_poster.clone()?;
    Some(WorkerSettle {
        id,
        poster,
        url: ctx.url.clone(),
        partition: ctx.partition.clone(),
        site: ctx.site,
    })
}

fn register_worker_container_target(ctx: &WorkerSwContext) {
    let Some(worker_poster) = ctx.worker_poster.clone() else { return };
    let registry_id = ctx.registry_id;
    let target = WorkerContainerTarget {
        id: ctx.container_id,
        poster: worker_poster,
        url: ctx.url.clone(),
        origin: ctx.origin.clone(),
        partition: ctx.partition.clone(),
        site: ctx.site,
    };
    (ctx.browser_poster)(Box::new(move || {
        let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
            return;
        };
        let mut targets = context.service_workers.worker_containers.borrow_mut();
        if !targets.iter().any(|t| t.id == target.id) {
            targets.push(target);
        }
    }));
}

fn post_to_worker_module(f: impl FnOnce(&Scope<'_>, Object<'_>) + 'static) {
    let Some((realm, page)) = WORKER_SW_REALM.with(|r| {
        let b = r.borrow();
        let (realm, page) = b.as_ref()?;
        Some((realm.upgrade()?, page.upgrade()?))
    }) else {
        return;
    };
    let Ok(s) = realm.scope() else { return };
    let Ok(holder) = crate::worker_scope::module_holder(&s, &page) else { return };
    let Ok(Some(module_val)) = s.get_hidden(holder, KEY) else { return };
    let Some(glue) = module_val.as_object() else { return };
    f(&s, glue);
}

/// Registers the dedicated/shared worker's realm and `RemotePoster` on its `ControlLink` so
/// `Client.postMessage` from a service worker reaches `WorkerNavigator.serviceWorker`.
pub(crate) fn attach_worker_sw_link(s: &Scope<'_>, page: &Rc<PageDom>) {
    WORKER_SW_STARTED.with(|b| b.set(false));
    WORKER_SW_REALM.with(|r| *r.borrow_mut() = Some((s.realm().downgrade(), Rc::downgrade(page))));
    let link = page.context_services().service_workers.remote.borrow().clone();
    if let Some(link) = link {
        let worker_poster = page.remote_poster();
        let url = page.document_url();
        let url = if url.is_empty() { link.scope_url.clone() } else { url };
        let ctx = WorkerSwContext {
            container_id: NEXT_WORKER_CONTAINER.fetch_add(1, Ordering::Relaxed),
            browser_poster: link.poster.clone(),
            worker_poster: worker_poster.clone(),
            registry_id: link.registry_id,
            url,
            origin: link.origin.clone(),
            partition: link.partition.clone(),
            site: link.site,
        };
        register_worker_container_target(&ctx);
        WORKER_SW_CONTEXT.with(|c| *c.borrow_mut() = Some(ctx));
        *link.worker_poster.lock().unwrap() = worker_poster;
        let pending = std::mem::take(&mut *link.pending_messages.lock().unwrap());
        for (json, origin, message, queued) in pending {
            drop(queued);
            deliver_worker_sw_message(&json, origin, message);
        }
    }
}

/// Registers a service worker's realm and browser routing context so `self.navigator.serviceWorker`
/// can register, query, and receive registration updates from inside a service worker.
pub(crate) fn attach_service_sw_link(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    service: &ServiceStart,
    browser_poster: crate::page::RemotePoster,
) {
    WORKER_SW_STARTED.with(|b| b.set(false));
    WORKER_SW_REALM.with(|r| *r.borrow_mut() = Some((s.realm().downgrade(), Rc::downgrade(page))));
    let origin = pyro_net::Url::parse(&service.script_url)
        .ok()
        .and_then(|u| tuple_origin(&u))
        .unwrap_or_default();
    let ctx = WorkerSwContext {
        container_id: NEXT_WORKER_CONTAINER.fetch_add(1, Ordering::Relaxed),
        browser_poster,
        worker_poster: page.remote_poster(),
        registry_id: service.registry_id,
        url: service.script_url.clone(),
        origin,
        partition: service.partition_key.clone(),
        site: service.cookie_site_context,
    };
    register_worker_container_target(&ctx);
    WORKER_SW_CONTEXT.with(|c| *c.borrow_mut() = Some(ctx));
}

/// Marks a dedicated/shared worker's initial script evaluation complete and starts client messages.
pub(crate) fn start_worker_messages(realm: &pyro_js::Realm, page: &Rc<PageDom>) {
    WORKER_SW_STARTED.with(|b| b.set(true));
    let Ok(s) = realm.scope() else { return };
    let Ok(holder) = crate::worker_scope::module_holder(&s, page) else { return };
    if let Ok(Some(module_val)) = s.get_hidden(holder, KEY) {
        if let Some(glue) = module_val.as_object() {
            call(&s, glue, "startMessages", &[]);
        }
    }
}

/// Clears the worker-thread `ServiceWorkerContainer` target when a worker thread tears down.
pub(crate) fn detach_worker_sw_link() {
    WORKER_SW_REALM.with(|r| *r.borrow_mut() = None);
    WORKER_SW_STARTED.with(|b| b.set(false));
    if let Some(ctx) = WORKER_SW_CONTEXT.with(|c| c.borrow_mut().take()) {
        let registry_id = ctx.registry_id;
        let container_id = ctx.container_id;
        (ctx.browser_poster)(Box::new(move || {
            let Some(context) = CONTEXTS.with(|m| m.borrow().get(&registry_id).and_then(Weak::upgrade)) else {
                return;
            };
            context.service_workers.worker_containers.borrow_mut().retain(|t| t.id != container_id);
        }));
    }
}

fn deliver_worker_sw_message(json: &str, origin: String, message: WireMessage) {
    let Some((realm, page)) = WORKER_SW_REALM.with(|r| {
        let b = r.borrow();
        let (realm, page) = b.as_ref()?;
        Some((realm.upgrade()?, page.upgrade()?))
    }) else {
        return;
    };
    let Ok(s) = realm.scope() else { return };
    if worker_container(&s).is_err() {
        return;
    }
    let Ok(holder) = crate::worker_scope::module_holder(&s, &page) else { return };
    let Ok(Some(module_val)) = s.get_hidden(holder, KEY) else { return };
    let Some(glue) = module_val.as_object() else { return };
    deliver_window_message(&s, glue, json, origin, message);
}

/// Adds the lazy interface names to the window.
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    macro_rules! lazy {
        ($($name:literal),+) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let value = module(s, w.page())?.get($name)?;
                    replace(s, w.page(), $name, value)?;
                    Ok(value)
                },
                |s, w, value| replace(s, w.page(), $name, value),
            );
        )+};
    }
    lazy!("ServiceWorker", "ServiceWorkerContainer", "ServiceWorkerRegistration", "NavigationPreloadManager");
}

/// Exposes `[Exposed=(Window,Worker), SecureContext]` Service Worker interfaces on a
/// secure dedicated or shared worker global.
pub(crate) fn install_worker_globals(s: &Scope<'_>, page: &Rc<PageDom>) -> JsResult<()> {
    let m = worker_module(s, page)?;
    for name in ["ServiceWorker", "ServiceWorkerContainer", "ServiceWorkerRegistration", "NavigationPreloadManager"] {
        replace(s, page, name, m.get_atom(name)?)?;
    }
    if let Some(proto) = m
        .get_atom("ServiceWorkerRegistration")?
        .as_object()
        .and_then(|c| c.get_atom("prototype").ok())
        .and_then(|p| p.as_object())
    {
        proto.delete("cookies")?;
    }
    Ok(())
}

/// Exposes `[Exposed=(Window,Worker), SecureContext]` `ServiceWorkerContainer` on
/// a `ServiceWorkerGlobalScope` (which already defines its own
/// `ServiceWorker`, `ServiceWorkerRegistration`, and `NavigationPreloadManager`).
pub(crate) fn install_worker_container_interface(s: &Scope<'_>, page: &Rc<PageDom>) -> JsResult<()> {
    let m = worker_module(s, page)?;
    replace(s, page, "ServiceWorkerContainer", m.get_atom("ServiceWorkerContainer")?)
}

fn replace(s: &Scope<'_>, page: &Rc<PageDom>, name: &str, value: Value<'_>) -> JsResult<()> {
    let define = page.define_properties.borrow().get(&s.realm_id()).map(|p| p.get(s));
    let define = define.and_then(|v| v.as_object()).ok_or_else(unavailable)?;
    let desc = s.object();
    desc.set_atom("value", value)?;
    desc.set_atom("writable", s.boolean(true))?;
    desc.set_atom("enumerable", s.boolean(false))?;
    desc.set_atom("configurable", s.boolean(true))?;
    define.call(None, &[s.global().value(), s.string(name), desc.value()])?;
    Ok(())
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    VERSIONS.with(|v| v.borrow_mut().retain(|_, version| version.strong_count() > 0));
    INFLIGHT_FETCHES.with(|m| m.borrow_mut().retain(|_, v| v.strong_count() > 0));
    CONTEXTS.with(|m| m.borrow_mut().retain(|_, w| w.strong_count() > 0));
    PENDING_CLIENT_MESSAGES.with(|m| m.borrow_mut().clear());
    if VERSIONS.with(|v| !v.borrow().is_empty()) {
        return Some("service_worker::VERSIONS");
    }
    FINISHERS.with(|f| !f.borrow().is_empty()).then_some("service_worker::FINISHERS")
}
