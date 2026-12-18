//! `window.postMessage` (HTML "window post message steps"): argument
//! handling, the structured clone into the target window's realm and the
//! `message` task. The embedder resolves which window is the target and
//! which (the incumbent) is the source; every realm of a browser thread is
//! in one VM, so the message is cloned straight into the target's realm.
//!
//! Cost when unused: none. A primitive message without a transfer list is
//! not cloned (it is the same value in every realm), so `postMessage` used
//! as a macrotask scheduler (`setImmediate` polyfills) stays one task.
use std::rc::Rc;

use pyro_js::{Args, JsError, JsResult, Persistent, Realm, Scope, Value};

use crate::event::{EventCore, EventInterface, MessageSource};
use crate::page::PageDom;

/// The parsed `targetOrigin`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetOrigin {
    /// `"*"`: any document.
    Any,
    /// An origin, by key (`PageDom::origin_key`: a tuple origin's serialization, or an opaque
    /// origin's identity for "/" from an opaque document); only a document of that origin receives it.
    Origin(String),
    /// An absolute URL with an opaque origin: no document matches it.
    Opaque,
}

impl TargetOrigin {
    /// Whether a document of origin key `origin` (`PageDom::origin_key`) may receive the message.
    pub fn allows(&self, origin: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Origin(o) => o == origin,
            Self::Opaque => false,
        }
    }
}

/// Parsed arguments of `Window.postMessage`.
pub struct PostMessageCall<'s> {
    pub message: Value<'s>,
    pub target_origin: TargetOrigin,
    pub options: Value<'s>,
    pub delegate: Option<String>,
    pub activation: Option<(bool, bool)>,
}

fn incumbent_page(s: &Scope<'_>) -> Option<Rc<PageDom>> {
    pyro_js::entry_realm()
        .and_then(|r| r.scope().ok().and_then(|sc| crate::target::page_of(&sc).ok()))
        .or_else(|| crate::target::page_of(s).ok())
}

/// Consumes the sender's transient user activation when initiating capability delegation.
pub fn consume_delegated_activation(s: &Scope<'_>, delegate: Option<&str>) {
    if delegate.is_some() {
        if let Some(sender) = incumbent_page(s) {
            sender.consume_transient_activation();
        }
    }
}

/// `postMessage(message, targetOrigin, transfer)` or
/// `postMessage(message, {targetOrigin, transfer, delegate})`: the target origin
/// (`"/"` is `incumbent`, the source's serialized origin) and the options
/// for the structured clone. SyntaxError for a target origin that is not
/// `"*"`, `"/"` or an absolute URL.
pub fn post_message_args<'s>(
    s: &Scope<'s>,
    a: &Args<'s>,
    incumbent: &str,
) -> JsResult<PostMessageCall<'s>> {
    a.require(1, "Window.postMessage")?;
    // WebIDL overload resolution: three arguments are (message, targetOrigin,
    // transfer); otherwise an object (an array too) or a nullish second
    // argument is the options dictionary, anything else the target origin.
    let second = a.get(1);
    let mut delegate = None;
    let mut activation = None;
    let (text, options) = if a.len() >= 3 {
        let transfer = a.get(2);
        let options = if transfer.is_undefined() {
            s.undefined()
        } else {
            let o = s.object();
            o.set_atom("transfer", transfer)?;
            o.value()
        };
        (crate::util::dom_string(second)?, options)
    } else if second.is_nullish() {
        ("/".to_owned(), s.undefined())
    } else if let Some(o) = second.as_object() {
        let t = o.get_atom("targetOrigin")?;
        let d = o.get_atom("delegate")?;
        let target_text = if t.is_undefined() { "/".to_owned() } else { crate::util::dom_string(t)? };
        if o.get_atom("includeUserActivation")?.to_bool() {
            activation = Some(
                incumbent_page(s)
                    .map_or((false, false), |p| (p.has_transient_activation(), p.has_dom_sticky_activation())),
            );
        }
        if !d.is_undefined() {
            let cap = crate::util::dom_string(d)?;
            if !matches!(cap.as_str(), "fullscreen" | "payment" | "display-capture") {
                return Err(JsError::dom(
                    "NotSupportedError",
                    format!("Capability '{cap}' is not supported for delegation."),
                ));
            }
            if target_text == "*" {
                return Err(JsError::dom(
                    "NotAllowedError",
                    "Capability delegation is not allowed when targetOrigin is '*'.",
                ));
            }
            let active = incumbent_page(s).is_some_and(|p| p.has_transient_activation());
            if !active {
                return Err(JsError::dom(
                    "NotAllowedError",
                    "Capability delegation requires transient user activation.",
                ));
            }
            delegate = Some(cap);
        }
        (target_text, second)
    } else {
        (crate::util::dom_string(second)?, s.undefined())
    };
    let origin = match text.as_str() {
        "*" => TargetOrigin::Any,
        "/" => TargetOrigin::Origin(incumbent.to_owned()),
        other => {
            let url = pyro_net::Url::parse(other).map_err(|_| {
                JsError::dom("SyntaxError", format!("Invalid target origin '{other}' in a call to 'postMessage'."))
            })?;
            let origin = url.origin();
            if origin.is_tuple() {
                TargetOrigin::Origin(origin.ascii_serialization())
            } else {
                TargetOrigin::Opaque
            }
        }
    };
    Ok(PostMessageCall { message: a.get(0), target_origin: origin, options, delegate, activation })
}

