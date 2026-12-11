//! `MessageChannel` / `MessagePort` (HTML §9.4) for same-realm messaging,
//! and `BroadcastChannel` (HTML §9.5) across the documents of a browser
//! context (see the end of this file).
//!
//! Each port is a non-node EventTarget. `postMessage` structured-clones the
//! message (the realm's original `structuredClone`, so non-cloneable values
//! throw DataCloneError) and queues it on the entangled port. A started port
//! delivers each message as its own task, in FIFO order, as a trusted
//! `MessageEvent` (`origin` "", no `source`, no `ports`). Messages wait while
//! the port is not started; `start()` or assigning `onmessage` starts it,
//! `addEventListener("message")` does not.
//!
//! `close()` disentangles both ports; later posts on either side are dropped
//! and the closed port drops its undelivered messages (upstream
//! MessagePort.zig, Chromium).
//!
//! Lifetime: a started, open port that is entangled or still holds
//! undelivered messages is pinned so its listeners keep running without a JS
//! reference (HTML keeps such ports alive). The pin is re-evaluated on
//! enqueue, start, delivery, close (including the peer's) and when the peer
//! is collected, and every pin is released with the page. A queued but
//! unstarted port is not pinned.
//!
//! Transfer: a MessagePort in a transfer list (`postMessage(m, [port])`,
//! `{transfer}`, `structuredClone`, `window.postMessage`) moves to the
//! receiving realm, which may be another frame or page of this thread's VM: a
//! new port there takes over the entanglement and the undelivered messages,
//! and the original is detached (posts on it are dropped; transferring it
//! again throws DataCloneError). ArrayBuffers in the list are detached.
//! Messages are cloned into the receiving port's realm when posted.
//!
//! Across threads (to or from a dedicated or service worker, through
//! `Worker`'s, the worker global's, `ServiceWorker`'s or `Client`'s
//! `postMessage` or another port already there), the pair
//! switches to a `port_link::Pipe`: messages are serialized
//! (`structured_clone::encode_message`), queued on the pipe and announced to
//! the receiving thread's loop by one posted task each; the receiving port
//! deserializes each when it delivers it, firing `messageerror` if that fails.
//! Such a port is registered in `REMOTE` (thread-local, by id) while it
//! stands for a side of a pipe, so those tasks find it.
//!
//! Gaps (explicit): a MessagePort is not cloneable as data (DataCloneError).
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Object, Persistent, Scope, WeakRealm};
use rustc_hash::FxHashMap;

use crate::port_link::{Link, Owner, TransitEnd, WeakPipe};
use crate::structured_clone::MessagePayload;

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;
use crate::target::{fire, page_of, pin_target, target_object, unpin_target, EventTarget, EventTargetData};
use pyro_dom::events::TargetKey;

pub(crate) struct PortInner {
    target: EventTargetData,
    realm: WeakRealm,
    peer: RefCell<Weak<PortInner>>,
    /// Cluster-bound messages are deserialized in the port's final receiving realm, with optional
    /// `(is_active, has_been_active)` user activation snapshot (`includeUserActivation: true`).
    queue: RefCell<VecDeque<(MessagePayload, Option<(bool, bool)>)>>,
    started: Cell<bool>,
    closed: Cell<bool>,
    /// Transferred away: this object no longer stands for the port.
    detached: Cell<bool>,
    /// Whether the wrapper is currently pinned (see `update_pin`).
    pinned: Cell<bool>,
    /// The side of a cross-thread pipe this port stands for (then `peer`
    /// is empty), with its id in `REMOTE`.
    remote: RefCell<Option<Link>>,
    remote_id: Cell<u64>,
}

thread_local! {
    /// This thread's ports that stand for a side of a pipe, by id: the
    /// target of the tasks other threads post for them.
    static REMOTE: RefCell<FxHashMap<u64, Weak<PortInner>>> = RefCell::default();
    /// The pipes this thread's pages made, by page id: swept when the page
    /// goes (`port_link::close_orphans`).
    static MADE: RefCell<Vec<(u64, WeakPipe)>> = const { RefCell::new(Vec::new()) };
}
static NEXT_REMOTE: AtomicU64 = AtomicU64::new(1);

