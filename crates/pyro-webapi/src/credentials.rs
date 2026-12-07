//! `navigator.credentials` (Credential Management: `Credential`, `CredentialsContainer`,
//! `PasswordCredential`, `FederatedCredential`) and Web Authentication (`PublicKeyCredential`,
//! `AuthenticatorResponse` and its two subclasses): made in JS (credentials.js), which does the
//! WebIDL argument conversion, the client steps of `create()` / `get()` (rpId, clientDataJSON,
//! timeouts, abort, extensions) and builds the credential objects. What needs the engine is native:
//! the document's frame facts (origin, permissions policy, user activation) and the authenticators
//! (`crate::webauthn`, the context's virtual authenticators). `[SecureContext]`
//! (`crate::secure_context`).

use std::rc::Rc;

use pyro_js::{JsError, JsResult, Object, Persistent, Scope, Value};
use serde_json::{json, Value as Json};

use crate::lazy_module::LazyModule;
use crate::page::{FrameContainer, PageDom};

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpCredentials",
    source: include_str!("credentials.js"),
    url: "pyro://internal/credentials.js",
    natives: Some(natives),
};

/// The interfaces on a window global (absent outside a secure context).
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    macro_rules! interface {
        ($($name:literal),+) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let page = crate::window::WindowHost::page(w);
                    if !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    MODULE.global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), $name, value),
            );
        )+};
    }
    interface!(
        "Credential",
        "CredentialsContainer",
        "PasswordCredential",
        "FederatedCredential",
        "OTPCredential",
        "IdentityCredential",
        "DigitalCredential",
        "PublicKeyCredential",
        "AuthenticatorResponse",
        "AuthenticatorAttestationResponse",
        "AuthenticatorAssertionResponse"
    );
}

/// `navigator.credentials`: the realm's `CredentialsContainer` in a secure context.
pub(crate) fn credentials<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("credentials")
}

/// The protocols the client supports: the presentation protocols (get) and issuance (create); matching is exact.
const GET_PROTOCOLS: &[&str] = &["openid4vp-v1-unsigned", "openid4vp-v1-signed", "openid4vp-v1-multisigned", "org-iso-mdoc"];
const CREATE_PROTOCOLS: &[&str] = &["openid4vci", "openid4vci-v1"];

fn digital_protocol_allowed(kind: &str, protocol: &str) -> bool {
    match kind {
        "get" => GET_PROTOCOLS.contains(&protocol),
        "create" => CREATE_PROTOCOLS.contains(&protocol),
        "any" => GET_PROTOCOLS.contains(&protocol) || CREATE_PROTOCOLS.contains(&protocol),
        _ => false,
    }
}

/// The id the next Digital Credentials request gets (`dcAcquire`); never 0.
static NEXT_DIGITAL_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The top-level document of `page`'s frame tree.
fn top_page(page: &Rc<PageDom>) -> Rc<PageDom> {
    let mut current = page.clone();
    // (Bounded: a frame tree is never this deep.)
    for _ in 0..64 {
        let FrameContainer::Frame(parent, _) = current.container() else { break };
        current = parent;
    }
    current
}

/// Cancels any active Digital Credentials request when the document detaches or disposes.
pub(crate) fn dispose(page: &PageDom) {
    let Some((id, realm, cb)) = page.digital_watch.borrow_mut().take() else { return };
    if let crate::page::FrameContainer::Frame(parent, _) = page.container() {
        let top = top_page(&parent);
        let mut slot = top.digital_request.borrow_mut();
        if slot.as_ref().is_some_and(|(_, current)| *current == id) {
            *slot = None;
        }
    } else {
        let mut slot = page.digital_request.borrow_mut();
        if slot.as_ref().is_some_and(|(_, current)| *current == id) {
            *slot = None;
        }
    }
    if let Some(realm) = realm.upgrade() {
        if let Ok(s) = realm.scope() {
            if let Some(f) = cb.get(&s).as_object() {
                let _ = f.call(None, &[]);
            }
        }
    }
}

/// A document's origin for a policy decision: the URL's, `None` when opaque.
pub(crate) fn document_origin(page: &PageDom) -> Option<String> {
    if page.has_opaque_origin() {
        return None;
    }
    let url = page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).ok()?;
    let origin = url::Url::parse(&url).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// Permissions Policy for `feature` in this document: every container up the frame tree admits its
