//! MutationObserver bindings over pyro-dom's native registration/record queues.
//! Callbacks and observer-to-node links are GC-traced JS properties, never
//! native self-roots. Only connected observed nodes and pending deliveries pin
//! wrappers. Safe-point scans inspect registered targets, not whole documents.
mod record;
use crate::{target::page_of, util::DomResultExt, PageDom};
use pyro_dom::{
    mutation::{ObserveInit, ObserverId},
    NodeId,
};
use pyro_js::{
    ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Persistent, RealmId, Scope, Value, WeakRealm,
};
use rustc_hash::FxHashMap;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
const CALLBACK: &str = "__lpMutationCallback";
const LINKS: &str = "__lpMutationObservers";

#[derive(Default)]
struct LinkSlots {
    next: u32,
    free: Vec<u32>,
}

#[derive(Default)]
pub(crate) struct BindingState {
    owner: RefCell<Weak<PageDom>>,
    observers: RefCell<FxHashMap<ObserverId, Weak<Observer>>>,
    pins: RefCell<FxHashMap<(RealmId, NodeId), Persistent>>,
    target_refcounts: RefCell<FxHashMap<(RealmId, NodeId), u32>>,
    link_slots: RefCell<FxHashMap<(RealmId, NodeId), LinkSlots>>,
    /// Mirrors of `!observers.is_empty()`, `!target_refcounts.is_empty()`, and `!pins.is_empty()` for
    /// borrow-free checks on every native callback.
    has_observers: Cell<bool>,
    has_active_targets: Cell<bool>,
    has_pins: Cell<bool>,
    pending_roots: RefCell<FxHashMap<ObserverId, Persistent>>,
    pending_drops: RefCell<Vec<ObserverId>>,
    helpers: RefCell<FxHashMap<RealmId, Persistent>>,
    queued: Cell<Option<(RealmId, u64)>>,
    generation: Cell<u64>,
    rooted: Cell<usize>,
    version: Cell<Option<u64>>,
    /// Bumped at every change of this struct that [`hook_pending`] looks at;
    /// with `Dom::hook_epoch`, the pair the hook last found nothing at.
    epoch: Cell<u64>,
    quiet: Cell<Option<(u64, u64)>>,
}
impl BindingState {
    /// Something `hook_pending` reads changed (see `quiet`).
    pub(crate) fn touch(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
    }
    #[inline]
    fn has_active_targets_or_pins(&self) -> bool {
        self.has_active_targets.get() || self.has_pins.get()
    }
    pub(crate) fn pending_drops_is_empty(&self) -> bool {
        self.pending_drops.borrow().is_empty()
    }
}
pub struct Observer {
    page: Weak<PageDom>,
    realm: WeakRealm,
    realm_id: RealmId,
    identity: IdentityKey,
    id: Cell<Option<ObserverId>>,
    targets: RefCell<FxHashMap<NodeId, u32>>,
}
impl Drop for Observer {
    fn drop(&mut self) {
        if let (Some(page), Some(id)) = (self.page.upgrade(), self.id.take()) {
            let targets = self.targets.take();
            if !targets.is_empty() {
                release_target_pins(&page, self.realm_id, targets.into_keys());
            }
            let mut observers = page.mutations.observers.borrow_mut();
            observers.remove(&id);
            page.mutations.has_observers.set(!observers.is_empty());
            drop(observers);
            page.mutations.rooted.set(0);
            match page.dom.try_borrow_mut() {
                Ok(mut dom) => dom.drop_observer(id),
                Err(_) => page.mutations.pending_drops.borrow_mut().push(id),
            }
            page.mutations.touch();
        }
    }
}
impl Observer {
    fn page(&self) -> JsResult<Rc<PageDom>> {
        self.page.upgrade().filter(|p| !p.is_disposed() && self.id.get().is_some()).ok_or(JsError::ContextDestroyed)
    }
    fn wrapper<'s>(&self, s: &Scope<'s>) -> JsResult<Object<'s>> {
        s.lookup_identity(self.identity).ok_or(JsError::ContextDestroyed)
    }
    fn disconnect(&self) -> JsResult<()> {
        let page = self.page()?;
        page.dom.borrow_mut().disconnect_observer(self.id.get().unwrap());
        let targets = self.targets.take();
        if let Some(realm) = self.realm.upgrade() {
            let scope = realm.scope()?;
            for (node, slot) in &targets {
                unlink(&scope, &page, *node, *slot)?;
            }
        }
        release_target_pins(&page, self.realm_id, targets.keys().copied());
        Ok(())
    }
}
pub struct MutationObserver;
impl JsClass for MutationObserver {
    const NAME: &'static str = "MutationObserver";
    type Data = Rc<Observer>;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, args| {
            args.require(1, "MutationObserver")?;
            let callback = args
                .get(0)
                .as_object()
                .filter(|v| v.is_function())
                .ok_or_else(|| JsError::Type("MutationObserver callback must be a function".into()))?;
            let page = page_of(s)?;
            if page.is_disposed() {
                return Err(JsError::ContextDestroyed);
            }
            let id = page.dom.borrow_mut().create_observer();
            let identity = page.event_identity(page.next_event_id());
            let observer = Rc::new(Observer {
                page: Rc::downgrade(&page),
                realm: s.realm().downgrade(),
                realm_id: s.realm_id(),
                identity,
                id: Cell::new(Some(id)),
                targets: RefCell::new(FxHashMap::default()),
            });
            page.mutations.observers.borrow_mut().insert(id, Rc::downgrade(&observer));
            page.mutations.has_observers.set(true);
            page.mutations.touch();
            let object = s.wrap_new::<Self>(observer, nt, Some(identity))?;
            s.set_hidden(object, CALLBACK, callback.value())?;
            Ok(object)
        });
        def.method("observe", 1, |s, observer, args| {
            args.require(1, "MutationObserver.observe")?;
            let node = s
                .unwrap::<crate::node::Node>(args.get(0))
                .ok_or_else(|| JsError::Type("observe target must be a Node".into()))?;
            let page = observer.page()?;
            if node.page().id() != page.id() {
                return Err(JsError::dom("NotSupportedError", "Observing a different PageDom is not implemented"));
            }
            let options = parse_options(s, &page, args.get(1))?;
            // Options may reenter or dispose the document. No DOM/state borrow
            // crosses a user getter, iterable, or string conversion.
            let page = observer.page()?;
            page.dom.borrow_mut().observe(observer.id.get().unwrap(), node.id, options).js()?;
            let realm = observer.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
            let owner = realm.scope()?;
            let existing = observer.targets.borrow().get(&node.id).copied();
            let slot = link(&owner, &page, node.id, observer.wrapper(&owner)?, existing)?;
            observer.targets.borrow_mut().insert(node.id, slot);
            if existing.is_none() {
                let mut counts = page.mutations.target_refcounts.borrow_mut();
                *counts.entry((owner.realm_id(), node.id)).or_insert(0) += 1;
                page.mutations.has_active_targets.set(true);
                drop(counts);
                pin_connected(&owner, &page, node.id)?;
                if page.mutations.version.get().is_none() {
                    if let Ok(dom) = page.dom.try_borrow() {
                        page.mutations.version.set(Some(dom.connectivity_version()));
                    }
                }
                page.mutations.touch();
            }
            Ok(s.undefined())
        });
        def.method("disconnect", 0, |s, observer, _| {
            observer.disconnect()?;
            Ok(s.undefined())
        });
        def.method("takeRecords", 0, |s, observer, _| {
            let page = observer.page()?;
            record::array(s, record::take(&page, observer.id.get().unwrap())?)
        });
    }
}
fn links<'s>(s: &Scope<'s>, object: Object<'s>, create: bool) -> JsResult<Option<Object<'s>>> {
    if let Some(array) = s.get_hidden(object, LINKS)?.and_then(|v| v.as_object()) {
        return Ok(Some(array));
    }
    if !create {
        return Ok(None);
    }
    let array = s.array(&[])?;
    array.set_prototype(s.null());
    s.set_hidden(object, LINKS, array.value())?;
    Ok(Some(array))
}
fn link(
    s: &Scope<'_>,
    page: &PageDom,
    node_id: NodeId,
    observer: Object<'_>,
    existing: Option<u32>,
) -> JsResult<u32> {
    let node = crate::node::wrap_node(s, page, node_id)?;
    let key = (s.realm_id(), node_id);
    if let Some(array) = links(s, node, false)? {
        if let Some(slot) = existing {
            return Ok(slot);
        }
        let slot = {
            let mut slots = page.mutations.link_slots.borrow_mut();
            let entry = slots.entry(key).or_insert_with(|| LinkSlots {
                next: array.get_atom("length").and_then(|v| v.to_number()).unwrap_or(0.0) as u32,
                free: Vec::new(),
            });
            entry.free.pop().unwrap_or_else(|| {
                let slot = entry.next;
                entry.next = entry.next.saturating_add(1);
                slot
            })
        };
        array.set_index(slot, observer.value())?;
        return Ok(slot);
    }
    let array = links(s, node, true)?.unwrap();
    page.mutations
        .link_slots
        .borrow_mut()
        .insert(key, LinkSlots { next: 1, free: Vec::new() });
    array.set_index(0, observer.value())?;
    Ok(0)
}
fn unlink(s: &Scope<'_>, page: &PageDom, node_id: NodeId, slot: u32) -> JsResult<()> {
    let Some(node) = page.node_wrapper(s, node_id) else { return Ok(()) };
    let Some(array) = links(s, node, false)? else { return Ok(()) };
    array.set_index(slot, s.undefined())?;
    if let Some(entry) = page.mutations.link_slots.borrow_mut().get_mut(&(s.realm_id(), node_id)) {
        entry.free.push(slot);
    }
    Ok(())
}
fn release_target_pins(page: &PageDom, realm_id: RealmId, nodes: impl IntoIterator<Item = NodeId>) {
    let mut counts = page.mutations.target_refcounts.borrow_mut();
    let mut unpinned = Vec::new();
    for node in nodes {
        let key = (realm_id, node);
        if let Some(c) = counts.get_mut(&key) {
            if *c <= 1 {
                counts.remove(&key);
                unpinned.push(key);
            } else {
                *c -= 1;
            }
        }
    }
    page.mutations.has_active_targets.set(!counts.is_empty());
    drop(counts);
    if !unpinned.is_empty() {
        let mut pins = page.mutations.pins.borrow_mut();
        for key in unpinned {
            let old = pins.remove(&key);
            drop(old);
        }
        page.mutations.has_pins.set(!pins.is_empty());
        page.mutations.touch();
    }
}