/// A message arrived on the pipe side port `id` stands for (a task posted
/// by the sending thread): a started port delivers one.
pub(crate) fn wake_remote(id: u64) {
    let port = REMOTE.with(|r| r.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(port) = port.filter(|p| p.started.get()) {
        port.deliver_next();
    }
}

/// The other side of port `id`'s pipe closed: its pin may go.
pub(crate) fn peer_closed_remote(id: u64) {
    let port = REMOTE.with(|r| r.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(port) = port {
        port.update_pin();
    }
}

/// Makes `port` stand for `link` on this thread. False (and `link` closed)
/// when its page cannot receive tasks from other threads.
fn attach_remote(port: &Rc<PortInner>, link: Link) -> bool {
    let Some(poster) = port.page().remote_poster().filter(|_| !port.page().is_disposed()) else {
        link.close();
        return false;
    };
    let id = NEXT_REMOTE.fetch_add(1, Ordering::Relaxed);
    port.remote_id.set(id);
    REMOTE.with(|r| r.borrow_mut().insert(id, Rc::downgrade(port)));
    if link.set_owner(Some(Owner { poster, id })) {
        port.closed.set(true);
    }
    *port.remote.borrow_mut() = Some(link);
    true
}

/// Stops `port` standing for its pipe side (it moves or closes).
fn detach_remote(port: &PortInner) -> Option<Link> {
    let link = port.remote.borrow_mut().take()?;
    let id = port.remote_id.replace(0);
    let _ = REMOTE.try_with(|r| r.try_borrow_mut().map(|mut r| r.remove(&id)));
    Some(link)
}

impl PortInner {
    fn page(&self) -> &Rc<PageDom> {
        &self.target.page
    }

    fn enqueue(self: &Rc<Self>, payload: MessagePayload, activation: Option<(bool, bool)>) {
        if self.closed.get() {
            return;
        }
        self.queue.borrow_mut().push_back((payload, activation));
        if self.started.get() {
            self.schedule_one();
        }
        self.update_pin();
    }

    /// Keeps the wrapper (and so this `PortInner` and its listeners) alive
    /// exactly while the port can still deliver: started, open, and either
    /// entangled or holding undelivered messages (HTML keeps such ports
    /// alive). Re-evaluated on enqueue, start, delivery and close (including
    /// the peer's), so the pin is dropped once it is no longer needed. A
    /// queued but unstarted port is not pinned: its messages wait for
    /// `start()`, so if nothing can reach the port to start it, it may go.
    fn update_pin(&self) {
        let desired = self.started.get()
            && !self.closed.get()
            && (self.peer.borrow().upgrade().is_some()
                || !self.queue.borrow().is_empty()
                || self.remote.borrow().as_ref().is_some_and(|l| l.peer_open() || l.pending() > 0));
        if desired == self.pinned.get() {
            return;
        }
        let Some(realm) = self.realm.upgrade() else { return };
        let Ok(s) = realm.scope() else { return };
        if desired {
            if let Ok(Some(wrapper)) = target_object(&s, self.page(), self.target.key) {
                pin_target(&s, self.page(), self.target.key, wrapper);
                self.pinned.set(true);
            }
        } else {
            unpin_target(&s, self.page(), self.target.key);
            self.pinned.set(false);
        }
    }

    /// One task per queued message keeps FIFO order and task boundaries.
    fn schedule_one(self: &Rc<Self>) {
        let port = Rc::downgrade(self);
        self.page().post_task(Box::new(move || {
            if let Some(port) = port.upgrade() {
                port.deliver_next();
            }
        }));
    }

    fn deliver_next(&self) {
        if self.closed.get() || not_active(self.page()) {
            return;
        }
        let local = self.queue.borrow_mut().pop_front();
        let (local, activation) = match local {
            Some((MessagePayload::Local(data, ports), act)) => (Some((Some(data), ports)), act),
            Some((MessagePayload::Serialized(message), act)) => (self.read_wire(&message), act),
            Some((payload @ MessagePayload::ClusterDeferred { .. }, act)) => {
                let realm = self.realm.upgrade();
                let res = realm.as_ref().and_then(|r| r.scope().ok()).map(|s| match payload.read(&s) {
                    Ok((data, ports)) => (Some(data), ports),
                    Err(_) => (None, None),
                });
                (res, act)
            }
            None => (None, None),
        };
        let Some((data, ports)) = local.or_else(|| self.take_remote()) else { return };
        let Some(data) = data else {
            let ev = EventCore::trusted(self.page(), EventInterface::MessageEvent, "messageerror", false, false);
            fire(self.page(), self.target.key, &ev);
            self.update_pin();
            return;
        };
        let activation_val = activation.and_then(|(is_active, has_been_active)| {
            let realm = self.realm.upgrade()?;
            let s = realm.scope().ok()?;
            let v = crate::user_activation::snapshot(&s, is_active, has_been_active).ok()?;
            Some(Persistent::new(&s, v))
        });
        let ev = EventCore::trusted(self.page(), EventInterface::MessageEvent, "message", false, false);
        {
            let mut f = ev.fields.borrow_mut();
            f.message_data = Some(data);
            f.message_ports = ports;
            f.message_user_activation = activation_val;
            f.origin = String::new();
        }
        fire(self.page(), self.target.key, &ev);
        self.update_pin();
    }

    /// The next message of the pipe side this port stands for, deserialized
    /// into its realm: `(None, None)` for one that cannot be (`messageerror`).
    #[allow(clippy::type_complexity)]
    fn take_remote(&self) -> Option<(Option<Persistent>, Option<Persistent>)> {
        let link = self.remote.borrow().clone()?;
        let message = link.pop()?;
        self.read_wire(&message)
    }

    #[allow(clippy::type_complexity)]
    fn read_wire(&self, message: &crate::structured_clone::WireMessage) -> Option<(Option<Persistent>, Option<Persistent>)> {
        let realm = self.realm.upgrade()?;
        let s = realm.scope().ok()?;
        match crate::structured_clone::decode_with_ports(&s, message) {
            Ok((value, ports)) => {
                Some((Some(Persistent::new(&s, value)), ports.map(|p| Persistent::new(&s, p.value()))))
            }
            Err(JsError::Terminated) => None,
            Err(_) => Some((None, None)),
        }
    }

    fn start(self: &Rc<Self>) {
        if self.started.get() || self.closed.get() {
            return;
        }
        self.started.set(true);
        self.update_pin();
        let queued = self.queue.borrow().len() + self.remote.borrow().as_ref().map_or(0, Link::pending);
        for _ in 0..queued {
            self.schedule_one();
        }
    }

    fn close(&self) {
        self.detached.set(true);
        if self.closed.replace(true) {
            return;
        }
        let queue = std::mem::take(&mut *self.queue.borrow_mut());
        drop(queue);
        if let Some(link) = detach_remote(self) {
            link.close();
        }
        self.update_pin();
        if let Some(peer) = self.peer.take().upgrade() {
            peer.peer.replace(Weak::new());
            // The peer keeps its pin only while it still has undelivered
            // messages (a sender's close does not drop queued messages).
            peer.update_pin();
        }
    }
}

impl Drop for PortInner {
    /// When a port's native state goes away (its wrapper was collected), its
    /// surviving peer can no longer be posted to. The drop only records the
    /// peer (pure Rust, no JS, independent of page hooks); `PageDom::after_task`
    /// reconciles its pin at the next safe point, so a started, drained
    /// receiver whose sender became unreachable is released instead of being
    /// retained until page disposal. Queued messages keep it pinned until
    /// delivered.
    fn drop(&mut self) {
        // No port stands for this pipe side any more.
        if let Some(link) = detach_remote(self) {
            link.close();
        }
        let Some(peer) = self.peer.get_mut().upgrade() else { return };
        let page = peer.page().clone();
        if !page.is_disposed() {
            page.pending_port_reconcile.borrow_mut().push(Rc::downgrade(&peer));
        }
    }
}

/// Safe-point step (`PageDom::after_task`): re-evaluates the pins of ports
/// whose peer was collected since the last checkpoint.
pub(crate) fn reconcile_ports(page: &PageDom) {
    let pending = std::mem::take(&mut *page.pending_port_reconcile.borrow_mut());
    for port in pending.iter().filter_map(Weak::upgrade) {
        port.update_pin();
    }
}

/// `PageDom::dispose`: the document's ports that stand for pipe sides
/// close them, so their partners on other threads let go. No JS runs.
pub(crate) fn dispose(page: &PageDom) {
    let ports: Vec<Rc<PortInner>> = REMOTE.with(|r| {
        let r = r.borrow();
        if r.is_empty() {
            return Vec::new();
        }
        r.values().filter_map(Weak::upgrade).filter(|p| std::ptr::eq(Rc::as_ptr(p.page()), page)).collect()
    });
    for port in ports {
        port.closed.set(true);
        if let Some(link) = detach_remote(&port) {
            link.close();
        }
    }
    // The pipes the page made: their travelling sides that only each other's
    // undelivered messages hold close (a side on its way to another thread
    // keeps its messages).
    let made: Vec<WeakPipe> = MADE.with(|m| {
        let mut m = m.borrow_mut();
        if m.is_empty() {
            return Vec::new();
        }
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *m).into_iter().partition(|(id, _)| *id == page.id());
        *m = rest;
        mine.into_iter().map(|(_, pipe)| pipe).collect()
    });
    if !made.is_empty() {
        crate::port_link::close_orphans(&made);
    }
}

pub struct PortData(Rc<PortInner>);

pub struct MessagePort;
impl JsClass for MessagePort {
    const NAME: &'static str = "MessagePort";
    type Data = PortData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &PortData| &d.0.target);
        def.method("postMessage", 1, |s, d, a| {
            a.require(1, "MessagePort.postMessage")?;
            let options = crate::structured_clone::transfer_options(s, a.opt(1))?;
            let include_activation = a
                .opt(1)
                .and_then(|v| v.as_object())
                .and_then(|o| o.get_atom("includeUserActivation").ok())
                .is_some_and(|v| v.to_bool());
            let activation = include_activation.then(|| {
                let p = d.0.page();
                (p.has_transient_activation(), p.has_dom_sticky_activation())
            });
            if lists_port(s, options, &d.0)? {
                return Err(JsError::dom("DataCloneError", "A port cannot be transferred through itself."));
            }
            let remote = d.0.remote.borrow().clone();
            if let Some(link) = remote {
                // The receiving port is on another thread: serialize here,
                // deserialize there when it is delivered. A full inbox throws
                // before anything in the transfer list is consumed.
                if !link.has_room() {
                    return Err(JsError::dom("DataCloneError", "The port's message queue is full"));
                }
                let message = crate::structured_clone::encode_message(s, a.get(0), options)?;
                // Closed or transferred away while the message was cloned, or
                // posting the entangled port through this one: dropped.
                if d.0.closed.get() || message.carries_peer_of(&link) {
                    return Ok(s.undefined());
                }
                link.send(message);
                return Ok(s.undefined());
            }
            // Clone even when the message will be dropped, as in the spec
            // (errors are reported regardless of entanglement), into the
            // realm of the port that receives it.
            let peer = if d.0.closed.get() { None } else { d.0.peer.borrow().upgrade() };
            // Posting the entangled port through this one loses the channel:
            // the transfer happens, the message is not delivered.
            let doomed = match &peer {
                Some(p) => lists_port(s, options, p)?,
                None => false,
            };
            // HTML "message port post message steps": the message is serialized in the sender's realm either way
            // (errors are reported); a receiver whose document is not fully active (its frame navigated away or was
            // removed) gets nothing, and its realm is not asked to deserialize it: no event, no exception.
            let receiver = peer.as_ref().filter(|p| !not_active(p.page())).and_then(|p| p.realm.upgrade());
            match receiver.as_ref().map(|r| r.scope()).transpose()? {
                Some(rs) => {
                    let payload = crate::structured_clone::clone_into(s, &rs, a.get(0), options)?;
                    if let Some(peer) = peer.filter(|_| !doomed) {
                        peer.enqueue(payload, activation);
                    }
                }
                None => {
                    // A sender realm that can no longer clone (its document went away, or this is a lingering
                    // realm of a navigated frame) has nothing to serialize, and nothing observable follows.
                    if crate::structured_clone::realm_clone(s).is_ok() {
                        crate::structured_clone::clone_value(s, a.get(0), options)?;
                    }
                }
            }
            Ok(s.undefined())
        });
        def.method("start", 0, |s, d, _a| {
            d.0.start();
            Ok(s.undefined())
        });
        def.method("close", 0, |s, d, _a| {
            d.0.close();
            Ok(s.undefined())
        });
        def.accessor(
            "onmessage",
            |s, d| crate::target::event_handler(s, &d.0.target, "message"),
            |s, d, value| {
                crate::target::set_event_handler(s, &d.0.target, "message", value)?;
                // Setting onmessage implicitly starts the port (HTML §9.4.4).
                if value.as_object().is_some() {
                    d.0.start();
                }
                Ok(())
            },
        );
        def.accessor(
            "onmessageerror",
            |s, d| crate::target::event_handler(s, &d.0.target, "messageerror"),
            |s, d, value| crate::target::set_event_handler(s, &d.0.target, "messageerror", value),
        );
    }
}