/// child, by the container's `allow` attribute (`'src'`, `'self'`, `*`, origins, `'none'`) or, when
/// it does not mention the feature, the feature's default allowlist (`*`, or `'self'` when
/// `default_self`: a child at its parent's origin only).
fn policy_allows(page: &Rc<PageDom>, own_origin: Option<&str>, feature: &str, default_self: bool) -> bool {
    let mut current = page.clone();
    let mut child_origin = own_origin.map(str::to_owned);
    // (Bounded: a frame tree is never this deep.)
    for _ in 0..64 {
        let FrameContainer::Frame(parent, owner) = current.container() else { return true };
        let parent_origin = document_origin(&parent);
        let (allow, declared) = {
            let dom = parent.dom.borrow();
            let attr = |name: &str| dom.get_attribute(owner, name).ok().flatten().map(str::to_owned);
            let sandboxed = attr("sandbox").is_some_and(|v| !v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("allow-same-origin")));
            let declared = if sandboxed {
                None
            } else if attr("srcdoc").is_some() {
                parent_origin.clone()
            } else {
                match attr("src").filter(|v| !v.trim().is_empty()) {
                    Some(src) => url::Url::parse(&crate::html::resolve_url(&dom, owner, &src)).ok().and_then(|u| {
                        let origin = u.origin();
                        origin.is_tuple().then(|| origin.ascii_serialization())
                    }),
                    None => parent_origin.clone(),
                }
            };
            (attr("allow"), declared)
        };
        let same = child_origin.is_some() && child_origin == parent_origin;
        let admitted = crate::fullscreen::container_allows(feature, allow.as_deref(), parent_origin.as_deref(), declared.as_deref(), child_origin.as_deref())
            .unwrap_or(!default_self || same);
        if !admitted {
            return false;
        }
        child_origin = parent_origin;
        current = parent;
    }
    false
}

/// Whether the document and every ancestor are same-origin with it (the WebAuthn `crossOrigin`
/// flag of the client data is the opposite).
pub(crate) fn same_origin_with_ancestors(page: &Rc<PageDom>, own_origin: Option<&str>) -> bool {
    let Some(own) = own_origin else { return false };
    let mut current = page.clone();
    for _ in 0..64 {
        let FrameContainer::Frame(parent, _) = current.container() else { return true };
        if document_origin(&parent).as_deref() != Some(own) {
            return false;
        }
        current = parent;
    }
    false
}

/// The facts about the calling document the client steps need, as JSON:
/// `origin` (tuple origin or null), `host` (its host, null for an opaque origin or an IP address),
/// `same` (same-origin with ancestors), `policyGet` / `policyCreate`
/// (`publickey-credentials-get` / `-create`: both default to `'self'`, checked in headless Chrome:
/// a cross-origin frame without `allow` gets neither), `activation` (transient user activation).
fn frame_info(s: &Scope<'_>, page: &Rc<PageDom>) -> serde_json::Value {
    let origin = crate::storage::tuple_origin(s, page);
    let host = origin.as_deref().and_then(|o| url::Url::parse(o).ok()).and_then(|u| match u.host() {
        Some(url::Host::Domain(d)) => Some(d.to_owned()),
        _ => None,
    });
    serde_json::json!({
        "origin": origin,
        "host": host,
        "same": same_origin_with_ancestors(page, origin.as_deref()),
        "policyGet": policy_allows(page, origin.as_deref(), "publickey-credentials-get", true),
        "policyCreate": policy_allows(page, origin.as_deref(), "publickey-credentials-create", true),
        "activation": page.has_transient_activation(),
    })
}

/// The RP ID a request names (`candidate`, or the origin's effective domain when absent) if the
/// origin may use it ("is a registrable domain suffix of or is equal to the origin's effective
/// domain"): a domain without a port, not a public suffix unless it is the host itself.
fn valid_rp_id(host: &str, candidate: &str) -> Option<String> {
    // The candidate is compared with the origin's host as the URL parser holds it (IDNA ToASCII, so
    // `bücher.example` is `xn--bcher-kva.example`); an IP address, a forbidden host code point or a
    // port is no domain.
    let Ok(url::Host::Domain(candidate)) = url::Host::parse(candidate) else { return None };
    let host = host.to_ascii_lowercase();
    let label_ok = |label: &str| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if candidate.is_empty() || !candidate.split('.').all(label_ok) {
        return None;
    }
    if candidate == host {
        return Some(candidate);
    }
    let suffix = host.ends_with(&format!(".{candidate}"));
    // A public suffix ("com", "co.uk") is never an RP ID for a host below it.
    let public_suffix = pyro_psl::suffix_str(&candidate).is_some_and(|s| s == candidate);
    (suffix && !public_suffix).then_some(candidate)
}

