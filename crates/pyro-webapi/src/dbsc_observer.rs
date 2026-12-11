//! `DeviceBoundSessionRegistrationObserver` (`[Exposed=Window, SecureContext]`) for
//! Device Bound Session Credentials: observes active and newly registered DBSC sessions
//! visible to this document's origin/site, subject to `AbortSignal` and document eligibility.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pyro_js::{
    ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Persistent, RealmId, Scope, Value, WeakRealm,
};
use pyro_net::DbscObservedSession;
use rustc_hash::FxHashMap;

use crate::abort::{AbortRegistration, AbortSignal};
use crate::page::PageDom;
use crate::target::page_of;

const CALLBACK: &str = "__lpDbscObserverCallback";

#[derive(Default)]
pub(crate) struct BindingState {
    observers: RefCell<Vec<Weak<Observer>>>,
    pins: RefCell<FxHashMap<u64, Persistent>>,
}

pub struct Observer {
    page: Weak<PageDom>,
    realm: WeakRealm,
    realm_id: RealmId,
    identity: IdentityKey,
    id: u64,
    observing: Cell<bool>,
    aborted: Cell<bool>,
    generation: Cell<u64>,
    abort_reg: RefCell<Option<AbortRegistration>>,
}

impl Observer {
    fn page(&self) -> JsResult<Rc<PageDom>> {
        self.page.upgrade().ok_or(JsError::ContextDestroyed)
    }

    fn disconnect(&self, page: &PageDom) {
        self.observing.set(false);
        self.generation.set(self.generation.get().wrapping_add(1));
        let old = page.dbsc_observers.pins.borrow_mut().remove(&self.id);
        drop(old);
        page.dbsc_observers
            .observers
            .borrow_mut()
            .retain(|w| w.upgrade().is_some_and(|o| o.id != self.id && o.observing.get()));
    }
}

/// Whether a document is eligible to observe persistent DBSC sessions: must be live,
/// attached, secure, non-opaque, not credentialless, and in a first-party chain.
pub fn is_eligible(page: &PageDom) -> bool {
    if page.is_disposed() || page.is_detached() {
        return false;
    }
    if page.anonymous.borrow().is_some() {
        return false;
    }
    if page.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite {
        return false;
    }
    if !crate::secure_context::secure_page(page) {
        return false;
    }
    url::Url::parse(&page.document_url())
        .ok()
        .is_some_and(|u| matches!(u.origin(), url::Origin::Tuple(..)))
}

pub struct DbscObserver;

impl JsClass for DbscObserver {
    const NAME: &'static str = "DeviceBoundSessionRegistrationObserver";
    type Data = Rc<Observer>;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, args| {
            args.require(1, "DeviceBoundSessionRegistrationObserver")?;
            let page = page_of(s)?;
            if page.is_disposed() {
                return Err(JsError::ContextDestroyed);
            }
            if crate::storage::tuple_origin(s, &page).is_none() {
                return Err(JsError::dom(
                    "SecurityError",
                    "DeviceBoundSessionRegistrationObserver cannot be constructed in an opaque origin.",
                ));
            }
            let callback = args
                .get(0)
                .as_object()
                .filter(|o| o.is_function())
                .ok_or_else(|| {
                    JsError::Type(
                        "Failed to construct 'DeviceBoundSessionRegistrationObserver': parameter 1 is not of type 'Function'."
                            .into(),
                    )
                })?;

            let mut aborted = false;
            let mut signal_data = None;
            let opts_val = args.get(1);
            if !opts_val.is_undefined() && !opts_val.is_null() {
                let opts = opts_val.as_object().ok_or_else(|| {
                    JsError::Type(
                        "Failed to construct 'DeviceBoundSessionRegistrationObserver': The provided value is not of type 'DeviceBoundSessionRegistrationObserverOptions'."
                            .into(),
                    )
                })?;
                let sig_val = opts.get_atom("signal")?;
                if !sig_val.is_undefined() {
                    let sig = s.unwrap::<AbortSignal>(sig_val).ok_or_else(|| {
                        JsError::Type(
                            "Failed to construct 'DeviceBoundSessionRegistrationObserver': Failed to read the 'signal' property from 'DeviceBoundSessionRegistrationObserverOptions': Failed to convert value to 'AbortSignal'."
                                .into(),
                        )
                    })?;
                    if sig.aborted() {
                        aborted = true;
                    } else {
                        signal_data = Some(sig);
                    }
                }
            }

            let id = page.next_event_id();
            let identity = page.event_identity(id);
            let observer = Rc::new(Observer {
                page: Rc::downgrade(&page),
                realm: s.realm().downgrade(),
                realm_id: s.realm_id(),
                identity,
                id,
                observing: Cell::new(false),
                aborted: Cell::new(aborted),
                generation: Cell::new(0),
                abort_reg: RefCell::new(None),
            });
            if let Some(sig) = signal_data {
                let weak = Rc::downgrade(&observer);
                let reg = sig.register_native(Box::new(move |page| {
                    if let Some(obs) = weak.upgrade() {
                        obs.aborted.set(true);
                        obs.disconnect(page);
                    }
                }));
                *observer.abort_reg.borrow_mut() = reg;
            }
            let wrapper = s.wrap_new::<Self>(observer, nt, Some(identity))?;
            s.set_hidden(wrapper, CALLBACK, callback.value())?;
            Ok(wrapper)
        });

        def.method("observe", 0, |s, obs, _args| {
            if obs.aborted.get() || obs.observing.get() {
                return Ok(s.undefined());
            }
            let page = obs.page()?;
            if page.is_disposed() {
                return Ok(s.undefined());
            }
            let gen = obs.generation.get().wrapping_add(1);
            obs.generation.set(gen);
            obs.observing.set(true);
            if let Some(wrapper) = s.lookup_identity(obs.identity) {
                page.dbsc_observers.pins.borrow_mut().insert(obs.id, Persistent::new(s, wrapper.value()));
            }
            {
                let mut list = page.dbsc_observers.observers.borrow_mut();
                list.retain(|w| w.upgrade().is_some_and(|o| o.id != obs.id && o.observing.get()));
                list.push(Rc::downgrade(obs));
            }
            if !is_eligible(&page) {
                return Ok(s.undefined());
            }
            let Ok(doc_url) = url::Url::parse(&page.document_url()) else {
                return Ok(s.undefined());
            };
            let existing = page
                .net
                .borrow()
                .as_ref()
                .map(|net| net.dbsc_sessions_for(&doc_url))
                .unwrap_or_default();
            if !existing.is_empty() {
                let weak_obs = Rc::downgrade(obs);
                let weak_page = Rc::downgrade(&page);
                page.post_task(Box::new(move || {
                    let Some(page) = weak_page.upgrade() else { return };
                    let Some(obs) = weak_obs.upgrade() else { return };
                    if page.is_disposed() || obs.aborted.get() || !obs.observing.get() || obs.generation.get() != gen {
                        return;
                    }
                    deliver(&page, &obs, &existing);
                }));
            }
            Ok(s.undefined())
        });

        def.method("disconnect", 0, |s, obs, _args| {
            if let Ok(page) = obs.page() {
                obs.disconnect(&page);
            } else {
                obs.observing.set(false);
                obs.generation.set(obs.generation.get().wrapping_add(1));
            }
            Ok(s.undefined())
        });
    }
}