fn new_port<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<(Object<'s>, Rc<PortInner>)> {
    let target = EventTargetData::new(page);
    let TargetKey::Other(k) = target.key else { unreachable!() };
    let key = page.other_identity(k);
    let inner = Rc::new(PortInner {
        target,
        realm: s.realm().downgrade(),
        peer: RefCell::new(Weak::new()),
        queue: RefCell::new(VecDeque::new()),
        started: Cell::new(false),
        closed: Cell::new(false),
        detached: Cell::new(false),
        pinned: Cell::new(false),
        remote: RefCell::new(None),
        remote_id: Cell::new(0),
    });
    Ok((s.wrap::<MessagePort>(PortData(inner.clone()), Some(key))?, inner))
}

/// Whether the transfer list of `options` (an array) holds `port`.
fn lists_port(s: &Scope<'_>, options: pyro_js::Value<'_>, port: &Rc<PortInner>) -> JsResult<bool> {
    let Some(list) = options.as_object().map(|o| o.get_atom("transfer")).transpose()?.and_then(|l| l.as_object())
    else {
        return Ok(false);
    };
    if !list.value().is_array() {
        return Ok(false);
    }
    let count = list.get_atom("length")?.to_number()? as u32;
    for i in 0..count {
        if s.unwrap::<MessagePort>(list.get_index(i)?).is_some_and(|p| Rc::ptr_eq(&p.0, port)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Structured clone's transfer step 1 for `value`: a new, unentangled port
/// in `s`'s realm when `value` is a MessagePort (DataCloneError if it was
/// transferred already), `None` when it is not transferable. Nothing changes
/// until [`complete_transfer`], so a clone that fails leaves the port as is.
pub(crate) fn prepare_transfer<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<Option<pyro_js::Value<'s>>> {
    let Some(port) = s.unwrap::<MessagePort>(value) else { return Ok(None) };
    if port.0.detached.get() {
        return Err(JsError::dom("DataCloneError", "A MessagePort could not be cloned because it was detached."));
    }
    let page = page_of(s)?;
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    Ok(Some(fresh_port(s)?))
}

/// A new, unentangled port in `s`'s realm, for [`complete_transfer`] to fill.
pub(crate) fn fresh_port<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Value<'s>> {
    let page = page_of(s)?;
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    Ok(new_port(s, &page)?.0.value())
}

/// Moves port `from` into `to` (made by [`prepare_transfer`] in `s`'s
/// realm): `to` takes over the entanglement and the undelivered messages
/// (cloned into `s`'s realm when it is another one), and `from` is detached.
pub(crate) fn complete_transfer(s: &Scope<'_>, from: pyro_js::Value<'_>, to: pyro_js::Value<'_>) -> JsResult<()> {
    let (Some(from), Some(to)) = (s.unwrap::<MessagePort>(from), s.unwrap::<MessagePort>(to)) else {
        return Err(JsError::dom("DataCloneError", "Invalid MessagePort transfer"));
    };
    let (from, to) = (from.0.clone(), to.0.clone());
    if from.detached.replace(true) {
        return Err(JsError::dom("DataCloneError", "A MessagePort could not be cloned because it was detached."));
    }
    let same_realm = from.realm.upgrade().is_some_and(|r| r.id() == s.realm_id());
    let queued: Vec<_> = from.queue.borrow_mut().drain(..).collect();
    {
        let mut queue = to.queue.borrow_mut();
        for (message, activation) in queued {
            match message {
                MessagePayload::Local(data, ports) if !same_realm => {
                    if let Ok(copy) = crate::structured_clone::clone_value(s, s.rehome(data.get(s)), s.undefined()) {
                        queue.push_back((MessagePayload::Local(Persistent::new(s, copy), ports), activation));
                    }
                }
                other => queue.push_back((other, activation)),
            }
        }
    }
    // A closed port moves closed: nothing reaches it any more.
    to.closed.set(from.closed.replace(true));
    if let Some(peer) = from.peer.take().upgrade() {
        peer.peer.replace(Rc::downgrade(&to));
        to.peer.replace(Rc::downgrade(&peer));
    }
    // A pipe side moves to the new port (whose page may be another one).
    if let Some(link) = detach_remote(&from) {
        attach_remote(&to, link);
    }
    from.update_pin();
    to.update_pin();
    Ok(())
}

/// The transfer-list step of the cross-thread format for `value`: whether
/// it is a MessagePort that can be transferred (DataCloneError when it was
/// already). Its page must be able to take tasks from other threads.
pub(crate) fn is_transferable_port(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<bool> {
    let Some(port) = s.unwrap::<MessagePort>(value) else { return Ok(false) };
    if port.0.detached.get() {
        return Err(JsError::dom("DataCloneError", "A MessagePort could not be cloned because it was detached."));
    }
    if port.0.page().remote_poster().is_none() {
        return Err(JsError::dom("DataCloneError", "This MessagePort cannot be transferred to another thread."));
    }
    Ok(true)
}

thread_local! {
    /// Nesting of [`export_port`]: a port's undelivered messages may hold
    /// ports with undelivered messages of their own.
    static EXPORT_DEPTH: Cell<u32> = const { Cell::new(0) };
}
/// Past this nesting, the undelivered messages of an exported port are
/// dropped rather than serialized (bounds the native stack on hostile graphs).
const MAX_EXPORT_DEPTH: u32 = 16;

/// Detaches `value` (a MessagePort [`is_transferable_port`] accepted) for a
/// message to another thread. The pipe side it stands for travels with the
/// message, its undelivered messages first in its inbox; a port that had no
/// pipe yet gets a new one, whose other side its entangled port takes over.
pub(crate) fn export_port(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<TransitEnd> {
    let Some(port) = s.unwrap::<MessagePort>(value) else {
        return Err(JsError::dom("DataCloneError", "Invalid MessagePort transfer"));
    };
    let port = port.0.clone();
    if port.detached.replace(true) {
        return Err(JsError::dom("DataCloneError", "A MessagePort could not be cloned because it was detached."));
    }
    let was_closed = port.closed.replace(true);
    let messages = serialize_queue(&port);
    let link = match detach_remote(&port) {
        Some(link) => link,
        None => {
            let (mine, theirs) = Link::pair();
            let page = port.page().id();
            MADE.with(|m| {
                let mut m = m.borrow_mut();
                // Pruned as it grows, so it stays proportional to live pipes.
                if m.len() >= 64 && m.len().is_power_of_two() {
                    m.retain(|(_, pipe)| !pipe.is_gone());
                }
                m.push((page, mine.downgrade()));
            });
            match port.peer.take().upgrade() {
                Some(peer) => {
                    peer.peer.replace(Weak::new());
                    attach_remote(&peer, theirs);
                    peer.update_pin();
                }
                None => theirs.close(),
            }
            mine
        }
    };
    link.requeue_front(messages);
    if was_closed {
        link.close();
    }
    port.update_pin();
    Ok(TransitEnd::new(link))
}

/// A leaving port's undelivered messages, serialized in its realm (the
/// ports they carry are transferred along).
fn serialize_queue(port: &PortInner) -> Vec<crate::structured_clone::WireMessage> {
    let queued: Vec<_> = port.queue.borrow_mut().drain(..).collect();
    if queued.is_empty() {
        return Vec::new();
    }
    let depth = EXPORT_DEPTH.with(|d| d.replace(d.get() + 1));
    let mut out = Vec::with_capacity(queued.len());
    if depth < MAX_EXPORT_DEPTH {
        let realm = port.realm.upgrade();
        if let Some(s) = realm.as_ref().and_then(|r| r.scope().ok()) {
            for (payload, _activation) in queued {
                let (data, ports) = match payload {
                    MessagePayload::Serialized(message) => {
                        out.push(message);
                        continue;
                    }
                    MessagePayload::Local(data, ports) => (data, ports),
                    MessagePayload::ClusterDeferred { sender, value, ports, .. } => {
                        let realm = sender.upgrade();
                        if let Some(ss) = realm.as_ref().and_then(|r| r.scope().ok()) {
                            let options = match ports {
                                Some(ports) => {
                                    let o = ss.object();
                                    if o.set_atom("transfer", ports.get(&ss)).is_err() {
                                        continue;
                                    }
                                    o.value()
                                }
                                None => ss.undefined(),
                            };
                            if let Ok(message) = crate::structured_clone::encode_message(&ss, value.get(&ss), options) {
                                out.push(message);
                            }
                        }
                        continue;
                    }
                };
                let options = match ports {
                    Some(ports) => {
                        let o = s.object();
                        if o.set_atom("transfer", ports.get(&s)).is_err() {
                            continue;
                        }
                        o.value()
                    }
                    None => s.undefined(),
                };
                if let Ok(message) = crate::structured_clone::encode_message(&s, data.get(&s), options) {
                    out.push(message);
                }
            }
        }
    }
    EXPORT_DEPTH.with(|d| d.set(depth));
    out
}

/// The new port, in `s`'s realm, of a MessagePort that a message from
/// another thread transfers: it stands for the side the message carried.
pub(crate) fn import_port<'s>(s: &Scope<'s>, transit: &TransitEnd) -> JsResult<(pyro_js::Value<'s>, Rc<PortInner>)> {
    let link = transit.claim().ok_or_else(|| JsError::dom("DataCloneError", "The message was already received"))?;
    let made = page_of(s).and_then(|page| {
        if page.is_disposed() {
            return Err(JsError::ContextDestroyed);
        }
        new_port(s, &page)
    });
    let (object, inner) = match made {
        Ok(made) => made,
        Err(e) => {
            link.close();
            return Err(e);
        }
    };
    if link.is_closed() {
        inner.closed.set(true);
    } else if !attach_remote(&inner, link) {
        return Err(JsError::dom("DataCloneError", "This realm cannot receive a MessagePort from another thread."));
    }
    Ok((object.value(), inner))
}

/// Fires `message` at `target` (a worker, a worker global, a window, a
/// service worker container or global), its `ports` the MessagePorts it
/// transferred, or `messageerror` if it cannot be deserialized into `s`'s
/// realm. Nothing fires once the realm is terminating.
/// Decodes `message` in `s` and dispatches a `message` (or `messageerror`)
/// event with optional `source` window (`None`: null) and `UserActivation`
/// snapshot (`(is_active, has_been_active)`).
pub(crate) fn fire_wire_message_with_activation(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    target: TargetKey,
    message: &crate::structured_clone::WireMessage,
    origin: Option<String>,
    source: Option<crate::event::MessageSource>,
    user_activation: Option<(bool, bool)>,
) {
    let (ty, payload) = match crate::structured_clone::decode_with_ports(s, message) {
        Ok(payload) => ("message", Some(payload)),
        Err(JsError::Terminated) => return,
        Err(_) => ("messageerror", None),
    };
    let ev = EventCore::trusted(page, EventInterface::MessageEvent, ty, false, false);
    {
        let mut f = ev.fields.borrow_mut();
        if let Some((value, ports)) = payload {
            f.message_data = Some(Persistent::new(s, value));
            f.message_ports = ports.map(|p| Persistent::new(s, p.value()));
        }
        if let Some(origin) = origin {
            f.set_sender_origin(origin);
        }
        f.message_source_window = source;
        if let Some((is_active, has_been_active)) = user_activation {
            if let Ok(ua) = crate::user_activation::snapshot(s, is_active, has_been_active) {
                f.message_user_activation = Some(Persistent::new(s, ua));
            }
        }
    }
    fire(page, target, &ev);
}

/// Closes a port [`import_port`] made that will never be reachable.
pub(crate) fn close_inner(port: &PortInner) {
    port.close();
}

/// The channel references its ports only through traced hidden properties
/// on its wrapper (as URL/URLSearchParams), so a listener or expando that
/// references the channel cannot form a GC-invisible cycle.
pub struct ChannelData {
    realm: WeakRealm,
    identity: pyro_js::IdentityKey,
}

fn channel_port<'s>(s: &Scope<'s>, c: &ChannelData, name: &'static str) -> JsResult<pyro_js::Value<'s>> {
    let realm = c.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let object = owner.lookup_identity(c.identity).ok_or(JsError::ContextDestroyed)?;
    let value = owner.get_hidden(object, name)?.ok_or(JsError::ContextDestroyed)?;
    // SAFETY: both realms share the VM; the receiver's traced property roots
    // the port wrapper throughout this getter.
    Ok(unsafe { pyro_js::Value::from_raw(s.ctx(), value.as_raw()) })
}

pub struct MessageChannel;
impl JsClass for MessageChannel {
    const NAME: &'static str = "MessageChannel";
    type Data = ChannelData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, _a| {
            let page = page_of(s)?;
            if page.is_disposed() {
                return Err(JsError::ContextDestroyed);
            }
            let (o1, p1) = new_port(s, &page)?;
            let (o2, p2) = new_port(s, &page)?;
            p1.peer.replace(Rc::downgrade(&p2));
            p2.peer.replace(Rc::downgrade(&p1));
            let identity = page.event_identity(page.next_event_id());
            let data = ChannelData { realm: s.realm().downgrade(), identity };
            let object = s.wrap_new::<MessageChannel>(data, nt, Some(identity))?;
            s.set_hidden(object, "port1", o1.value())?;
            s.set_hidden(object, "port2", o2.value())?;
            Ok(object)
        });
        def.getter("port1", |s, c| channel_port(s, c, "port1"));
        def.getter("port2", |s, c| channel_port(s, c, "port2"));
    }
}

