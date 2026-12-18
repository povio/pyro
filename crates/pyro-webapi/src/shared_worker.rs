//! `SharedWorker` (HTML §10.2.6): the document side. The worker runs on a
//! thread of its own as a dedicated worker does (`worker_scope`, with a
//! `SharedWorkerGlobalScope`), and is shared by every document of the browser
//! thread that constructs a `SharedWorker` with the same origin, script URL
//! and name in its context and top-level site. Each construction makes a `MessageChannel`: one port is the
//! object's `port`, the other moves to the worker, which fires `connect` with
//! it.
//!
//! Lifetime: the worker runs while a document that connected to it lives
//! (`dispose`), until it calls `close()`, or until its script fails to load
//! (an `error` event at every `SharedWorker` object connected to it).
//!
//! Module shared workers (`{type: 'module'}`) fetch their graph, then link
//! and evaluate it (`worker_scope::start_module_graph`): a graph that fails
//! to fetch, parse or link is a failure to load (`error` at every connected
//! object, no `connect`), a throw of its evaluation is the worker's own. They
//! need the engine's module loader with its two steps
//! (`pyro_js::Scope::has_module_phases`, JSC patch 0037); without them the
//! constructor throws NotSupportedError. `credentials` is the credentials mode
//! of the main script and of every module the worker fetches. A
//! construction that finds a live worker of another type or credentials mode
//! gets `error` instead of a connection (HTML "run a worker" matching, step
//! "worker global scope is not null").
//!
//! CSP: the constructing document's `worker-src` is checked at construction
//! (a blocked script fails to load, as a network error), and again for the
//! script's redirects and its module graph's static imports.
//!
//! Gaps: uncaught errors inside the worker are reported to its console only,
//! as in browsers; no inspector target is announced for it.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pyro_dom::events::TargetKey;
use pyro_js::{ClassDef, JsClass, JsError, WeakRealm};
use pyro_net::Credentials;
use pyro_runtime::LoopHandle;
use rustc_hash::FxHashMap;

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;
use crate::structured_clone::{encode_message, WireMessage};
use crate::target::{fire, page_of, pin_target, unpin_target, EventTarget, EventTargetData};
use crate::util::dom_string;
use crate::worker::{Early, Shared, Up};
use crate::worker_scope::{self, WorkerLoop, WorkerStart};

enum State {
    Held(Box<WorkerStart>),
    Running(LoopHandle<WorkerLoop>),
    Failed,
    Closed,
}

/// One `SharedWorker` object: what connected to the worker.
struct Client {
    page: Weak<PageDom>,
    key: TargetKey,
    realm: WeakRealm,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct WorkerKey {
    network_context: usize,
    top_level_site: String,
    cross_site_ancestor: bool,
    same_site_cookies_none: bool,
    origin: String,
    url: String,
    name: String,
}

struct SharedInner {
    id: u64,
    key: WorkerKey,
    /// What the worker was started with: a later construction with the same
    /// key and another type, credentials mode, extendedLifetime or policy does not connect to it.
    module: bool,
    credentials: Credentials,
    extended_lifetime: bool,
    disabled_features: Vec<&'static str>,
    shared: Arc<Shared>,
    state: RefCell<State>,
    needs_prefetch: Cell<bool>,
    can_start: Cell<bool>,
    clients: RefCell<Vec<Client>>,
    bfcache_clients: Arc<Mutex<Vec<std::sync::Weak<crate::page::BfCacheGate>>>>,
    /// The worker as a service worker client.
    /// Held for its strong `Rc` so `service_worker`'s `Weak<WorkerClient>` stays live.
    #[allow(dead_code)]
    sw_client: Option<Rc<crate::service_worker::WorkerClient>>,
}

thread_local! {
    /// Live shared workers of this browser thread, keyed by storage partition, URL and name.
    static WORKERS: RefCell<FxHashMap<WorkerKey, Rc<SharedInner>>> = RefCell::default();
    static BY_ID: RefCell<FxHashMap<u64, Weak<SharedInner>>> = RefCell::default();
}

impl SharedInner {
    fn try_start(self: &Rc<Self>) {
        if !self.needs_prefetch.get() && self.can_start.get() {
            self.start();
        }
    }

