//! WebUSB (https://wicg.github.io/webusb/): `navigator.usb` (`USB`), `USBDevice` and the descriptor, transfer-result and
//! `USBConnectionEvent` interfaces, on windows and on dedicated, shared and service workers; secure contexts only. Made
//! in JS (usb.js) on a realm's first use.
//!
//! A headless browser has no chooser and no host USB stack here, so the real surface is: `getDevices()` resolves to the
//! devices the origin may use (none), `requestDevice()` ends with `NotFoundError` as when a user closes the chooser, and
//! both reject with `SecurityError` where Permissions Policy `usb` is off or the top-level origin is opaque.
//!
//! The devices a page can see come from the WebUSB Testing API (https://wicg.github.io/webusb/test/): `navigator.usb.test`
//! (`initialize`, `addFakeDevice`, `reset`, `onrequestdevice`, ...) adds fake devices, and the page-facing `USBDevice`
//! state machine (open/close, configurations, interface claims, endpoint checks, transfers) runs on them exactly as it
//! would on a real device. The test object exists only when the embedder turns test APIs on with
//! `PYRO_TEST_APIS=1` in the environment (the way Chrome keeps its MojoJS test bindings off in production): a production
//! page never sees `navigator.usb.test`.
//!
//! The fake devices live in a [`UsbHub`] of the browser context (`ContextServices::usb`), shared with its workers and
//! partitioned by top-level origin: a route only hears of, lists and removes the devices of its own scope, so two unrelated
//! sites open in one context never see each other's. A
//! device added by the test page is seen by the page's iframes and workers too (what Chrome's `attachToContext` does with
//! Mojo pipes). Only the list of devices and the notices (a device was added, removed, or a context that had it
//! went away) are shared; a `USBDevice`'s open/configured/claimed state is each context's own, as in Chrome, where every
//! context has its own pipe to the device. Notices are delivered as tasks of the receiving context's event loop.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value, WeakRealm};
use rustc_hash::FxHashMap;

use crate::lazy_module::LazyModule;
use crate::page::{PageDom, RemotePoster};
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpUsb",
    source: include_str!("usb.js"),
    url: "pyro://internal/usb.js",
    natives: Some(natives),
};

/// The interface objects on a window global (`[SecureContext]`: absent elsewhere; see `secure_context::GLOBALS`).
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    macro_rules! global {
        ($($name:literal),+ $(,)?) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let page = WindowHost::page(w);
                    if !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    MODULE.global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, WindowHost::page(w), $name, value),
            );
        )+};
    }
    global!(
        "USB",
        "USBConnectionEvent",
        "USBDevice",
        "USBConfiguration",
        "USBInterface",
        "USBAlternateInterface",
        "USBEndpoint",
        "USBInTransferResult",
        "USBOutTransferResult",
        "USBIsochronousInTransferPacket",
        "USBIsochronousInTransferResult",
        "USBIsochronousOutTransferPacket",
        "USBIsochronousOutTransferResult",
    );
}

/// The same interface objects on a secure worker's global (the caller checks that it is secure).
pub(crate) fn install_worker(s: &Scope<'_>) -> JsResult<()> {
    macro_rules! interface {
        ($($name:ident),+ $(,)?) => {$({
            struct $name;
            impl pyro_js::LazyGlobalInterface for $name {
                const NAME: &'static str = stringify!($name);
                fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
                    MODULE.module(s, &crate::target::page_of(s)?)?.get_atom(Self::NAME)
                }
            }
            s.define_lazy_global_interface::<$name>()?;
        })+};
    }
    interface!(
        USB,
        USBConnectionEvent,
        USBDevice,
        USBConfiguration,
        USBInterface,
        USBAlternateInterface,
        USBEndpoint,
        USBInTransferResult,
        USBOutTransferResult,
        USBIsochronousInTransferPacket,
        USBIsochronousInTransferResult,
        USBIsochronousOutTransferPacket,
        USBIsochronousOutTransferResult,
    );
    Ok(())
}

/// `navigator.usb`: the realm's `USB` in a secure context, undefined elsewhere.
pub(crate) fn usb<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::worker_scope::secure_worker(s).unwrap_or_else(|| crate::secure_context::secure(s, page)) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("usb")
}