// ---------------------------------------------------------------------------
// BroadcastChannel
//
// A channel reaches every other open channel with the same name whose
// document has the same origin in the same browser context, in every page
// of this browser thread. `postMessage` serializes the message once in the
// sender's realm (`structured_clone::encode_message`, so non-cloneable
// values throw DataCloneError and nothing is transferred) and each receiver
// deserializes it in its own realm, in a task on its own page, as a trusted
// `MessageEvent` (`origin` the sender's, no `source`, no `ports`); a message
// that cannot be deserialized there fires `messageerror`. Channels of the
// sender's own document receive it too, the sending channel does not.
//
// Lifetime: an open channel is pinned so listeners added without keeping a
// JS reference keep running (HTML keeps a channel with an event listener
// alive); `close()` releases the pin, and every pin goes with the page. The
// registry holds channels weakly and is pruned as it is used.
//
// Gaps (explicit): service workers have no BroadcastChannel peers (their
// scope has no poster back to its loop); the "browser context" is the page's
// `ContextServices` (what pages of a CDP browser context share), so documents
// without an embedder each form their own.
//
// Across threads (a dedicated or shared worker and its pages): every open
// channel is an `Endpoint` in the process-wide `BUS`. A receiver on another
// thread is reached through its page's `RemotePoster`: the task finds the
// channel by endpoint id in that thread's `CHANNELS` and delivers there. Only
// channels of the same name, origin, browser context and storage key
// (top-level site, nonce, cross-site-ancestor bit) match, and a channel of a detached document neither sends
// nor receives (HTML: "if the document is not fully active, return").