fn pin_connected(s: &Scope<'_>, page: &PageDom, node: NodeId) -> JsResult<()> {
    if page.dom.borrow().is_in_active_document(node) {
        let object = crate::node::wrap_node(s, page, node)?;
        page.mutations
            .pins
            .borrow_mut()
            .entry((s.realm_id(), node))
            .or_insert_with(|| Persistent::new(s, object.value()));
        page.mutations.has_pins.set(true);
        page.mutations.touch();
    }
    Ok(())
}
fn parse_options(s: &Scope<'_>, page: &PageDom, value: Value<'_>) -> JsResult<ObserveInit> {
    let helper = page.mutations.helpers.borrow().get(&s.realm_id()).cloned().ok_or(JsError::ContextDestroyed)?;
    let array = helper.get(s).as_object().unwrap().call(None, &[value])?.as_object().unwrap();
    let optional = |i| -> JsResult<Option<bool>> {
        let value = array.get_index(i)?;
        Ok((!value.is_undefined()).then(|| value.to_bool()))
    };
    let filter = array.get_index(0)?;
    let attribute_filter = if filter.is_undefined() {
        None
    } else {
        let list = filter.as_object().unwrap();
        let n = list.get_atom("length")?.to_number()? as u32;
        Some((0..n).map(|i| list.get_index(i)?.to_string()).collect::<JsResult<Vec<_>>>()?)
    };
    Ok(ObserveInit {
        attribute_filter,
        attribute_old_value: optional(1)?,
        attributes: optional(2)?,
        character_data: optional(3)?,
        character_data_old_value: optional(4)?,
        child_list: array.get_index(5)?.to_bool(),
        subtree: array.get_index(6)?.to_bool(),
    })
}