    fn start(self: &Rc<Self>) {
        let state = std::mem::replace(&mut *self.state.borrow_mut(), State::Closed);
        let start = match state {
            State::Held(start) => start,
            other => {
                *self.state.borrow_mut() = other;
                return;
            }
        };
        match worker_scope::spawn(*start) {
            Ok((handle, thread, early)) => {
                crate::worker::track_thread(thread);
                for item in early {
                    let _ = handle.post(move |state| match item {
                        Early::Message(message, user_activation) => state.receive(message, user_activation),
                        Early::Inspect(task) => state.inspect(task),
                        Early::Connect(message, check) => state.connect(message, check),
                        Early::RtcTransform(message) => state.receive_rtc_transform(message),
                    });
                }
                *self.state.borrow_mut() = State::Running(handle);
            }
            Err(_) => {
                *self.state.borrow_mut() = State::Failed;
                self.fail_later();
            }
        }
    }

    fn connect(self: &Rc<Self>, message: WireMessage, check: worker_scope::ConnectCheck) {
        match &mut *self.state.borrow_mut() {
            State::Held(start) => start.early.push(Early::Connect(message, check)),
            State::Running(handle) => {
                let _ = handle.post(move |state| state.connect(message, check));
            }
            State::Failed | State::Closed => {}
        }
    }

    /// The script did not load: `error` at every connected object, in a later task.
    fn fail_later(self: &Rc<Self>) {
        let clients: Vec<_> = self.clients.borrow().iter().filter_map(|c| c.page.upgrade()).collect();
        let Some(page) = clients.first() else { return };
        let me = Rc::downgrade(self);
        page.post_task(Box::new(move || {
            if let Some(worker) = me.upgrade() {
                worker.fail_to_load();
            }
        }));
    }

    fn fail_to_load(self: &Rc<Self>) {
        let clients = std::mem::take(&mut *self.clients.borrow_mut());
        for client in &clients {
            let Some(page) = client.page.upgrade().filter(|p| !p.is_disposed()) else { continue };
            let ev = EventCore::trusted(&page, EventInterface::Event, "error", false, false);
            fire(&page, client.key, &ev);
        }
        self.unpin(&clients);
        self.finish();
    }

    fn unpin(&self, clients: &[Client]) {
        for client in clients {
            let Some(page) = client.page.upgrade().filter(|p| !p.is_disposed()) else { continue };
            if let Some(realm) = client.realm.upgrade() {
                if let Ok(s) = realm.scope() {
                    unpin_target(&s, &page, client.key);
                }
            }
        }
    }