thread_local! {
    static CHANNELS: RefCell<Vec<Weak<ChannelInner>>> = const { RefCell::new(Vec::new()) };
}

/// HTML "post a message" (BroadcastChannel, MessagePort): a document that is not fully active (replaced, or its iframe was
/// removed: `is_detached` alone is only set when the removed frame is drained, after the script that removed it) neither
/// sends nor receives.
fn not_active(page: &PageDom) -> bool {
    page.is_disposed() || !page.is_fully_active()
}

/// [`not_active`], or a worker whose closing flag is set (`close()` ran in it): a BroadcastChannel of either neither
/// sends nor receives. MessagePorts are left to `not_active`: the closing flag also ends a service worker's run, and
/// the service worker pages talk to such workers through ports (extendable-event-waituntil lost subtests in 2 of 9
/// runs when ports honoured it).
fn channel_inactive(page: &PageDom) -> bool {
    not_active(page) || page.worker_closing()
}

/// What other threads know of an open channel.
struct Endpoint {
    id: u64,
    thread: std::thread::ThreadId,
    name: String,
    /// The document's tuple origin, or a per-document key for an opaque one.
    origin: String,
    /// Identity of the browser context (its Web Locks service, shared with workers).
    context: usize,
    /// The cookie/storage partition: the top-level site of the document.
    partition: Option<String>,
    /// The document sits below a cross-site ancestor (the third bit of its storage key, as for Web Locks).
    cross_site_ancestor: bool,
    closed: std::sync::atomic::AtomicBool,
    /// Runs a closure on the owning thread (`None`: only that thread's own channels reach it).
    poster: Option<crate::page::RemotePoster>,
    bfcache_gate: std::sync::Arc<crate::page::BfCacheGate>,
}