/// Called after a native callback (once its borrows have dropped), and from
/// PageDom.after_task for parser/native mutations. No observer callback runs
/// inline here: Promise reactions provide coalesced microtask delivery.
pub fn checkpoint(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    // Slot changes, selectedcontent updates (HTML queues the latter as
    // microtasks too) and focus resets ride the mutation observer microtask.
    let slots_signaled = page.dom.try_borrow().is_ok_and(|d| d.has_signaled_slots() || d.has_selectedcontent_updates() || d.has_focus_resets());
    let has_named_obs = page.named_fallback.borrow().observer_id.is_some();
    // No observer, nothing pinned, nothing to drop: nothing to do (this runs
    // after every DOM call from script).
    if page.mutations.observers.borrow().is_empty()
        && page.mutations.pins.borrow().is_empty()
        && page.mutations.pending_drops.borrow().is_empty()
        && page.mutations.pending_roots.borrow().is_empty()
        && !slots_signaled
        && (!has_named_obs
            || !page
                .dom
                .try_borrow()
                .is_ok_and(|d| d.has_pending_observers_from(page.mutations.rooted.get())))
    {
        return;
    }
    let (new_pending, conn_version, had_drops) = {
        let Ok(mut dom) = page.dom.try_borrow_mut() else { return };
        let drops = page.mutations.pending_drops.take();
        let had_drops = !drops.is_empty();
        for id in drops {
            dom.drop_observer(id);
            page.mutations.rooted.set(0);
        }
        (dom.pending_observers_from(page.mutations.rooted.get()), dom.connectivity_version(), had_drops)
    };
    if had_drops || !new_pending.is_empty() {
        page.mutations.rooted.set(page.mutations.rooted.get() + new_pending.len());
        page.mutations.touch();
    }
    let named_obs_id = page.named_fallback.borrow().observer_id;
    let mut named_pending = false;
    let mut scheduling_realm = None;
    for id in new_pending {
        if Some(id) == named_obs_id {
            named_pending = true;
            continue;
        }
        let observer = page.mutations.observers.borrow().get(&id).and_then(Weak::upgrade);
        let Some(observer) = observer else { continue };
        let Some(realm) = observer.realm.upgrade() else { continue };
        let Ok(s) = realm.scope() else { continue };
        if let Ok(wrapper) = observer.wrapper(&s) {
            page.mutations.pending_roots.borrow_mut().entry(id).or_insert_with(|| Persistent::new(&s, wrapper.value()));
            scheduling_realm = Some(realm.clone());
        }
    }
    if (!page.mutations.pending_roots.borrow().is_empty() || slots_signaled || named_pending)
        && page.mutations.queued.get().is_none()
    {
        let realm = scheduling_realm
            .or_else(|| {
                page.mutations
                    .observers
                    .borrow()
                    .values()
                    .filter_map(Weak::upgrade)
                    .find_map(|observer| observer.realm.upgrade())
            })
            .or_else(|| page.main_world_realm());
        if let Some(realm) = realm {
            if let Ok(s) = realm.scope() {
                let generation = page.mutations.generation.get().wrapping_add(1);
                page.mutations.generation.set(generation);
                let ticket = (realm.id(), generation);
                page.mutations.queued.set(Some(ticket));
                page.mutations.touch();
                let weak = Rc::downgrade(page);
                if let Err(error) = s.then(
                    s.undefined(),
                    move |_, _| {
                        if let Some(page) = weak.upgrade() {
                            if page.mutations.queued.get() == Some(ticket) {
                                notify(&page)
                            }
                        }
                    },
                    |_, _| {},
                ) {
                    page.mutations.queued.set(None);
                    page.mutations.touch();
                    s.report_exception(&error);
                }
            }
        }
    }
    // Reconcile only observed targets when active-document connectivity changed.
    let previous = page.mutations.version.replace(Some(conn_version));
    if previous != Some(conn_version) && pins_out_of_date(page) {
        let observers: Vec<_> = page.mutations.observers.borrow().values().filter_map(Weak::upgrade).collect();
        let mut needed = FxHashMap::default();
        for observer in observers {
            let Some(realm) = observer.realm.upgrade() else { continue };
            let Ok(s) = realm.scope() else { continue };
            let targets = observer.targets.borrow().clone();
            for node in targets.keys().copied() {
                if page.dom.borrow().is_in_active_document(node) {
                    needed.insert((realm.id(), node), ());
                    let _ = pin_connected(&s, page, node);
                }
            }
        }
        let stale: Vec<_> = page.mutations.pins.borrow().keys().filter(|k| !needed.contains_key(k)).copied().collect();
        for key in stale {
            let old = page.mutations.pins.borrow_mut().remove(&key);
            drop(old);
        }
        page.mutations.has_pins.set(!page.mutations.pins.borrow().is_empty());
    }
}
/// Whether some observed target's pin no longer matches whether it is in
/// the active document (or a pin outlived its target), so `checkpoint` must
/// reconcile. Runs no script and allocates nothing.
fn pins_out_of_date(page: &PageDom) -> bool {
    let Ok(dom) = page.dom.try_borrow() else { return true };
    pins_out_of_date_with_dom(page, &dom)
}