    /// Ends the worker (idempotent): its thread stops and a later
    /// `SharedWorker` with the same key starts a new one.
    fn finish(self: &Rc<Self>) {
        let state = std::mem::replace(&mut *self.state.borrow_mut(), State::Closed);
        if matches!(state, State::Closed) {
            return;
        }
        crate::worker::stop_thread(&self.shared);
        if let State::Running(handle) = &state {
            let _ = handle.post(|_| {});
        }
        WORKERS.with(|w| {
            let mut w = w.borrow_mut();
            if w.get(&self.key).is_some_and(|i| Rc::ptr_eq(i, self)) {
                w.remove(&self.key);
            }
        });
        BY_ID.with(|b| b.borrow_mut().remove(&self.id));
        let clients = std::mem::take(&mut *self.clients.borrow_mut());
        self.unpin(&clients);
    }
}

/// A message from a shared worker's thread, as a task of the browser thread.
pub(crate) fn deliver_up(id: u64, up: Up) {
    let Some(worker) = BY_ID.with(|b| b.borrow().get(&id).and_then(Weak::upgrade)) else { return };
    match up {
        Up::LoadFailed => worker.fail_to_load(),
        Up::Closed => worker.finish(),
        // The worker's embedder policy is weaker than the connecting document's: `error` at that object only.
        Up::ConnectRefused(client) => {
            let refused = {
                let mut clients = worker.clients.borrow_mut();
                clients.iter().position(|c| matches!(c.key, TargetKey::Other(k) if k == client)).map(|i| clients.remove(i))
            };
            if let Some(client) = refused {
                reject_client_later(client);
                if worker.clients.borrow().is_empty() {
                    worker.finish();
                }
            }
        }
        // The owner's CSP, violated on the worker's thread: reported at a connected document.
        Up::Violations(violations) => {
            let page = worker.clients.borrow().iter().find_map(|c| c.page.upgrade().filter(|p| !p.is_disposed()));
            if let Some(page) = page {
                crate::csp::report(&page, violations, None);
            }
        }
        // Nothing posts to the document side directly; errors stay in the worker.
        Up::Message(_) | Up::Error { .. } | Up::ResourceTiming(_) => {}
    }
}

/// `page` goes away: it no longer keeps its shared workers running.
pub(crate) fn dispose(page: &PageDom) {
    let workers: Vec<Rc<SharedInner>> = WORKERS.with(|w| w.borrow().values().cloned().collect());
    for worker in workers {
        let empty = {
            let mut clients = worker.clients.borrow_mut();
            clients.retain(|c| c.page.upgrade().is_some_and(|p| !std::ptr::eq(Rc::as_ptr(&p), page) && !p.is_disposed()));
            let mut gates = worker.bfcache_clients.lock().unwrap();
            gates.clear();
            for c in clients.iter() {
                if let Some(p) = c.page.upgrade() {
                    gates.push(Arc::downgrade(p.bfcache_gate()));
                }
            }
            clients.is_empty()
        };
        if empty && !worker.extended_lifetime {
            worker.finish();
        }
    }
}

/// Ends any extended-lifetime shared workers with no live clients (called on thread teardown).
pub(crate) fn finish_extended() {
    let workers: Vec<Rc<SharedInner>> = WORKERS.with(|w| w.borrow().values().cloned().collect());
    for worker in workers {
        if worker.clients.borrow().is_empty() {
            worker.finish();
        }
    }
}

/// A construction that matched a live worker of another type or credentials
/// mode: `error` at that one object, in a later task, and it is not kept alive.
fn reject_client_later(client: Client) {
    let Some(page) = client.page.upgrade() else { return };
    page.post_task(Box::new(move || {
        let Some(page) = client.page.upgrade().filter(|p| !p.is_disposed()) else { return };
        let ev = EventCore::trusted(&page, EventInterface::Event, "error", false, false);
        fire(&page, client.key, &ev);
        if let Some(realm) = client.realm.upgrade() {
            if let Ok(s) = realm.scope() {
                unpin_target(&s, &page, client.key);
            }
        }
    }));
}

const PORT: &str = "__lpSharedWorkerPort";

pub struct SharedWorkerData(EventTargetData);

pub struct SharedWorker;
impl JsClass for SharedWorker {
    const NAME: &'static str = "SharedWorker";
    type Data = SharedWorkerData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &SharedWorkerData| &d.0);
        def.constructor(1, |s, nt, a| construct(s, Some(nt), &a, false));
        def.getter("port", |s, d| {
            let TargetKey::Other(k) = d.0.key else { return Ok(s.undefined()) };
            let wrapper = s.lookup_identity(d.0.page.other_identity(k)).ok_or(JsError::ContextDestroyed)?;
            Ok(s.get_hidden(wrapper, PORT)?.unwrap_or(s.undefined()))
        });
        def.accessor(
            "onerror",
            |s, d| crate::target::event_handler(s, &d.0, "error"),
            |s, d, value| crate::target::set_event_handler(s, &d.0, "error", value),
        );
    }
}