/// An authenticator-request refusal, in the shape `native.authenticate` answers with.
fn refusal(name: &str, message: &str) -> Json {
    json!({ "status": "error", "name": name, "message": message })
}

/// The client data JSON of a WebAuthn ceremony, built here and nowhere else: its `origin` and
/// `crossOrigin` are the browser's facts about the calling document, never a script's claim.
/// `payment`: Secure Payment Confirmation's `payment` member (`crate::payment`).
pub(crate) fn client_data(kind: &str, challenge: &str, origin: &str, cross_origin: bool, payment: Option<&Json>) -> String {
    let quote = |text: &str| Json::String(text.to_owned()).to_string();
    let mut out = format!(
        "{{\"type\":{},\"challenge\":{},\"origin\":{},\"crossOrigin\":{}",
        quote(kind),
        quote(challenge),
        quote(origin),
        cross_origin
    );
    if let Some(payment) = payment {
        out.push_str(",\"payment\":");
        out.push_str(&payment.to_string());
    }
    out.push('}');
    out
}

/// The checks a ceremony request must pass on this side of the script boundary. The request is
/// text a page's patched `JSON.stringify` may have rewritten, so the facts that make a credential
/// trustworthy are decided here from the document, not read from it: the RP ID must be one the
/// document's origin may use, the document's permissions policy must allow the ceremony, the client
/// data is rebuilt from the challenge and the document's own origin, and only the payment
/// confirmation (`crate::payment`, never this request path) may ask for a payment credential's
/// assertion. A `payment` extension on a creation needs the `payment` policy and the settings of a
/// payment credential.
fn harden(s: &Scope<'_>, page: &Rc<PageDom>, request: &mut Json) -> Result<(), Json> {
    let op = match request["op"].as_str() {
        Some(op @ ("create" | "get")) => op.to_owned(),
        _ => return Err(refusal("NotAllowedError", "The operation either timed out or was not allowed.")),
    };
    let Some(origin) = crate::storage::tuple_origin(s, page) else {
        return Err(refusal("SecurityError", "The origin of the document is opaque."));
    };
    let host = url::Url::parse(&origin).ok().and_then(|u| match u.host() {
        Some(url::Host::Domain(d)) => Some(d.to_owned()),
        _ => None,
    });
    let Some(host) = host else {
        return Err(refusal("SecurityError", "The origin of the document is not a valid domain."));
    };
    let rp_id = request["rpId"].as_str().unwrap_or_default().to_owned();
    if valid_rp_id(&host, &rp_id).as_deref() != Some(rp_id.as_str()) {
        return Err(refusal("SecurityError", "The relying party ID is not a registrable domain suffix of, nor equal to the current domain."));
    }
    let payment = op == "create" && request["extensions"]["payment"].as_bool() == Some(true);
    if let Some(object) = request.as_object_mut() {
        object.remove("payment");
    }
    if op == "get" {
        if let Some(extensions) = request["extensions"].as_object_mut() {
            extensions.remove("payment");
        }
    }
    if payment {
        let platform_credential = request["userVerification"].as_str() == Some("required")
            && request["residentKey"].as_str().is_some_and(|k| k != "discouraged")
            && request["attachment"].as_str() == Some("platform");
        if !crate::permissions_policy::check_feature(s, page, "payment") || !platform_credential {
            return Err(refusal("NotSupportedError", "A payment credential needs the payment feature, user verification, a discoverable credential and a platform authenticator."));
        }
    } else {
        let (feature, what) = if op == "create" { ("publickey-credentials-create", "create") } else { ("publickey-credentials-get", "get") };
        if !policy_allows(page, Some(origin.as_str()), feature, true) {
            return Err(refusal("NotAllowedError", &format!("The '{feature}' feature is not enabled in this document, so {what}() is not allowed.")));
        }
    }
    let challenge = request["challenge"].as_str().unwrap_or_default().to_owned();
    if crate::webauthn::unb64(&challenge).is_none() {
        return Err(refusal("TypeError", "The challenge is not valid."));
    }
    let kind = if op == "create" { "webauthn.create" } else { "webauthn.get" };
    let same = same_origin_with_ancestors(page, Some(origin.as_str()));
    // A cross-origin frame creates a credential only with (and spending) a user activation of its own.
    if op == "create" && !same {
        if !page.has_transient_activation() {
            return Err(refusal("NotAllowedError", "A user activation is required to create a credential in a cross-origin iframe."));
        }
        page.consume_transient_activation();
    }
    request["clientData"] = Json::String(client_data(kind, &challenge, &origin, !same, None));
    Ok(())
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // active() -> whether the realm's document is fully active.
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    // frame() -> JSON of `frame_info`.
    let frame = s.function("frame", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.string(&frame_info(s, &page).to_string()))
    })?;
    native.set_atom("frame", frame.value())?;
    // rpId(candidate) -> the valid RP ID, or null.
    let rp_id = s.function("rpId", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let host = crate::storage::tuple_origin(s, &page)
            .and_then(|o| url::Url::parse(&o).ok())
            .and_then(|u| match u.host() {
                Some(url::Host::Domain(d)) => Some(d.to_owned()),
                _ => None,
            });
        let candidate = a.get(0).to_string()?;
        if let Some(id) = host.as_deref().and_then(|h| valid_rp_id(h, &candidate)) {
            return Ok(s.string(&id));
        }
        // WebAuthn Related Origin Requests: remote validation fetches `https://<rpId>/.well-known/webauthn`.
        // If Connection-Allowlist blocks that fetch, reject with NotAllowedError rather than SecurityError.
        if !candidate.is_empty() {
            if let (Some(policy), Ok(well_known)) = (
                page.connection_allowlist(),
                pyro_net::Url::parse(&format!("https://{candidate}/.well-known/webauthn")),
            ) {
                if policy.check(&well_known, &well_known, false).blocked {
                    return Err(JsError::dom(
                        "NotAllowedError",
                        "Related origin remote validation URL is blocked by Connection-Allowlist.",
                    ));
                }
            }
        }
        Ok(s.null())
    })?;
    native.set_atom("rpId", rp_id.value())?;
    // consumeActivation(): HTML "consume user activation".
    let consume = s.function("consumeActivation", |s, _, _| {
        crate::target::page_of(s)?.consume_transient_activation();
        Ok(s.undefined())
    })?;
    native.set_atom("consumeActivation", consume.value())?;
    // dcAcquire() -> the id of the request now in flight, or 0 when another one is: Digital Credentials allows one
    // pending request per top-level traversable. A request whose document is gone or no longer fully active was
    // abandoned (nothing tells this side when a document is destroyed), so it does not hold the slot.
    let acquire = s.function("dcAcquire", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let top = top_page(&page);
        let mut slot = top.digital_request.borrow_mut();
        if slot.as_ref().is_some_and(|(owner, _)| owner.upgrade().is_some_and(|p| !p.is_disposed() && p.is_fully_active())) {
            return Ok(s.number(0.0));
        }
        let id = NEXT_DIGITAL_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *slot = Some((Rc::downgrade(&page), id));
        Ok(s.number(id as f64))
    })?;
    native.set_atom("dcAcquire", acquire.value())?;
    // dcRelease(id): the request `id` settled; the slot is free again (a newer request keeps it).
    let release = s.function("dcRelease", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        {
            let mut watch = page.digital_watch.borrow_mut();
            if watch.as_ref().is_some_and(|(current, _, _)| *current == id) {
                *watch = None;
            }
        }
        let top = top_page(&page);
        let mut slot = top.digital_request.borrow_mut();
        if slot.as_ref().is_some_and(|(_, current)| *current == id) {
            *slot = None;
        }
        Ok(s.undefined())
    })?;
    native.set_atom("dcRelease", release.value())?;
    let watch = s.function("dcWatch", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        *page.digital_watch.borrow_mut() = Some((id, s.realm().downgrade(), Persistent::new(s, a.get(1))));
        Ok(s.undefined())
    })?;
    native.set_atom("dcWatch", watch.value())?;
    // activation() -> transient user activation; hasTuple() -> the document's origin is not opaque. Decided here, as
    // all the trust decisions are: this module's script runs after the page's and reads whatever JSON.parse it left.
    let activation = s.function("activation", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation())))?;
    native.set_atom("activation", activation.value())?;
    let has_tuple = s.function("hasTuple", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::storage::tuple_origin(s, &page).is_some()))
    })?;
    native.set_atom("hasTuple", has_tuple.value())?;
    // dcAllowed(kind, protocol) -> whether the client supports the protocol for `kind` ("get", "create" or "any"),
    // by exact match.
    let allowed = s.function("dcAllowed", |s, _, a| {
        let kind = a.get(0).to_string()?;
        let protocol = a.get(1).to_string()?;
        Ok(s.boolean(digital_protocol_allowed(&kind, &protocol)))
    })?;
    native.set_atom("dcAllowed", allowed.value())?;
    // digitalGate(kind, count) -> what stops a Digital Credentials request before the wallet: 0 nothing, 1 the
    // permissions policy, 2 an opaque origin, 3 no transient activation, 4 an empty request list (`count` 0).
    // The order is Chrome's: an empty list needs no activation, the policy comes before it.
    let gate = s.function("digitalGate", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let kind = a.get(0).to_string()?;
        let feature = match kind.as_str() {
            "get" => "digital-credentials-get",
            "create" => "digital-credentials-create",
            _ => return Err(JsError::Type("not a Digital Credentials request kind".into())),
        };
        let code = if crate::storage::tuple_origin(s, &page).is_none() {
            2.0
        } else if !crate::permissions_policy::check_feature(s, &page, feature) {
            1.0
        } else if a.get(1).to_number()? < 1.0 {
            4.0
        } else if !page.has_transient_activation() {
            3.0
        } else {
            0.0
        };
        Ok(s.number(code))
    })?;
    native.set_atom("digitalGate", gate.value())?;
    // walletAction() -> "decline", "respond" or "wait" (no virtual wallet set waits): whether the request settles.
    let wallet_action = s.function("walletAction", |s, _, _| {
        let action = crate::target::page_of(s)?.context_services().virtual_wallet().0;
        Ok(s.string(action.unwrap_or("wait")))
    })?;
    native.set_atom("walletAction", wallet_action.value())?;
    // walletAnswer(kind, ...protocols) -> {action: "decline" | "wait" | "nomatch"} or, when the virtual wallet answers
    // a protocol among those requested (each one the client supports for `kind`), {action: "respond", protocol,
    // response}: the response parsed by the engine's own JSON parser and handed over only now, at the answer.
    let answer = s.function("walletAnswer", |s, _, a| {
        let (action, protocol, response) = crate::target::page_of(s)?.context_services().virtual_wallet();
        let kind = a.get(0).to_string()?;
        let out = s.object();
        let tag = match action {
            Some("decline") => "decline",
            Some("respond") => {
                let wanted = protocol.unwrap_or_default();
                let mut asked = false;
                for i in 1..a.len() {
                    let p = a.get(i).to_string()?;
                    asked |= p == wanted && digital_protocol_allowed(&kind, &p);
                }
                let parsed = response.and_then(|r| s.parse_json(&r.to_string())).filter(|_| asked);
                match parsed {
                    Some(value) => {
                        out.set_atom("protocol", s.string(&wanted))?;
                        out.set_atom("response", value)?;
                        "respond"
                    }
                    None => "nomatch",
                }
            }
            _ => "wait",
        };
        out.set_atom("action", s.string(tag))?;
        Ok(out.value())
    })?;
    native.set_atom("walletAnswer", answer.value())?;
    // authenticate(requestJson) -> responseJSON: one authenticator operation (create or get).
    let authenticate = s.function("authenticate", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let mut request: serde_json::Value = serde_json::from_str(&a.get(0).to_string()?).map_err(|e| JsError::Type(e.to_string().into()))?;
        if let Err(refused) = harden(s, &page, &mut request) {
            return Ok(s.string(&refused.to_string()));
        }
        Ok(s.string(&crate::webauthn::authenticate(&page, &request).to_string()))
    })?;
    native.set_atom("authenticate", authenticate.value())?;
    // platform() -> JSON {uvpaa, conditional}: what the context's authenticators offer a client.
    let platform = s.function("platform", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.string(&crate::webauthn::platform(&page).to_string()))
    })?;
    native.set_atom("platform", platform.value())?;
    // paymentAllowed() -> whether the document's permissions policy lets it use `payment`: what the
    // Secure Payment Confirmation `payment` extension of create() needs (a refusal is reported).
    let payment_allowed = s.function("paymentAllowed", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, "payment")))
    })?;
    native.set_atom("paymentAllowed", payment_allowed.value())?;
    // signal(requestJson) -> responseJSON: the Signal API calls on the context's authenticators.
    let signal = s.function("signal", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let request: serde_json::Value = serde_json::from_str(&a.get(0).to_string()?).map_err(|e| JsError::Type(e.to_string().into()))?;
        Ok(s.string(&crate::webauthn::signal(&page, &request).to_string()))
    })?;
    native.set_atom("signal", signal.value())?;
    // fedcm() -> the realm's FedCM module (fedcm.js): the identity credential flow, made on first use.
    let fedcm = s.function("fedcm", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(crate::fedcm::MODULE.module(s, &page)?.value())
    })?;
    native.set_atom("fedcm", fedcm.value())?;
    // preventSilentAccess(): the document's site asks not to be signed in silently (FedCM auto re-authentication).
    let prevent = s.function("preventSilentAccess", |s, _, _| {
        let page = crate::target::page_of(s)?;
        if let Some(origin) = crate::storage::tuple_origin(s, &page) {
            page.context_services().fedcm_prevent_silent_access(&origin);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("preventSilentAccess", prevent.value())?;
    Ok(native)
}

#[cfg(test)]
mod tests {
    use super::{client_data, valid_rp_id};

    #[test]
    fn client_data_names_the_documents_origin_and_escapes_what_it_is_given() {
        assert_eq!(
            client_data("webauthn.get", "AAAA", "https://a.example", false, None),
            r#"{"type":"webauthn.get","challenge":"AAAA","origin":"https://a.example","crossOrigin":false}"#
        );
        let payment = serde_json::json!({ "rpId": "rp.example" });
        let text = client_data("payment.get", "AA", "https://b.example", true, Some(&payment));
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!((parsed["type"].as_str(), parsed["origin"].as_str(), parsed["crossOrigin"].as_bool()), (Some("payment.get"), Some("https://b.example"), Some(true)));
        assert_eq!(parsed["payment"]["rpId"], "rp.example");
        // A quote in a value cannot end its string and add members.
        let hostile = client_data("webauthn.get", "A\",\"origin\":\"https://evil.example", "https://a.example", false, None);
        let parsed: serde_json::Value = serde_json::from_str(&hostile).unwrap();
        assert_eq!(parsed["origin"], "https://a.example");
    }

    #[test]
    fn rp_id_is_the_host_or_a_registrable_suffix_of_it() {
        assert_eq!(valid_rp_id("www.example.com", "example.com").as_deref(), Some("example.com"));
        assert_eq!(valid_rp_id("example.com", "example.com").as_deref(), Some("example.com"));
        assert_eq!(valid_rp_id("web-platform.test", "web-platform.test").as_deref(), Some("web-platform.test"));
        assert_eq!(valid_rp_id("localhost", "localhost").as_deref(), Some("localhost"));
        // A public suffix, another site, a port, a space, a leading dash or empty are not.
        assert_eq!(valid_rp_id("www.example.co.uk", "co.uk"), None);
        assert_eq!(valid_rp_id("www.example.com", "com"), None);
        assert_eq!(valid_rp_id("example.com", "other.com"), None);
        assert_eq!(valid_rp_id("example.com", "example.com:443"), None);
        assert_eq!(valid_rp_id("example.com", "invalid domain.com"), None);
        assert_eq!(valid_rp_id("example.com", "-example.com"), None);
        assert_eq!(valid_rp_id("example.com", ""), None);
        // IDNA: a Unicode candidate names its punycode host (and a domain below it).
        assert_eq!(valid_rp_id("xn--bcher-kva.example", "b\u{fc}cher.example").as_deref(), Some("xn--bcher-kva.example"));
        assert_eq!(valid_rp_id("www.xn--bcher-kva.example", "B\u{dc}CHER.example").as_deref(), Some("xn--bcher-kva.example"));
        assert_eq!(valid_rp_id("example.com", "127.0.0.1"), None);
        assert_eq!(valid_rp_id("example.com", "null"), None);
    }
}