/// Dispatches a newly registered DBSC session to eligible active observers of `page`
/// in subscription order on a queued DOM task.
pub fn notify_registration(page: &Rc<PageDom>, session: &DbscObservedSession) {
    if !is_eligible(page) {
        return;
    }
    let Ok(doc_url) = url::Url::parse(&page.document_url()) else {
        return;
    };
    if !session.visible_to(&doc_url) {
        return;
    }
    let active: Vec<(Weak<Observer>, u64)> = page
        .dbsc_observers
        .observers
        .borrow()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|o| o.observing.get() && !o.aborted.get())
        .map(|o| {
            let gen = o.generation.get();
            (Rc::downgrade(&o), gen)
        })
        .collect();
    if active.is_empty() {
        return;
    }
    let weak_page = Rc::downgrade(page);
    let batch = [session.clone()];
    page.post_task(Box::new(move || {
        let Some(page) = weak_page.upgrade() else { return };
        if !is_eligible(&page) {
            return;
        }
        for (weak_obs, gen) in active {
            let Some(obs) = weak_obs.upgrade() else { continue };
            if obs.aborted.get() || !obs.observing.get() || obs.generation.get() != gen {
                continue;
            }
            deliver(&page, &obs, &batch);
        }
    }));
}

fn build_entries<'s>(s: &Scope<'s>, sessions: &[DbscObservedSession]) -> JsResult<Value<'s>> {
    let mut items = pyro_js::RootedVec::new();
    for session in sessions {
        let obj = s.object();
        obj.set_atom("sessionId", s.string(&session.id))?;
        obj.set_atom("refreshURL", s.string(session.refresh_url.as_str()))?;
        obj.set_atom("creationTime", s.number(session.creation_time_ms))?;
        items.push(s, obj.value());
    }
    Ok(s.array(&items.iter(s).collect::<Vec<_>>())?.value())
}

fn deliver(page: &Rc<PageDom>, observer: &Observer, sessions: &[DbscObservedSession]) {
    let Some(realm) = observer.realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let mut callback_realm = None;
    let result: JsResult<()> = (|| {
        let wrapper = s.lookup_identity(observer.identity).ok_or(JsError::ContextDestroyed)?;
        let _root = Persistent::new(&s, wrapper.value());
        let callback = s
            .get_hidden(wrapper, CALLBACK)?
            .and_then(|v| v.as_object())
            .ok_or(JsError::ContextDestroyed)?;
        let entries = build_entries(&s, sessions)?;
        callback_realm = s.object_realm(callback).filter(|r| r.id() != s.realm_id());
        let _span = crate::perf::script::ScriptSpan::begin(
            page,
            &s,
            crate::perf::script::ScriptKind::UserCallback,
            crate::perf::script::Invoker::Fixed("DeviceBoundSessionRegistrationObserverCallback"),
            Some(callback),
        );
        callback.call(Some(wrapper), &[entries, wrapper.value()])?;
        Ok(())
    })();
    if let Err(error) = result {
        match callback_realm.as_ref().and_then(|r| r.scope().ok()) {
            Some(owner) => owner.report_exception(&error),
            None => s.report_exception(&error),
        }
    }
}

pub(crate) fn cancel_realm(page: &PageDom, realm: RealmId) {
    let observers: Vec<_> = page
        .dbsc_observers
        .observers
        .borrow()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|o| o.realm_id == realm)
        .collect();
    for observer in observers {
        observer.disconnect(page);
    }
}

pub(crate) fn dispose(page: &PageDom) {
    let observers: Vec<_> = page.dbsc_observers.observers.borrow().iter().filter_map(Weak::upgrade).collect();
    for observer in observers {
        observer.observing.set(false);
        observer.generation.set(observer.generation.get().wrapping_add(1));
        *observer.abort_reg.borrow_mut() = None;
    }
    page.dbsc_observers.observers.borrow_mut().clear();
    let pins = std::mem::take(&mut *page.dbsc_observers.pins.borrow_mut());
    drop(pins);
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<DbscObserver>();
}