/// `new SharedWorker(url, options)`, or a `StorageAccessHandle`'s `SharedWorker(url, options)`
/// (`unpartitioned`: the worker is of the document's origin in its first-party storage key, which the
/// same origin's top-level documents connect to too, and its script, when a blob URL, must be a
/// first-party one).
pub(crate) fn construct<'s>(
    s: &pyro_js::Scope<'s>,
    nt: Option<pyro_js::Object<'s>>,
    a: &pyro_js::Args<'s>,
    unpartitioned: bool,
) -> pyro_js::JsResult<pyro_js::Object<'s>> {
    a.require(1, "SharedWorker")?;
    let page = page_of(s)?;
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    // Trusted Types: the script URL is a TrustedScriptURL sink ("SharedWorker constructor").
    let input = crate::trusted_types::compliant_string(s, &page, crate::trusted_types::Kind::ScriptUrl, a.get(0), "SharedWorker constructor", false)?;
    let mut name = String::new();
    let mut module = false;
    let mut credentials = Credentials::SameOrigin;
    let mut extended_lifetime = false;
    let mut same_site_cookies_none = false;
    let mut allow: Option<String> = None;
    let options = a.get(1);
    if let Some(options) = options.as_object().filter(|_| !options.is_null()) {
        let value = options.get_atom("allow")?;
        if !value.is_undefined() {
            allow = Some(dom_string(value)?);
        }
        // `SharedWorkerOptions.sameSiteCookies`: a worker of a third-party (cross-site)
        // document gets no SameSite cookies, so "all" is refused.
        let value = options.get_atom("sameSiteCookies")?;
        if !value.is_undefined() {
            match dom_string(value)?.as_str() {
                "none" => {
                    same_site_cookies_none = true;
                }
                "all" => {
                    if unpartitioned || page.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite {
                        return Err(JsError::dom(
                            "SecurityError",
                            "Failed to construct 'SharedWorker': a third-party context cannot get SameSite cookies.",
                        ));
                    }
                }
                other => {
                    return Err(JsError::Type(
                        format!("Failed to construct 'SharedWorker': '{other}' is not a valid SameSiteCookiesType.")
                            .into(),
                    ))
                }
            }
        }
        let value = options.get_atom("extendedLifetime")?;
        if !value.is_undefined() {
            extended_lifetime = value.to_bool();
        }
        // `WorkerOptions` members in dictionary order: credentials, name, type.
        let value = options.get_atom("credentials")?;
        if !value.is_undefined() {
            credentials = match dom_string(value)?.as_str() {
                "omit" => Credentials::Omit,
                "same-origin" => Credentials::SameOrigin,
                "include" => Credentials::Include,
                other => {
                    return Err(JsError::Type(
                        format!(
                            "Failed to construct 'SharedWorker': '{other}' is not a valid RequestCredentials."
                        )
                        .into(),
                    ))
                }
            };
        }
        let value = options.get_atom("name")?;
        if !value.is_undefined() {
            name = dom_string(value)?;
        }
        let kind = options.get_atom("type")?;
        if !kind.is_undefined() {
            match dom_string(kind)?.as_str() {
                "classic" => {}
                // Needs the engine's module loader in two steps, so
                // a graph that fails to load is told from a throw.
                "module" if pyro_js::Capabilities::detect().modules && pyro_js::Scope::has_module_phases() => {
                    module = true
                }
                "module" => {
                    return Err(JsError::dom(
                        "NotSupportedError",
                        "Failed to construct 'SharedWorker': Module shared workers are not supported.",
                    ))
                }
                other => {
                    return Err(JsError::Type(
                        format!("Failed to construct 'SharedWorker': '{other}' is not a valid WorkerType.")
                            .into(),
                    ))
                }
            }
        }
    } else if !options.is_undefined() && !options.is_null() {
        // `(USVString scriptURL, optional (DOMString or WorkerOptions) options)`. WebIDL union
        // conversion step 4.1: null and undefined become the dictionary member (empty options),
        // not the DOMString "null"; so `new SharedWorker(url, null)` has the empty name.
        name = dom_string(options)?;
    }
    let resolved = crate::html::resolve_url(&page.dom.borrow(), page.document(), &input);
    let Ok(mut url) = pyro_net::Url::parse(&resolved) else {
        return Err(JsError::dom(
            "SyntaxError",
            format!("Failed to construct 'SharedWorker': The URL '{input}' is invalid."),
        ));
    };
    let same_origin = crate::worker::check_script_url(&page, s, &mut url);
    let resolved = url.to_string();
    // CSP `worker-src`: a blocked script fails to load, as a network error (below).
    let mut csp = crate::worker::csp_check(&page, &url, pyro_net::csp::RequestDest::SharedWorker);
    if !same_origin {
        csp = Err(crate::csp::Blocked);
    }
    // A handle's worker takes only a first-party blob URL (its script is of the first-party key): the
    // document's own (partitioned) blob URL fails to load as a blocked script does.
    if unpartitioned
        && url.scheme() == "blob"
        && !page
            .context_services()
            .blob_urls
            .get(url.as_str())
            .is_some_and(|entry| entry.partition == crate::storage_access::first_party_partition(&page))
    {
        csp = Err(crate::csp::Blocked);
    }
    crate::structured_clone::prepare_wire(s)?;
    // The two ends: `port` here, the other moves to the worker.
    let channel = s
        .eval("new MessageChannel()", Some("pyro://internal/shared-worker.js"), 1)?
        .as_object()
        .ok_or(JsError::ContextDestroyed)?;
    let port1 = channel.get_atom("port1")?;
    let port2 = channel.get_atom("port2")?;
    let transfer = s.array(&[port2])?;
    let message = encode_message(s, s.undefined(), transfer.value())?;
    let target = EventTargetData::new(&page);
    let client_key = target.key;
    let TargetKey::Other(k) = target.key else { unreachable!() };
    let identity = page.other_identity(k);
    let object = match nt {
        Some(nt) => s.wrap_new::<SharedWorker>(SharedWorkerData(target), nt, Some(identity))?,
        None => s.wrap::<SharedWorker>(SharedWorkerData(target), Some(identity))?,
    };
    s.set_hidden(object, PORT, port1)?;
    pin_target(s, &page, client_key, object);
    let Ok((csp, worker_policy)) = (match (csp, crate::permissions_policy::shared_worker_policy(&page, &url, allow.as_deref())) {
        (Ok(csp), Ok(policy)) => Ok((csp, policy)),
        _ => Err(()),
    }) else {
        // Blocked or disallowed by permissions policy: `error` at this object in a later task;
        // no worker is started or connected to.
        reject_client_later(Client { page: Rc::downgrade(&page), key: client_key, realm: s.realm().downgrade() });
        return Ok(object);
    };
    let origin = s.realm().origin().unwrap_or_else(|| url.origin().ascii_serialization());
    // An opaque origin serializes as "null" for every sandboxed document: the key takes the document's own
    // identity (`opaque:<token>`), so two unrelated opaque documents never share a worker.
    let origin = if origin == "null" { page.origin_key() } else { origin };
    // A live worker retains its context's network client. A different
    // profile or top-level site must not reuse that worker's cookie jar.
    let network_context = page.net.borrow().as_ref().map_or(0, |net| Arc::as_ptr(net.cookies()) as usize);
    let resolved_url = resolved.clone();
    let key = WorkerKey {
        network_context,
        cross_site_ancestor: !unpartitioned && page.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite,
        same_site_cookies_none: same_site_cookies_none || unpartitioned,
        top_level_site: (if unpartitioned {
            crate::storage_access::first_party_partition(&page)
        } else {
            page.storage_top_site()
        })
        .unwrap_or_else(|| format!("opaque-page:{}", page.id())),
        origin,
        url: resolved,
        name: name.clone(),
    };
    let existing = WORKERS.with(|w| w.borrow().get(&key).cloned());
    let client = Client { page: Rc::downgrade(&page), key: client_key, realm: s.realm().downgrade() };
    let (worker, created_now) = match existing {
        Some(worker)
            if worker.module != module
                || worker.credentials != credentials
                || worker.extended_lifetime != extended_lifetime
                || worker.disabled_features != worker_policy.disabled_features() =>
        {
            reject_client_later(client);
            return Ok(object);
        }
        Some(worker) => (worker, false),
        None => {
            let id = crate::worker::NEXT_WORKER.fetch_add(1, Ordering::Relaxed);
            let shared = Arc::new(Shared {
                closing: AtomicBool::new(false),
                report_end: AtomicBool::new(false),
                terminate: Mutex::new(None),
                down_bytes: AtomicUsize::new(0),
                up_bytes: AtomicUsize::new(0),
            });
            // A service worker client, controlled by the registration its script URL matches.
            let alive = shared.clone();
            let sw_client = crate::service_worker::worker_client(
                &page,
                &url,
                "sharedworker",
                Box::new(move || !alive.closing.load(Ordering::Acquire)),
            );
            let control = sw_client.as_ref().map(|c| c.link());
            let bfcache_clients = Arc::new(Mutex::new(Vec::new()));
            let disabled_features = worker_policy.disabled_features().to_vec();
            let start = WorkerStart::new(id, &page, s, url, name, shared.clone()).map(|mut start| {
                start.bfcache_owner = crate::page::BfCacheOwner::Shared(bfcache_clients.clone());
                start.control = control;
                start.shared_worker = true;
                start.policy = worker_policy;
                // A shared worker is every connected document's: none's storage access is its own, but a
                // handle's worker (of the first-party key) has its creator's.
                start.storage_access = false;
                start.blob_access = false;
                // A handle's worker is of the first-party key, so its cookie jar and storage are the first-party
                // ones, not the embedded creator's partition, which first-party clients joining the worker would
                // otherwise share. It stays a cross-site context (`sameSiteCookies: "none"`: only SameSite=None
                // cookies, which is what Chrome gives it and the WPT shared-worker page expects). Its CSP and
                // cross-origin embedder policy stay the creator's: a blob script inherits them.
                if unpartitioned {
                    start.cookie_partition_key = crate::storage_access::first_party_partition(&page);
                    start.cookie_site_context = pyro_net::cookies::SiteContext::CrossSite;
                    start.storage_top = None;
                    start.storage_top_id = 0;
                } else if same_site_cookies_none {
                    start.cookie_site_context = pyro_net::cookies::SiteContext::CrossSite;
                }
                // A Document-Isolation-Policy does not apply to a shared worker: it does not start with
                // its creator's (a `blob:` one inherits the creator's COEP, which a DIP is not).
                strip_dip(&mut start.embedder_policy, &mut start.embedder_reporting);
                start.owner_embedder = worker_scope::OwnerEmbedder::of(&page, true);
                start.module = module;
                start.credentials = credentials;
                start.csp = csp;
                // The script request's referrer: the creating document, under its policy
                // (HTML "fetch a classic/module worker script graph" uses the outside settings).
                start.referrer = page.client_referrer().map(|r| (r, page.referrer_policy()));
                start
            });
            // A template process (`serve --fork`) starts no thread.
            let state = match start {
                Some(start) if !crate::worker::is_held() => State::Held(Box::new(start)),
                _ => State::Failed,
            };
            let worker = Rc::new(SharedInner {
                id,
                key: key.clone(),
                module,
                credentials,
                extended_lifetime,
                disabled_features,
                shared,
                state: RefCell::new(state),
                needs_prefetch: Cell::new(false),
                can_start: Cell::new(!page.is_prerendering()),
                clients: RefCell::new(Vec::new()),
                bfcache_clients,
                sw_client,
            });
            WORKERS.with(|w| w.borrow_mut().insert(key, worker.clone()));
            BY_ID.with(|b| b.borrow_mut().insert(id, Rc::downgrade(&worker)));
            if page.is_prerendering() {
                if let State::Held(start) = &*worker.state.borrow() {
                    if start.script.is_none() && matches!(start.url.scheme(), "http" | "https") {
                        worker.needs_prefetch.set(true);
                        let weak_fetch = Rc::downgrade(&worker);
                        let page_fetch = page.clone();
                        worker_scope::prefetch_worker_script(
                            &page,
                            start,
                            false,
                            Box::new(move |res| {
                                let Some(worker) = weak_fetch.upgrade() else { return };
                                if let State::Held(held) = &mut *worker.state.borrow_mut() {
                                    if let Some(guard) = &held.csp.guard {
                                        let violations = guard.take_violations();
                                        if !violations.is_empty() {
                                            crate::csp::report(&page_fetch, violations, None);
                                        }
                                    }
                                    held.prefetched = Some(res);
                                }
                                worker.needs_prefetch.set(false);
                                worker.try_start();
                            }),
                        );
                    }
                }
                let weak = Rc::downgrade(&worker);
                if let Some(work) = page.when_activated(Box::new(move || {
                    if let Some(worker) = weak.upgrade() {
                        worker.can_start.set(true);
                        worker.try_start();
                    }
                })) {
                    work();
                }
            }
            (worker, true)
        }
    };
    worker.clients.borrow_mut().push(client);
    worker.bfcache_clients.lock().unwrap().push(Arc::downgrade(page.bfcache_gate()));
    if matches!(*worker.state.borrow(), State::Failed) {
        worker.fail_later();
        return Ok(object);
    }
    let owner_coep_for_local = (resolved_url.starts_with("blob:") || resolved_url.starts_with("data:")).then(|| {
        let mut policy = page.embedder_policy();
        let mut reporting = page.embedder_reporting();
        strip_dip(&mut policy, &mut reporting);
        (policy, reporting)
    });
    let check = worker_scope::ConnectCheck {
        owner: worker_scope::OwnerEmbedder::of(&page, true),
        owner_coep_for_local,
        client: match client_key {
            TargetKey::Other(k) => k,
            _ => unreachable!(),
        },
        url: resolved_url,
    };
    worker.connect(message, check);
    if !created_now || !page.is_prerendering() {
        worker.can_start.set(true);
        worker.try_start();
    }
    Ok(object)
}