impl Endpoint {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn matches(&self, other: &Endpoint) -> bool {
        self.context == other.context
            && self.origin == other.origin
            && self.name == other.name
            && self.partition == other.partition
            && self.cross_site_ancestor == other.cross_site_ancestor
    }
}

static BUS: std::sync::Mutex<Vec<std::sync::Arc<Endpoint>>> = std::sync::Mutex::new(Vec::new());
static NEXT_ENDPOINT: AtomicU64 = AtomicU64::new(1);

fn bus() -> std::sync::MutexGuard<'static, Vec<std::sync::Arc<Endpoint>>> {
    BUS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct ChannelInner {
    target: EventTargetData,
    realm: WeakRealm,
    name: String,
    endpoint: std::sync::Arc<Endpoint>,
    /// What `MessageEvent.origin` reads at the receivers: the serialized origin ("null" if opaque).
    event_origin: String,
    closed: Cell<bool>,
}

impl Drop for ChannelInner {
    fn drop(&mut self) {
        self.endpoint.closed.store(true, Ordering::Release);
    }
}

struct ClusterPayload {
    sender: WeakRealm,
    cluster: crate::page::AgentCluster,
    snapshot: Persistent,
}

impl ChannelInner {
    fn page(&self) -> &Rc<PageDom> {
        &self.target.page
    }