/// Whether the embedder turned the spec test APIs on (`PYRO_TEST_APIS=1`): the only thing that makes `navigator.usb.test`
/// exist.
fn test_apis() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("PYRO_TEST_APIS").is_ok_and(|v| v.trim() == "1"))
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    native.set_atom("testApis", s.function("testApis", |s, _, _| Ok(s.boolean(test_apis())))?.value())?;
    // active(): the realm's document is fully active (a worker's page always is until it is torn down).
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    native.set_atom(
        "whenActivated",
        s.function("whenActivated", |s, _, a| {
            let page = crate::target::page_of(s)?;
            crate::lifecycle::defer_js_until_activated(s, &page, a.get(0))
        })?
        .value(),
    )?;
    // allowed(): Permissions Policy `usb` allows this realm. A refused use in a window is also reported
    // (`permissions-policy-violation`); a worker has the policy of the document that started it.
    native.set_atom(
        "allowed",
        s.function("allowed", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let allowed = if args.get(0).to_bool() && !crate::worker_scope::is_worker(s) {
                crate::permissions_policy::check_feature(s, &page, "usb")
            } else {
                crate::permissions_policy::feature_allowed(&page, "usb")
            };
            Ok(s.boolean(allowed))
        })?
        .value(),
    )?;
    // opaqueTop(): the top-level document's origin is opaque (a worker: its own origin is), where Chrome blocks WebUSB.
    native.set_atom(
        "opaqueTop",
        s.function("opaqueTop", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let opaque = if crate::worker_scope::is_worker(s) {
                s.realm().origin().is_none()
            } else if page.is_nested_frame() {
                page.hooks().is_some_and(|h| h.top_level_origin().is_none())
            } else {
                page.has_opaque_origin()
            };
            Ok(s.boolean(opaque))
        })?
        .value(),
    )?;
    // register(handler) -> route: the realm takes part in the context's fake devices; handler(kind, id, info) later
    // gets 'added' (id, the device's JSON), 'removed' (id, JSON) and 'closed' (id: the fake device this realm added was
    // closed by a context that went away).
    native.set_atom(
        "register",
        s.function("register", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let hub = page.context_services().usb.clone();
            let route = hub.register(page.remote_poster(), hub.scope_of(&page));
            let id = route.id;
            ROUTES.with(|routes| {
                routes.borrow_mut().insert(
                    id,
                    Local {
                        hub: hub.clone(),
                        page_id: page.id(),
                        page: Rc::downgrade(&page),
                        realm: s.realm().downgrade(),
                        handler: Rc::new(Persistent::new(s, args.get(0))),
                    },
                )
            });
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;
    // add(route, json) -> id: a fake device, owned by the realm's route; every route is told.
    native.set_atom(
        "add",
        s.function("add", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let info = args.get(1).to_string()?;
            let (id, wake) = page
                .context_services()
                .usb
                .add(args.get(0).to_number()? as u64, &info)
                .map_err(|why| JsError::dom("InvalidStateError", why))?;
            dispatch(wake, true);
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;
    // remove(route, id): removes a device of the route's scope.
    native.set_atom(
        "remove",
        s.function("remove", |s, _, args| {
            let wake = crate::target::page_of(s)?.context_services().usb.remove(args.get(0).to_number()? as u64, args.get(1).to_number()? as u64);
            dispatch(wake, true);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // removeAll(route): removes the devices that route added.
    native.set_atom(
        "removeAll",
        s.function("removeAll", |s, _, args| {
            let wake = crate::target::page_of(s)?.context_services().usb.remove_all(args.get(0).to_number()? as u64);
            dispatch(wake, true);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // list(route) -> JSON `[[id, info], ...]` of the devices of the route's scope there are now.
    native.set_atom(
        "list",
        s.function("list", |s, _, args| Ok(s.string(&crate::target::page_of(s)?.context_services().usb.list_json(args.get(0).to_number()? as u64))))?.value(),
    )?;
    // wrap(route, id): the realm made its `USBDevice` for the fake device `id` (its context now has a pipe to it).
    native.set_atom(
        "wrap",
        s.function("wrap", |s, _, args| {
            crate::target::page_of(s)?.context_services().usb.wrap(args.get(0).to_number()? as u64, args.get(1).to_number()? as u64);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // activation(): the document has transient user activation (`requestDevice` needs it; it is not consumed).
    native.set_atom(
        "activation",
        s.function("activation", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation())))?.value(),
    )?;
    Ok(native)
}

// ---- the fake devices of a browser context ------------------------------------------------------------------

/// The most a fake device's description may take, and how many fake devices one scope may have.
const MAX_INFO_BYTES: usize = 256 * 1024;
const MAX_DEVICES: usize = 64;

/// What one route is told.
enum Notice {
    Added(u64, Arc<str>),
    Removed(u64, Arc<str>),
    /// The context that had made a `USBDevice` for the fake device went away: `FakeUSBDevice.onclose`.
    Closed(u64),
}

/// A realm's connection to the hub. Notices wait in its inbox until the realm's thread takes them.
pub(crate) struct Route {
    id: u64,
    thread: ThreadId,
    poster: Option<RemotePoster>,
    /// The top-level origin the route's documents are under: it hears only of devices of the same scope.
    scope: Arc<str>,
    inbox: Mutex<VecDeque<Notice>>,
}

struct Device {
    id: u64,
    owner: u64,
    scope: Arc<str>,
    info: Arc<str>,
}

#[derive(Default)]
struct Inner {
    next_device: u64,
    devices: Vec<Device>,
    routes: Vec<Arc<Route>>,
    /// (route, device): the route's realm made a `USBDevice` for the device.
    wrapped: Vec<(u64, u64)>,
}

/// The fake devices of a browser context, shared by its pages and workers (`ContextServices::usb`). Its methods give the
/// routes to wake once the lock is released ([`dispatch`]); nothing here runs script.
#[derive(Clone, Default)]
pub struct UsbHub {
    inner: Arc<Mutex<Inner>>,
    /// A worker's: the scope of the document that started it (a window's scope is computed from its page).
    scope: Option<Arc<str>>,
}

impl UsbHub {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The hub a worker started by `page` uses: the same devices, in the scope of `page`.
    pub(crate) fn for_worker_of(&self, page: &PageDom) -> UsbHub {
        UsbHub { inner: self.inner.clone(), scope: Some(self.scope_of(page)) }
    }

    /// The scope of a document: the site of its top-level document (its origin where it has none, as an IP address or
    /// an opaque origin), so unrelated sites open in one browser context never share fake devices. This is the grain of
    /// `SharedWorker` lookup (`shared_worker::WorkerKey::top_level_site`, the storage partition key), so a shared worker
    /// connected to by documents of another top-level site is a different worker with a different scope. A frame whose
    /// top-level origin is unknown is alone in its scope.
    fn scope_of(&self, page: &PageDom) -> Arc<str> {
        if let Some(scope) = &self.scope {
            return scope.clone();
        }
        let top = if page.is_nested_frame() { page.hooks().and_then(|h| h.top_level_origin()) } else { Some(page.origin_key()) };
        match top {
            Some(origin) => format!("top:{}", crate::bounce_tracking::site_of_url(&origin).unwrap_or(origin)).into(),
            None => format!("page:{}", page.id()).into(),
        }
    }

    fn register(&self, poster: Option<RemotePoster>, scope: Arc<str>) -> Arc<Route> {
        // Ids are unique across every hub of the process: the per-thread registry ([`ROUTES`]) holds the routes of all the
        // contexts a thread serves, and a second context's first route must not take the first one's place.
        static NEXT_ROUTE: AtomicU64 = AtomicU64::new(1);
        let mut inner = self.lock();
        let route = Arc::new(Route { id: NEXT_ROUTE.fetch_add(1, Ordering::Relaxed), thread: std::thread::current().id(), poster, scope, inbox: Mutex::default() });
        inner.routes.push(route.clone());
        route
    }

    fn tell_all(inner: &Inner, scope: &str, notice: impl Fn() -> Notice) -> Vec<Arc<Route>> {
        inner
            .routes
            .iter()
            .filter(|route| &*route.scope == scope)
            .map(|route| {
                route.inbox.lock().unwrap_or_else(|e| e.into_inner()).push_back(notice());
                route.clone()
            })
            .collect()
    }

    /// Adds a fake device described by the JSON object `info` (the test page's `addFakeDevice` argument). Refused when the
    /// text is not a JSON object, is larger than [`MAX_INFO_BYTES`], `owner` is not a route of this hub, or the scope already
    /// has [`MAX_DEVICES`] devices. The text kept (and spliced into [`list_json`](Self::list_json)) is the parsed value's own
    /// serialization, so it is always one valid JSON value.
    fn add(&self, owner: u64, info: &str) -> Result<(u64, Vec<Arc<Route>>), &'static str> {
        if info.len() > MAX_INFO_BYTES {
            return Err("The device description is too large.");
        }
        let info: Arc<str> = match serde_json::from_str::<serde_json::Value>(info) {
            Ok(value @ serde_json::Value::Object(_)) => value.to_string().into(),
            _ => return Err("The device description is not a JSON object."),
        };
        let mut inner = self.lock();
        let scope = inner.routes.iter().find(|r| r.id == owner).ok_or("The context is not registered.")?.scope.clone();
        if inner.devices.iter().filter(|d| d.scope == scope).count() >= MAX_DEVICES {
            return Err("Too many fake devices.");
        }
        inner.next_device += 1;
        let id = inner.next_device;
        inner.devices.push(Device { id, owner, scope: scope.clone(), info: info.clone() });
        let wake = Self::tell_all(&inner, &scope, || Notice::Added(id, info.clone()));
        Ok((id, wake))
    }

    fn remove_locked(inner: &mut Inner, id: u64) -> Vec<Arc<Route>> {
        let Some(at) = inner.devices.iter().position(|d| d.id == id) else { return Vec::new() };
        let device = inner.devices.remove(at);
        // The contexts' pipes to a removed device are closed by the removal itself, not by their going away.
        inner.wrapped.retain(|&(_, d)| d != id);
        Self::tell_all(inner, &device.scope, || Notice::Removed(id, device.info.clone()))
    }

    /// Removes device `id` if it is in `route`'s scope.
    fn remove(&self, route: u64, id: u64) -> Vec<Arc<Route>> {
        let mut inner = self.lock();
        let scope = inner.routes.iter().find(|r| r.id == route).map(|r| r.scope.clone());
        if inner.devices.iter().any(|d| d.id == id && Some(&d.scope) == scope.as_ref()) {
            Self::remove_locked(&mut inner, id)
        } else {
            Vec::new()
        }
    }

    /// Removes the devices `owner` added (the Testing API's `reset()` is its own, not the context's).
    fn remove_all(&self, owner: u64) -> Vec<Arc<Route>> {
        let mut inner = self.lock();
        let ids: Vec<u64> = inner.devices.iter().filter(|d| d.owner == owner).map(|d| d.id).collect();
        ids.into_iter().flat_map(|id| Self::remove_locked(&mut inner, id)).collect()
    }

    fn wrap(&self, route: u64, id: u64) {
        let mut inner = self.lock();
        let scope = inner.routes.iter().find(|r| r.id == route).map(|r| r.scope.clone());
        if inner.devices.iter().any(|d| d.id == id && Some(&d.scope) == scope.as_ref()) && !inner.wrapped.contains(&(route, id)) {
            inner.wrapped.push((route, id));
        }
    }

    /// `[[id, info], ...]`: each info is the JSON the device was added with.
    fn list_json(&self, route: u64) -> String {
        let inner = self.lock();
        let scope = inner.routes.iter().find(|r| r.id == route).map(|r| r.scope.clone());
        let items: Vec<String> = inner.devices.iter().filter(|d| Some(&d.scope) == scope.as_ref()).map(|d| format!("[{},{}]", d.id, d.info)).collect();
        format!("[{}]", items.join(","))
    }

    /// The route's context is gone: the devices it added go with it, and the owners of the devices it had made
    /// `USBDevice`s for are told those were closed.
    fn unregister(&self, route: u64) -> Vec<Arc<Route>> {
        let mut inner = self.lock();
        inner.routes.retain(|r| r.id != route);
        let owned: Vec<u64> = inner.devices.iter().filter(|d| d.owner == route).map(|d| d.id).collect();
        let mut wake: Vec<Arc<Route>> = owned.into_iter().flat_map(|id| Self::remove_locked(&mut inner, id)).collect();
        let closed: Vec<u64> = inner.wrapped.iter().filter(|&&(r, _)| r == route).map(|&(_, d)| d).collect();
        inner.wrapped.retain(|&(r, _)| r != route);
        for id in closed {
            let Some(owner) = inner.devices.iter().find(|d| d.id == id).map(|d| d.owner) else { continue };
            if let Some(owner) = inner.routes.iter().find(|r| r.id == owner) {
                owner.inbox.lock().unwrap_or_else(|e| e.into_inner()).push_back(Notice::Closed(id));
                wake.push(owner.clone());
            }
        }
        wake
    }
}

/// A route's realm, on the thread that made it.
struct Local {
    /// The hub the route is in (its context's): the route leaves it when the entry goes.
    hub: UsbHub,
    page_id: u64,
    page: Weak<PageDom>,
    realm: WeakRealm,
    handler: Rc<Persistent>,
}

thread_local! {
    static ROUTES: RefCell<FxHashMap<u64, Local>> = RefCell::default();
}

/// Runs the routes' pending notice on their own threads: on this thread at once when `now` (the Testing API's calls, which
/// run from a task of their own, tell their contexts in it, as Chrome's mock does) or as a task of the page's loop when
/// not (a document going away must not run another one's script inside its teardown), through the route's poster on
/// another thread.
fn dispatch(wake: Vec<Arc<Route>>, now: bool) {
    for route in wake {
        if route.thread == std::thread::current().id() {
            if now {
                deliver(&route);
                continue;
            }
            let page = ROUTES.with(|routes| routes.borrow().get(&route.id).and_then(|local| local.page.upgrade()));
            if let Some(page) = page {
                page.post_task(Box::new(move || deliver(&route)));
            }
        } else if let Some(post) = route.poster.clone() {
            post(Box::new(move || deliver(&route)));
        }
    }
}

fn deliver(route: &Route) {
    let Some(notice) = route.inbox.lock().unwrap_or_else(|e| e.into_inner()).pop_front() else { return };
    let target = ROUTES.with(|routes| routes.borrow().get(&route.id).map(|local| (local.realm.clone(), local.handler.clone())));
    let Some((realm, handler)) = target else { return };
    let Some(realm) = realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let Some(handler) = handler.get(&s).as_object() else { return };
    let args = match notice {
        Notice::Added(id, info) => [s.string("added"), s.number(id as f64), s.string(&info)],
        Notice::Removed(id, info) => [s.string("removed"), s.number(id as f64), s.string(&info)],
        Notice::Closed(id) => [s.string("closed"), s.number(id as f64), s.string("")],
    };
    if let Err(error) = handler.call(None, &args) {
        s.report_exception(&error);
    }
}

/// The document `page` goes away: its routes leave the hub (see [`UsbHub::unregister`]).
pub(crate) fn dispose(page: &PageDom) {
    let ids: Vec<u64> = ROUTES.with(|routes| {
        let routes = routes.borrow();
        if routes.is_empty() {
            return Vec::new();
        }
        routes.iter().filter(|(_, local)| local.page_id == page.id()).map(|(id, _)| *id).collect()
    });
    for id in ids {
        let local = ROUTES.with(|routes| routes.borrow_mut().remove(&id));
        if let Some(local) = local {
            let wake = local.hub.unregister(id);
            drop(local);
            dispatch(wake, false);
        }
    }
}

/// A registry of pages' realms (thread_state.rs): a page that was dropped without its dispose having run leaves its entry,
/// which is dropped here, its route leaving the context's hub with it (no inbox is left growing there); an entry whose
/// page is alive names the static.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    let dead: Vec<(u64, Local)> = ROUTES.with(|routes| {
        let mut routes = routes.borrow_mut();
        let ids: Vec<u64> = routes.iter().filter(|(_, local)| local.page.strong_count() == 0).map(|(id, _)| *id).collect();
        let mut gone = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(local) = routes.remove(&id) {
                gone.push((id, local));
            }
        }
        gone
    });
    for (id, local) in dead {
        let wake = local.hub.unregister(id);
        drop(local);
        dispatch(wake, false);
    }
    ROUTES.with(|routes| !routes.borrow().is_empty()).then_some("usb::ROUTES")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(route: &Route) -> usize {
        route.inbox.lock().unwrap().len()
    }

    #[test]
    fn a_device_reaches_every_route_and_goes_with_its_owner() {
        let hub = UsbHub::default();
        let (a, b) = (hub.register(None, "s".into()), hub.register(None, "s".into()));
        let (id, wake) = hub.add(a.id, "{}").unwrap();
        assert_eq!(wake.len(), 2);
        assert_eq!((pending(&a), pending(&b)), (1, 1));
        assert_eq!(hub.list_json(a.id), "[[1,{}]]");
        // A context that made a USBDevice for it goes away: the adding context hears `Closed`.
        hub.wrap(b.id, id);
        let wake = hub.unregister(b.id);
        assert_eq!(wake.len(), 1);
        assert!(matches!(a.inbox.lock().unwrap().back(), Some(Notice::Closed(closed)) if *closed == id));
        // The owner goes away: so does the device.
        hub.unregister(a.id);
        let c = hub.register(None, "s".into());
        assert_eq!(hub.list_json(c.id), "[]");
    }

    #[test]
    fn reset_removes_only_the_devices_of_its_owner() {
        let hub = UsbHub::default();
        let (a, b) = (hub.register(None, "s".into()), hub.register(None, "s".into()));
        hub.add(a.id, "{}").unwrap();
        hub.add(b.id, "{}").unwrap();
        assert_eq!(hub.remove_all(a.id).len(), 2);
        assert_eq!(hub.list_json(b.id), "[[2,{}]]");
    }

    #[test]
    fn routes_of_two_hubs_never_cross_deliver() {
        // Two browser contexts on one thread: their route ids differ, so the per-thread registry keeps both.
        let (one, two) = (UsbHub::default(), UsbHub::default());
        let (a, b) = (one.register(None, "s".into()), two.register(None, "s".into()));
        assert_ne!(a.id, b.id);
        let (_, wake) = one.add(a.id, "{}").unwrap();
        assert_eq!(wake.len(), 1);
        assert_eq!((pending(&a), pending(&b)), (1, 0));
        assert_eq!(two.list_json(b.id), "[]");
        // A route is unknown to the other hub: it can add nothing there.
        assert!(two.add(a.id, "{}").is_err());
    }

    #[test]
    fn a_device_description_is_a_bounded_json_object() {
        let hub = UsbHub::default();
        let a = hub.register(None, "s".into());
        assert!(hub.add(a.id, "[1]").is_err());
        assert!(hub.add(a.id, "{\"a\":").is_err());
        assert!(hub.add(a.id, &format!("{{\"a\":\"{}\"}}", "x".repeat(MAX_INFO_BYTES))).is_err());
        for _ in 0..MAX_DEVICES {
            hub.add(a.id, "{ \"a\" : 1 }").unwrap();
        }
        assert!(hub.add(a.id, "{}").is_err());
        assert!(hub.list_json(a.id).starts_with("[[1,{\"a\":1}]"));
    }

    #[test]
    fn unrelated_scopes_never_see_each_others_devices() {
        let hub = UsbHub::default();
        let (a, b) = (hub.register(None, "top:https://a.test".into()), hub.register(None, "top:https://b.test".into()));
        let (id, wake) = hub.add(a.id, "{}").unwrap();
        assert_eq!(wake.len(), 1);
        assert_eq!((pending(&a), pending(&b)), (1, 0));
        assert_eq!(hub.list_json(b.id), "[]");
        // Another scope can neither remove nor claim a connection to it.
        assert!(hub.remove(b.id, id).is_empty());
        hub.wrap(b.id, id);
        assert!(hub.unregister(b.id).is_empty());
        assert_eq!(hub.list_json(a.id), "[[1,{}]]");
    }
}