fn strip_dip(policy: &mut pyro_net::EmbedderPolicy, reporting: &mut pyro_net::EmbedderReporting) {
    if reporting.dip {
        *policy = pyro_net::EmbedderPolicy::UnsafeNone;
        reporting.report_to = None;
        reporting.dip = false;
    }
    if reporting.report_only_dip {
        reporting.report_only = pyro_net::EmbedderPolicy::UnsafeNone;
        reporting.report_only_report_to = None;
        reporting.report_only_dip = false;
    }
    reporting.extra_dip = pyro_net::EmbedderPolicy::UnsafeNone;
    reporting.extra_dip_report_to = None;
    reporting.extra_dip_report_only = pyro_net::EmbedderPolicy::UnsafeNone;
    reporting.extra_dip_report_only_report_to = None;
}

/// This module's part of [`crate::thread_state::reset_thread`]: every page
/// is closed, so every shared worker ended with its last document.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if WORKERS.with(|w| !w.borrow().is_empty()) {
        return Some("shared_worker::WORKERS");
    }
    BY_ID.with(|b| b.borrow_mut().retain(|_, w| w.strong_count() > 0));
    BY_ID.with(|b| !b.borrow().is_empty()).then_some("shared_worker::BY_ID")
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<SharedWorker>();
}