fn pins_out_of_date_with_dom(page: &PageDom, dom: &pyro_dom::Dom) -> bool {
    let Ok(pins) = page.mutations.pins.try_borrow() else { return true };
    let Ok(counts) = page.mutations.target_refcounts.try_borrow() else { return true };
    let mut pinned_targets = 0usize;
    for &(realm_id, node) in counts.keys() {
        let pinned = pins.contains_key(&(realm_id, node));
        if pinned != dom.is_in_active_document(node) {
            return true;
        }
        pinned_targets += usize::from(pinned);
    }
    pins.len() != pinned_targets
}

fn notify(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    page.mutations.queued.set(None);
    page.mutations.rooted.set(0);
    page.mutations.touch();
    // Selectedcontent updates queued by option removals and moves: their
    // mutations reach the observers below.
    if let Ok(mut dom) = page.dom.try_borrow_mut() {
        if dom.has_selectedcontent_updates() {
            dom.run_selectedcontent_updates();
        }
    }
    // "Notify mutation observers": the signal set is taken now (slot
    // changes made by the callbacks join the next compound microtask), and
    // its slots get `slotchange` after every observer callback has run.
    let slots = page.dom.borrow_mut().take_signaled_slots();
    // The signal set holds its slots strongly across the callbacks.
    let slot_holds = if slots.is_empty() { None } else { crate::collections::NodeHolds::new(page, slots.clone()).ok() };
    let pending = page.dom.borrow_mut().take_pending_observers();
    let named_obs_id = page.named_fallback.borrow().observer_id;
    if let Some(named_obs_id) = named_obs_id {
        if pending.contains(&named_obs_id) {
            crate::window::process_named_fallback_records(page, named_obs_id);
        }
    }
    let roots = page.mutations.pending_roots.take();
    // Snapshot binding identities as well as native ids: a callback can dispose
    // another realm and create an observer that reuses its native slot.
    let observers: Vec<_> = pending
        .into_iter()
        .filter_map(|id| {
            page.mutations.observers.borrow().get(&id).and_then(Weak::upgrade).map(|observer| (id, observer))
        })
        .collect();
    for (id, observer) in observers {
        if observer.id.get() != Some(id) {
            continue;
        }
        page.dom.borrow_mut().clear_transient(id);
        let Some(realm) = observer.realm.upgrade() else { continue };
        let Ok(s) = realm.scope() else { continue };
        // Web IDL "invoke a callback function": an exception of the callback
        // is reported to the global of the callback's own realm, which is not
        // the observer's when the function came from another window.
        let mut callback_realm = None;
        let result = (|| {
            let records = record::take(page, id)?;
            if records.is_empty() {
                return Ok(());
            }
            let wrapper = roots
                .get(&id)
                .map(|p| p.get(&s))
                .and_then(|v| v.as_object())
                .or_else(|| s.lookup_identity(observer.identity))
                .ok_or(JsError::ContextDestroyed)?;
            let callback =
                s.get_hidden(wrapper, CALLBACK)?.and_then(|v| v.as_object()).ok_or(JsError::ContextDestroyed)?;
            let records = record::array(&s, records)?;
            callback_realm = s.object_realm(callback).filter(|r| r.id() != s.realm_id());
            callback.call(Some(wrapper), &[records, wrapper.value()])?;
            Ok(())
        })();
        if let Err(error) = result {
            match callback_realm.as_ref().and_then(|r| r.scope().ok()) {
                Some(owner) => owner.report_exception(&error),
                None => s.report_exception(&error),
            }
        }
    }
    drop(roots);
    // A callback may have disposed the page (a navigation).
    if !page.is_disposed() {
        for slot in slots {
            crate::input::fire_simple(page, slot, "slotchange", true, false);
        }
    }
    drop(slot_holds);
    // HTML focus fixup rule (whatwg/html#13050): the documents whose focused element was removed
    // and that nothing has explicitly focused since get `focusreset`, after the observer callbacks
    // and `slotchange` (which may have focused something: the list is taken only now). A handler
    // that removes another focused element queues its own, for a later microtask.
    if !page.is_disposed() {
        let docs = page.dom.borrow_mut().take_focus_resets();
        for doc in docs {
            // The document's own page (an iframe's document is its own window's).
            let target = if doc == page.document() { Some(page.clone()) } else { crate::input::sibling_page_of_document(page, doc) };
            if let Some(target) = target {
                crate::input::fire_simple(&target, doc, "focusreset", false, false);
            }
        }
    }
    // Native-only embedders can cause mutations inside a callback without a
    // runtime hook; make sure those also get a subsequent notification.
    checkpoint(page);
}
pub(crate) fn after_task(page: &PageDom) {
    let owner = page.mutations.owner.borrow().upgrade();
    if let Some(page) = owner {
        checkpoint(&page)
    }
}
/// `helper` converts a MutationObserverInit (install.js `mutationOptions`).
pub(crate) fn install(s: &Scope<'_>, page: &Rc<PageDom>, helper: pyro_js::Value<'_>) -> JsResult<()> {
    page.mutations.helpers.borrow_mut().insert(s.realm_id(), Persistent::new(s, helper));
    bind(s, page)
}