/// Serializes `message` with `options` (`{transfer}`) into `realm`, the
/// target window's, and queues the `message` event at `page`'s window.
/// `origin_key` is the source's origin identity at send time; `source` resolves the
/// source window in the realm reading `event.source` (`None`: the target
/// window itself). Errors (DataCloneError, a getter's exception) propagate
/// in the realm of `s`, the poster's scope (see `structured_clone::clone_into`).
/// Without `deliver` (the target origin did not match) the message is still
/// serialized, transferring what it lists, and then dropped.
/// A posted message counted on its sender ([`PageDom::messages_delay_load`]) until its delivery
/// task has run or been dropped.
struct PendingMessage(Option<std::rc::Weak<PageDom>>);

impl PendingMessage {
    fn new(sender: Option<Rc<PageDom>>) -> Self {
        if let Some(sender) = &sender {
            sender.outgoing_messages.set(sender.outgoing_messages.get().saturating_add(1));
        }
        Self(sender.as_ref().map(Rc::downgrade))
    }
}

impl Drop for PendingMessage {
    fn drop(&mut self) {
        if let Some(sender) = self.0.as_ref().and_then(std::rc::Weak::upgrade) {
            sender.outgoing_messages.set(sender.outgoing_messages.get().saturating_sub(1));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn send_window_message<'s>(
    s: &Scope<'s>,
    message: Value<'s>,
    options: Value<'s>,
    page: &Rc<PageDom>,
    realm: &Realm,
    origin_key: Option<String>,
    source: Option<MessageSource>,
    deliver: bool,
    delegate: Option<String>,
    activation: Option<(bool, bool)>,
) -> JsResult<()> {
    let rs = realm.scope()?;
    let payload = if message.as_object().is_none() && options.is_nullish() {
        crate::structured_clone::MessagePayload::Local(Persistent::new(&rs, rs.rehome(message)), None)
    } else {
        crate::structured_clone::clone_into(s, &rs, message, options)?
    };
    consume_delegated_activation(s, delegate.as_deref());
    if !deliver {
        return Ok(());
    }
    // Only a message to the sender's own document delays that document's `load` (HTML queues
    // same-document `load` after its `postMessage` tasks). When a nested frame that is still
    // loading posts to another window (e.g. `window.parent.postMessage('done')` during parse),
    // defer delivery by one task turn so the sender's `DOMContentLoaded` and container `load`
    // (`with_iframe`) run first as in Blink, without delaying parent-to-child initial messages.
    let sender = pyro_js::entry_realm()
        .and_then(|realm| realm.scope().ok().and_then(|es| crate::target::page_of(&es).ok()))
        .or_else(|| crate::target::page_of(s).ok());
    let same_doc = sender.as_ref().is_some_and(|sp| Rc::ptr_eq(sp, page));
    let defer_cross_doc = !same_doc
        && sender
            .as_ref()
            .is_some_and(|sp| sp.is_nested_frame() && !sp.is_completely_loaded());
    let pending = PendingMessage::new(sender.filter(|_| same_doc));
    let weak = Rc::downgrade(page);
    let realm = realm.downgrade();
    let deliver_task: Box<dyn FnOnce()> = Box::new(move || {
        let _pending = pending;
        let Some(page) = weak.upgrade() else { return };
        if page.is_disposed() {
            return;
        }
        let Some(window) = page.window_target() else { return };
        let Some(realm) = realm.upgrade() else { return };
        let Ok(scope) = realm.scope() else { return };
        let (ty, data, ports) = match payload.read(&scope) {
            Ok((value, ports)) => ("message", Some(value), ports),
            Err(JsError::Terminated) => return,
            Err(_) => ("messageerror", None, None),
        };
        if ty == "message" {
            match delegate.as_deref() {
                Some("fullscreen") => page.grant_delegated_fullscreen(),
                Some("payment") => page.grant_delegated_payment(),
                _ => {}
            }
        }
        let activation_val = (ty == "message")
            .then_some(activation)
            .flatten()
            .and_then(|(is_active, has_been_active)| {
                crate::user_activation::snapshot(&scope, is_active, has_been_active)
                    .ok()
                    .map(|v| Persistent::new(&scope, v))
            });
        let ev = EventCore::trusted(&page, EventInterface::MessageEvent, ty, false, false);
        {
            let mut f = ev.fields.borrow_mut();
            f.message_data = data;
            f.message_ports = ports;
            f.message_user_activation = activation_val;
            if let Some(key) = origin_key {
                f.set_sender_origin(key);
            } else {
                f.origin = "null".into();
            }
            match source {
                Some(source) => f.message_source_window = Some(source),
                None => f.message_source = Some(window),
            }
        }
        crate::target::fire(&page, window, &ev);
    });
    if !defer_cross_doc {
        page.post_task(deliver_task);
    } else {
        let weak_hop = Rc::downgrade(page);
        page.post_task(Box::new(move || {
            if let Some(target) = weak_hop.upgrade().filter(|p| !p.is_disposed()) {
                target.post_task(deliver_task);
            }
        }));
    }
    Ok(())
}