    /// Delivers `message` (already queued as a task on this page).
    fn deliver(&self, message: &crate::structured_clone::WireMessage, shared: Option<&ClusterPayload>, origin: &str) {
        if self.closed.get() || channel_inactive(self.page()) {
            return;
        }
        let Some(realm) = self.realm.upgrade() else { return };
        let Ok(scope) = realm.scope() else { return };
        let (ty, data) = if crate::structured_clone::has_shared_memory_denied(message) {
            if let Some(payload) = shared.filter(|p| p.cluster == self.page().agent_cluster() && self.page().is_cross_origin_isolated()) {
                match payload.sender.upgrade().ok_or(JsError::ContextDestroyed).and_then(|sr| {
                    crate::structured_clone::deliver_cluster_message(&sr, &scope, &payload.snapshot)
                }) {
                    Ok(v) => ("message", Some(v)),
                    Err(_) => ("messageerror", None),
                }
            } else {
                ("messageerror", None)
            }
        } else {
            match crate::structured_clone::decode_message(&scope, message) {
                Ok(value) => ("message", Some(Persistent::new(&scope, value))),
                Err(_) => ("messageerror", None),
            }
        };
        let ev = EventCore::trusted(self.page(), EventInterface::MessageEvent, ty, false, false);
        {
            let mut f = ev.fields.borrow_mut();
            f.message_data = data;
            f.set_sender_origin(origin.to_owned());
        }
        fire(self.page(), self.target.key, &ev);
    }

    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.endpoint.closed.store(true, Ordering::Release);
        bus().retain(|e| !e.is_closed());
        if let Some(realm) = self.realm.upgrade() {
            if let Ok(s) = realm.scope() {
                unpin_target(&s, self.page(), self.target.key);
            }
        }
        CHANNELS.with(|c| c.borrow_mut().retain(|w| w.upgrade().is_some_and(|c| !c.closed.get())));
    }
}

/// The open channel of this thread with endpoint `id`.
fn local_channel(id: u64) -> Option<Rc<ChannelInner>> {
    CHANNELS.with(|c| c.borrow().iter().filter_map(Weak::upgrade).find(|c| c.endpoint.id == id && !c.closed.get()))
}

pub struct BroadcastData(Rc<ChannelInner>);

/// Opens a channel of `page`'s storage key: `new BroadcastChannel(name)` (`new_target`), or a
/// `StorageAccessHandle`'s `BroadcastChannel(name)` (`unpartitioned`: the channels of the document's
/// origin in its first-party storage key, which the same origin's top-level documents use).
pub(crate) fn open_channel<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    name: String,
    new_target: Option<Object<'s>>,
    unpartitioned: bool,
) -> JsResult<Object<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    // An opaque origin by identity (`PageDom::origin_key`): an about:blank document that inherited
    // it from its creator shares it, and talks with it.
    let tuple = crate::storage::tuple_origin(s, page);
    let event_origin = tuple.clone().unwrap_or_else(|| "null".to_owned());
    let origin = tuple.unwrap_or_else(|| page.origin_key());
    let target = EventTargetData::new(page);
    let TargetKey::Other(k) = target.key else { unreachable!() };
    let key = page.other_identity(k);
    let endpoint = std::sync::Arc::new(Endpoint {
        id: NEXT_ENDPOINT.fetch_add(1, Ordering::Relaxed),
        thread: std::thread::current().id(),
        name: name.clone(),
        origin,
        context: page.context_services().web_locks.identity(),
        partition: if unpartitioned { crate::storage_access::first_party_partition(page) } else { page.storage_top_site() },
        cross_site_ancestor: !unpartitioned && page.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite,
        closed: std::sync::atomic::AtomicBool::new(false),
        poster: page.remote_poster(),
        bfcache_gate: page.bfcache_gate().clone(),
    });
    let inner = Rc::new(ChannelInner {
        target,
        realm: s.realm().downgrade(),
        name,
        endpoint: endpoint.clone(),
        event_origin,
        closed: Cell::new(false),
    });
    let object = match new_target {
        Some(nt) => s.wrap_new::<BroadcastChannel>(BroadcastData(inner.clone()), nt, Some(key))?,
        None => s.wrap::<BroadcastChannel>(BroadcastData(inner.clone()), Some(key))?,
    };
    pin_target(s, page, inner.target.key, object);
    CHANNELS.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|w| w.upgrade().is_some_and(|c| !c.closed.get()));
        c.push(Rc::downgrade(&inner));
    });
    {
        let mut bus = bus();
        bus.retain(|e| !e.is_closed());
        bus.push(endpoint);
    }
    Ok(object)
}