/// The realm of `old`'s window now serves `new` (Window reuse): its helper
/// moves along.
pub(crate) fn adopt_realm(old: &PageDom, new: &PageDom, realm: RealmId) {
    let helper = old.mutations.helpers.borrow_mut().remove(&realm);
    if let Some(helper) = helper {
        new.mutations.helpers.borrow_mut().insert(realm, helper);
    }
    let nf_entry = old.named_fallback.borrow_mut().realms.remove(&realm);
    if let Some(entry) = nf_entry {
        new.named_fallback.borrow_mut().realms.insert(realm, entry);
        crate::window::ensure_named_fallback_observer(new);
    }
}

/// The realm's native callback hooks, for `page`.
pub(crate) fn bind(s: &Scope<'_>, page: &Rc<PageDom>) -> JsResult<()> {
    *page.mutations.owner.borrow_mut() = Rc::downgrade(page);
    let weak = Rc::downgrade(page);
    s.realm().set_native_callback_hook(Some(Rc::new(move |s| {
        if let Some(page) = weak.upgrade() {
            // First: the payloads of finalized wrappers, whose destructors
            // release DOM nodes the sweep below then frees.
            if s.realm().pending_finalizers() >= FINALIZER_DRAIN && s.drain_finalized_in_outermost_callback().is_some()
            {
                page.sweep_released_nodes();
            }
            page.flush_mutation_events(Some(s));
            page.update_render_blocking();
            crate::custom::run_created_upgrades(&page);
            crate::custom::run_reactions(&page);
            crate::custom::run_upgrades(&page);
            crate::css_modules::drain_shadow_adopted(&page);
            checkpoint(&page);
            crate::html::current_src_checkpoint(&page, s);
        }
    })))?;
    let weak = Rc::downgrade(page);
    let realm = s.realm().downgrade();
    s.realm().set_native_callback_pending(Some(Rc::new(move || {
        // Runs after every native callback that is not a pure one: the page
        // is read through the weak handle with no reference count touched.
        // SAFETY: a strong count above zero means the page is alive, and it
        // stays so while `hook_pending` runs (`Rc` is single-threaded, and
        // the check runs no script and drops no handle).
        (weak.strong_count() != 0 && hook_pending(unsafe { &*weak.as_ptr() }))
            || realm.pending_finalizers() >= FINALIZER_DRAIN
    })))?;
    Ok(())
}

/// Finalized wrappers whose payloads wait for a safe point, from which the
/// hook drains them inside the task instead of after it (`Browser::checkpoint`):
/// a task that creates and drops wrappers by the million (an `innerHTML`
/// rebuild loop, a big render) otherwise keeps every payload and DOM node
/// until it ends. A collection finalizes wrappers by the tens of thousands,
/// so a drain follows nearly every collection and costs nothing between.
const FINALIZER_DRAIN: usize = 4096;

/// Whether the native callback hook (iframe events, then [`checkpoint`]) has
/// anything to do. Conservative: true whenever either could act.
fn hook_pending(page: &PageDom) -> bool {
    if page.is_disposed() {
        return false;
    }
    let Ok(dom) = page.dom.try_borrow() else { return true };
    // `<img>` relevant mutations queue their microtask right away (`html::current_src_checkpoint`).
    if dom.has_current_src_updates() {
        return true;
    }
    let m = &page.mutations;
    // Every condition below changes only with `Dom::hook_epoch` (an entry in
    // one of the queues the hook drains), `epoch` (this struct) or, for the
    // two passes that follow every mutation, `Dom::version`: a pair the hook
    // already found quiet needs no second look while neither pass looks at
    // the tree. Native callbacks come in bursts of tens of thousands, most
    // of them mutating nothing the hook drains.
    let now = (dom.hook_epoch(), m.epoch.get());
    if m.quiet.get() == Some(now) && !follows_version(page, &dom, m) {
        return false;
    }
    let pending = hook_pending_slow(page, &dom, m);
    if !pending {
        m.quiet.set(Some(now));
    }
    pending
}