pub struct BroadcastChannel;
impl JsClass for BroadcastChannel {
    const NAME: &'static str = "BroadcastChannel";
    type Data = BroadcastData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &BroadcastData| &d.0.target);
        def.constructor(1, |s, nt, a| {
            a.require(1, "BroadcastChannel")?;
            let name = crate::util::dom_string(a.get(0))?;
            let page = page_of(s)?;
            open_channel(s, &page, name, Some(nt), false)
        });
        def.getter("name", |s, d| Ok(s.string(&d.0.name)));
        def.method("postMessage", 1, |s, d, a| {
            a.require(1, "BroadcastChannel.postMessage")?;
            if d.0.closed.get() {
                return Err(JsError::dom("InvalidStateError", "Channel is closed"));
            }
            if d.0.page().is_disposed() {
                return Err(JsError::ContextDestroyed);
            }
            let message = std::sync::Arc::new(std::sync::Mutex::new(crate::structured_clone::encode_message(
                s,
                a.get(0),
                s.undefined(),
            )?));
            let shared = if crate::structured_clone::has_shared_memory_denied(
                &message.lock().unwrap_or_else(|e| e.into_inner()),
            ) {
                Some(Rc::new(ClusterPayload {
                    sender: s.realm().downgrade(),
                    cluster: d.0.page().agent_cluster(),
                    snapshot: crate::structured_clone::snapshot_for_cluster_channel(s, a.get(0))?,
                }))
            } else {
                None
            };
            // A detached document's channel sends nothing (its message is still serialized: errors
            // are reported regardless).
            if channel_inactive(d.0.page()) {
                return Ok(s.undefined());
            }
            let origin = d.0.event_origin.clone();
            let here = std::thread::current().id();
            let peers: Vec<std::sync::Arc<Endpoint>> = bus()
                .iter()
                .filter(|e| !e.is_closed() && e.id != d.0.endpoint.id && e.matches(&d.0.endpoint))
                .cloned()
                .collect();
            // HTML "delay while prerendering": a prerendering document's message reaches the other
            // channels once it is activated (nothing may observe the hidden page before then).
            let deliver: Box<dyn FnOnce()> = Box::new(move || {
            for peer in peers {
                if peer.bfcache_gate.evict_if_bfcached("broadcastchannel-message") {
                    continue;
                }
                let (message, origin) = (message.clone(), origin.clone());
                if peer.thread == here {
                    let Some(receiver) = local_channel(peer.id) else { continue };
                    if channel_inactive(receiver.page()) {
                        continue;
                    }
                    let weak = Rc::downgrade(&receiver);
                    let shared = shared.clone();
                    receiver.page().post_task(Box::new(move || {
                        if let Some(receiver) = weak.upgrade() {
                            let message = message.lock().unwrap_or_else(|e| e.into_inner());
                            receiver.deliver(&message, shared.as_deref(), &origin);
                        }
                    }));
                } else if let Some(poster) = &peer.poster {
                    let id = peer.id;
                    poster(Box::new(move || {
                        if let Some(receiver) = local_channel(id) {
                            let message = message.lock().unwrap_or_else(|e| e.into_inner());
                            receiver.deliver(&message, None, &origin);
                        }
                    }));
                }
            }
            });
            if let Some(now) = d.0.page().when_activated(deliver) {
                now();
            }
            Ok(s.undefined())
        });
        def.method("close", 0, |s, d, _a| {
            d.0.close();
            Ok(s.undefined())
        });
        def.accessor(
            "onmessage",
            |s, d| crate::target::event_handler(s, &d.0.target, "message"),
            |s, d, value| crate::target::set_event_handler(s, &d.0.target, "message", value),
        );
        def.accessor(
            "onmessageerror",
            |s, d| crate::target::event_handler(s, &d.0.target, "messageerror"),
            |s, d, value| crate::target::set_event_handler(s, &d.0.target, "messageerror", value),
        );
    }
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<MessagePort>();
    engine.register::<MessageChannel>();
    engine.register::<BroadcastChannel>();
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    REMOTE.with(|r| r.borrow_mut().retain(|_, port| port.strong_count() > 0));
    if REMOTE.with(|r| !r.borrow().is_empty()) {
        return Some("message_channel::REMOTE");
    }
    MADE.with(|m| m.borrow_mut().retain(|(_, pipe)| pipe.is_live()));
    if MADE.with(|m| !m.borrow().is_empty()) {
        return Some("message_channel::MADE");
    }
    if EXPORT_DEPTH.get() != 0 {
        return Some("message_channel::EXPORT_DEPTH");
    }
    CHANNELS.with(|c| c.borrow_mut().retain(|channel| channel.strong_count() > 0));
    CHANNELS.with(|c| !c.borrow().is_empty()).then_some("message_channel::CHANNELS")
}