/// Whether a pass of the hook that runs after any mutation would look at the
/// tree again: the render-blocking evaluation while the set can change, and
/// the reconcile pass of `checkpoint` while active observed targets or pins exist.
#[inline]
fn follows_version(page: &PageDom, dom: &pyro_dom::Dom, m: &BindingState) -> bool {
    if page.render_blocking_follows_version(dom) {
        return true;
    }
    if m.has_active_targets_or_pins() {
        let conn_ver = dom.connectivity_version();
        if m.version.get() != Some(conn_ver) {
            if pins_out_of_date_with_dom(page, dom) {
                return true;
            }
            m.version.set(Some(conn_ver));
        }
    }
    false
}

/// Whether a document of another window holds queued custom element reactions this window's hook
/// can run. HTML runs an element's [CEReactions] queue when the call returns, and a call can
/// return from another window's realm than the one the element was created for (a top-window
/// element appended to an iframe's document runs the iframe realm's `appendChild`): the queue is
/// under the element's creation document, `crate::custom::run_reactions` runs it through that
/// document's window, so this hook has to let it. A queue whose window is gone is not pending
/// (no window can run it), so it cannot keep every native callback awake; the answer is cached
/// with the rest of `hook_pending`'s (`BindingState::quiet`), and the test costs nothing while no
/// reaction is queued (one flag).
fn other_window_reactions(page: &PageDom, dom: &pyro_dom::Dom) -> bool {
    dom.has_custom_reactions()
        && dom.custom_reaction_documents().into_iter().any(|doc| {
            doc != page.document() && crate::custom::sibling_document_page(page, doc).is_some()
        })
}

fn hook_pending_slow(page: &PageDom, dom: &pyro_dom::Dom, m: &BindingState) -> bool {
    dom.has_iframe_events()
        || dom.has_changed_popovers()
        || dom.has_removed_fullscreen()
        || dom.has_details_toggles()
        || dom.has_closed_dialogs()
        || dom.has_pending_shadow_adopted()
        || dom.has_media_events()
        || dom.has_pending_resource_hook()
        || page.render_blocking_pending(dom)
        || dom.has_custom_reactions_for(page.document())
        || other_window_reactions(page, dom)
        || dom.has_upgrade_candidates()
        || ((dom.has_signaled_slots() || dom.has_selectedcontent_updates() || dom.has_focus_resets()) && m.queued.get().is_none())
        || !m.pending_drops.borrow().is_empty()
        || dom.has_pending_observers_from(m.rooted.get())
        || (!m.pending_roots.borrow().is_empty() && m.queued.get().is_none())
        // The reconcile pass of `checkpoint` only acts on active observed targets or pins;
        // it is idempotent, so a version it skipped is reconciled later.
        || (m.has_active_targets_or_pins()
            && m.version.get() != Some(dom.connectivity_version())
            && pins_out_of_date_with_dom(page, dom))
}
pub(crate) fn cancel_realm(page: &PageDom, realm: RealmId) {
    if page.mutations.queued.get().is_some_and(|(owner, _)| owner == realm) {
        page.mutations.queued.set(None);
    }
    page.mutations.touch();
    let observers: Vec<_> =
        page.mutations.observers.borrow().values().filter_map(Weak::upgrade).filter(|o| o.realm_id == realm).collect();
    for observer in observers {
        if let Some(id) = observer.id.take() {
            page.dom.borrow_mut().drop_observer(id);
            page.mutations.observers.borrow_mut().remove(&id);
            let old = page.mutations.pending_roots.borrow_mut().remove(&id);
            drop(old);
        }
        observer.targets.borrow_mut().clear();
    }
    page.mutations.has_observers.set(!page.mutations.observers.borrow().is_empty());
    page.mutations.rooted.set(0);
    let keys: Vec<_> = page.mutations.pins.borrow().keys().filter(|(r, _)| *r == realm).copied().collect();
    for key in keys {
        let old = page.mutations.pins.borrow_mut().remove(&key);
        drop(old);
    }
    page.mutations.has_pins.set(!page.mutations.pins.borrow().is_empty());
    let mut counts = page.mutations.target_refcounts.borrow_mut();
    counts.retain(|(r, _), _| *r != realm);
    page.mutations.has_active_targets.set(!counts.is_empty());
    drop(counts);
    page.mutations.link_slots.borrow_mut().retain(|(r, _), _| *r != realm);
    page.mutations.helpers.borrow_mut().remove(&realm);
    page.named_fallback.borrow_mut().realms.remove(&realm);
}
pub(crate) fn dispose(page: &PageDom) {
    if let Some(obs_id) = page.named_fallback.borrow_mut().observer_id.take() {
        if let Ok(mut dom) = page.dom.try_borrow_mut() {
            dom.drop_observer(obs_id);
        }
    }
    page.named_fallback.borrow_mut().realms.clear();
    let realms: Vec<_> = page.mutations.helpers.borrow().keys().copied().collect();
    for realm in realms {
        cancel_realm(page, realm)
    }
    drop(page.mutations.pending_roots.take());
    drop(page.mutations.pins.take());
    drop(page.mutations.target_refcounts.take());
    drop(page.mutations.link_slots.take());
    page.mutations.has_active_targets.set(false);
    page.mutations.has_pins.set(false);
}
pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<MutationObserver>();
    engine.register::<record::MutationRecord>();
}
