//! The Payment Request API (`PaymentRequest`, `PaymentResponse`, `PaymentRequestUpdateEvent`,
//! `PaymentMethodChangeEvent`) and Secure Payment Confirmation, made in JS (payment.js). What needs the
//! engine is native: the document's facts (fully active, transient activation, visibility, the
//! `payment` permissions policy, its origin and its top-level origin), and the browser context's SPC
//! transaction mode.
//!
//! A headless browser has no payment handler and no payment sheet, so `show()` of a request no installed
//! handler can serve is rejected with `NotSupportedError`, as Chrome with no handlers does. The one
//! method the engine can serve itself is `secure-payment-confirmation`: its transaction is an assertion
//! of the context's virtual authenticators (`crate::webauthn`), and the person at its dialog is the
//! embedder's automation, the [`SpcMode`] of `Page.setSPCTransactionMode` / WebDriver's
//! "Set SPC Transaction Mode" (`bench/wpt/td/spc.mjs`).
//! `[SecureContext]`: `crate::secure_context` removes the interfaces from an insecure window.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value, WeakRealm};
use pyro_net::http::{header, HeaderMap, Method};
use pyro_net::{CacheMode, Credentials, Destination, NetClient, RedirectMode, Request, RequestMode, ResponseEvent, Url};
use serde_json::{json, Value as Json};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::navigator_extras::ContextServices;
use crate::page::{FrameContainer, PageDom};
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpPayment",
    source: include_str!("payment.js"),
    url: "pyro://internal/payment.js",
    natives: Some(natives),
};

/// The interface objects of payment.js on a window global (not exposed to workers).
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "PaymentRequest", "PaymentResponse", "PaymentRequestUpdateEvent", "PaymentMethodChangeEvent", "MerchantValidationEvent");
}

/// What the person at the Secure Payment Confirmation dialog does, as the automation sets it
/// (`SecurePaymentConfirmationTransactionAutomationMode`). `None`: nobody answers the dialog, so the
/// request waits for its timeout or `abort()`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum SpcMode {
    #[default]
    None,
    AutoAccept,
    AutoChooseToAuthAnotherWay,
    AutoReject,
    AutoOptOut,
}

impl SpcMode {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "none" => Self::None,
            "autoAccept" => Self::AutoAccept,
            "autoChooseToAuthAnotherWay" => Self::AutoChooseToAuthAnotherWay,
            "autoReject" => Self::AutoReject,
            "autoOptOut" => Self::AutoOptOut,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::AutoAccept => "autoAccept",
            Self::AutoChooseToAuthAnotherWay => "autoChooseToAuthAnotherWay",
            Self::AutoReject => "autoReject",
            Self::AutoOptOut => "autoOptOut",
        }
    }
}

/// How long a payment sheet is held: the user agent's "payment request is showing" flag does not
/// outlast a minute, so a script that never completes (or never ends) a request cannot keep the
/// page's other frames from showing theirs.
const SHEET_LIFETIME: Duration = Duration::from_secs(60);

/// A payment sheet showing for the top-level page `top`, taken by the document `owner`.
pub(crate) struct Sheet {
    top: u64,
    owner: Weak<PageDom>,
    until: Instant,
}

impl Sheet {
    /// Still up: not expired, and its owner still fully active and visible (a sheet does not
    /// outlive its document's navigation, removal, unload or minimized window).
    fn live(&self, now: Instant) -> bool {
        self.until > now && self.owner.upgrade().is_some_and(|owner| owner.is_fully_active() && !owner.is_hidden())
    }
}

/// The top-level page of `page`'s frame tree, `None` when a document on the way is not fully active.
fn top_of(page: &Rc<PageDom>) -> Option<Rc<PageDom>> {
    let mut page = page.clone();
    for _ in 0..64 {
        if !page.is_fully_active() {
            return None;
        }
        match page.container() {
            FrameContainer::Frame(parent, _) => page = parent,
            FrameContainer::Detached => return None,
            FrameContainer::Top => return Some(page),
        }
    }
    None
}

#[derive(Default)]
struct PaymentContext {
    spc_mode: std::cell::Cell<SpcMode>,
    sheets: std::cell::RefCell<Vec<Sheet>>,
}

fn payment_ctx(services: &ContextServices) -> Rc<PaymentContext> {
    services.ext::<PaymentContext>()
}

/// Takes the payment sheet of `page`'s top-level page for `page`: false when another request shows
/// one there (a sheet of another top-level page, in this context or any other, is not in the way).
fn claim_sheet(page: &Rc<PageDom>) -> bool {
    let Some(top) = top_of(page) else { return false };
    let services = page.context_services();
    let ctx = payment_ctx(&services);
    let now = Instant::now();
    let mut sheets = ctx.sheets.borrow_mut();
    sheets.retain(|sheet| sheet.live(now));
    if sheets.iter().any(|sheet| sheet.top == top.id()) {
        return false;
    }
    sheets.push(Sheet { top: top.id(), owner: Rc::downgrade(page), until: now + SHEET_LIFETIME });
    true
}

/// Whether `page` holds the sheet of its top-level page now.
fn holds_sheet(page: &Rc<PageDom>) -> bool {
    let Some(top) = top_of(page) else { return false };
    let services = page.context_services();
    let ctx = payment_ctx(&services);
    let now = Instant::now();
    let sheets = ctx.sheets.borrow();
    let held = sheets.iter().any(|sheet| sheet.top == top.id() && sheet.live(now) && sheet.owner.upgrade().is_some_and(|owner| Rc::ptr_eq(&owner, page)));
    held
}

/// The document gives its sheet back (the request ended, or the document is gone, unloaded or disposed).
pub(crate) fn release_document(page: &PageDom) {
    let services = page.context_services();
    let id = page.id();
    payment_ctx(&services).sheets.borrow_mut().retain(|sheet| sheet.owner.upgrade().is_some_and(|owner| owner.id() != id));
}

/// Why `show()` may not go on for this document, as the code payment.js maps to an error; empty if it may.
fn refusal(s: &Scope<'_>, page: &Rc<PageDom>) -> &'static str {
    if !page.is_fully_active() {
        "inactive"
    } else if !crate::permissions_policy::check_feature(s, page, "payment") {
        "policy"
    } else if page.is_hidden() {
        "hidden"
    } else if !page.has_transient_activation() && !page.has_delegated_payment() {
        "activation"
    } else {
        ""
    }
}

impl ContextServices {
    /// `Page.setSPCTransactionMode`: the mode every document of the context's pages gets for its next
    /// SPC transaction. False for a name that is no mode (nothing changes).
    pub fn set_spc_transaction_mode(&self, mode: &str) -> bool {
        match SpcMode::parse(mode) {
            Some(mode) => {
                payment_ctx(self).spc_mode.set(mode);
                true
            }
            None => false,
        }
    }
}

const MAX_TEXT: usize = 1 << 16;
const MAX_URL: usize = 1 << 21;
const MAX_BYTES: usize = 1024;

fn invalid(what: &str) -> JsError {
    JsError::type_error(format!("secure-payment-confirmation: {what} is not valid."))
}

fn text(v: Value<'_>, cap: usize, what: &str) -> JsResult<String> {
    let text = v.to_string()?;
    if text.len() > cap {
        return Err(invalid(what));
    }
    Ok(text)
}

fn optional_text(v: Value<'_>, cap: usize, what: &str) -> JsResult<Option<String>> {
    if v.is_null() || v.is_undefined() {
        return Ok(None);
    }
    text(v, cap, what).map(Some)
}

/// The elements of the JS array `v`, at most `max` of them.
fn elements<'s>(v: Value<'s>, max: usize, what: &str) -> JsResult<Vec<Value<'s>>> {
    let array = v.as_object().ok_or_else(|| invalid(what))?;
    let length = array.get_atom("length")?.to_number()?;
    if !(0.0..=max as f64).contains(&length) {
        return Err(invalid(what));
    }
    (0..length as u32).map(|i| array.get_index(i)).collect()
}

fn byte_string(s: &Scope<'_>, v: Value<'_>, what: &str) -> JsResult<Vec<u8>> {
    let bytes = crate::encoding::buffer_source_bytes(s, v)?.ok_or_else(|| invalid(what))?;
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(invalid(what));
    }
    Ok(bytes)
}

fn byte_strings(s: &Scope<'_>, v: Value<'_>, what: &str) -> JsResult<Vec<Vec<u8>>> {
    let list = elements(v, MAX_BYTES, what)?;
    if list.is_empty() {
        return Err(invalid(what));
    }
    list.into_iter().map(|item| byte_string(s, item, what)).collect()
}

/// A domain name (an RP ID): no port, path or userinfo, no IP address, well-formed labels.
fn valid_domain(name: &str) -> bool {
    let Ok(url::Host::Domain(domain)) = url::Host::parse(name) else { return false };
    let label_ok = |label: &str| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    !domain.is_empty() && domain.split('.').all(label_ok)
}

/// `^[0-9]+(\.[0-9]+)?$`: a decimal monetary value that is not negative.
fn decimal(value: &str) -> bool {
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (value, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    digits(whole) && fraction.is_none_or(digits)
}

/// An image URL of the confirmation dialog: https or data, or empty (an image that could not be shown).
fn image_url(text: &str) -> bool {
    text.is_empty() || url::Url::parse(text).is_ok_and(|u| matches!(u.scheme(), "https" | "data"))
}

fn not_allowed() -> JsError {
    JsError::dom("NotAllowedError", "The operation either timed out or was not allowed.")
}

/// `spcAssert(rpId, challenge, credentialIds, payeeOrigin, payeeName, currency, value, icon, displayName,
/// details, logos)`: the confirmation's assertion, made here from the request's own validated fields.
/// The client data (`payment.get`, with the document's origin, its top-level origin and `crossOrigin`) is
/// built here from the document, and the authenticator is asked here: the script that calls this only
/// says what is being paid, never what the browser vouches for. Refused unless the embedder's automation
/// accepted the dialog, the document is fully active and allowed the `payment` feature, and holds the
/// payment sheet of its top-level page. Returns the `PublicKeyCredential`.
fn spc_assert<'s>(s: &Scope<'s>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    if payment_ctx(&page.context_services()).spc_mode.get() != SpcMode::AutoAccept {
        return Err(not_allowed());
    }
    if !page.is_fully_active() || !crate::permissions_policy::check_feature(s, &page, "payment") {
        return Err(JsError::dom("InvalidStateError", "The document may not confirm a payment."));
    }
    if !holds_sheet(&page) {
        return Err(JsError::dom("InvalidStateError", "No payment request of this document is being shown."));
    }
    let rp_id = text(a.get(0), 1024, "rpId")?;
    if !valid_domain(&rp_id) {
        return Err(invalid("rpId"));
    }
    let challenge = byte_string(s, a.get(1), "challenge")?;
    let ids = byte_strings(s, a.get(2), "credentialIds")?;
    let payee_origin = optional_text(a.get(3), 2048, "payeeOrigin")?;
    let payee_name = optional_text(a.get(4), MAX_TEXT, "payeeName")?;
    if payee_origin.is_none() && payee_name.is_none() || payee_name.as_deref() == Some("") {
        return Err(invalid("the payee"));
    }
    if let Some(origin) = &payee_origin {
        let secure = url::Url::parse(origin).is_ok_and(|u| u.scheme() == "https" && u.origin().ascii_serialization() == *origin);
        if !secure {
            return Err(invalid("payeeOrigin"));
        }
    }
    let currency = text(a.get(5), 3, "the currency")?;
    let value = text(a.get(6), 1024, "the amount")?;
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) || !decimal(&value) {
        return Err(invalid("the total"));
    }
    let icon = text(a.get(7), MAX_URL, "the icon")?;
    let display_name = text(a.get(8), MAX_TEXT, "displayName")?;
    let details = optional_text(a.get(9), MAX_TEXT, "details")?;
    if !image_url(&icon) || display_name.is_empty() || details.as_deref() == Some("") {
        return Err(invalid("the instrument"));
    }
    let logo_fields = elements(a.get(10), 2048, "paymentEntitiesLogos")?;
    let mut logos = Vec::new();
    for pair in logo_fields.chunks(2) {
        let [url, label] = pair else { return Err(invalid("paymentEntitiesLogos")) };
        let (url, label) = (text(*url, MAX_URL, "a logo url")?, text(*label, MAX_TEXT, "a logo label")?);
        if !image_url(&url) || label.is_empty() {
            return Err(invalid("paymentEntitiesLogos"));
        }
        logos.push(json!({ "url": url, "label": label }));
    }
    // What the browser vouches for: where the confirmation is made from.
    let origin = crate::storage::tuple_origin(s, &page).ok_or_else(|| JsError::dom("SecurityError", "The origin of the document is opaque."))?;
    let top = page
        .hooks()
        .and_then(|h| h.top_level_origin())
        .ok_or_else(|| JsError::dom("SecurityError", "The origin of the top-level document is not known."))?;
    let same = crate::credentials::same_origin_with_ancestors(&page, Some(origin.as_str()));
    let mut instrument = json!({ "icon": icon, "displayName": display_name });
    if let Some(details) = details {
        instrument["details"] = Json::String(details);
    }
    let mut payment = json!({ "rpId": rp_id, "topOrigin": top, "total": { "currency": currency, "value": value }, "instrument": instrument });
    if let Some(origin) = payee_origin {
        payment["payeeOrigin"] = Json::String(origin);
    }
    if let Some(name) = payee_name {
        payment["payeeName"] = Json::String(name);
    }
    if !logos.is_empty() {
        payment["paymentEntitiesLogos"] = Json::Array(logos);
    }
    let client_data = crate::credentials::client_data("payment.get", &crate::webauthn::b64u(&challenge), &origin, !same, Some(&payment));
    // The user is verified, and only a payment credential of this RP ID named by the request answers.
    let request = json!({
        "op": "get", "rpId": rp_id, "clientData": client_data,
        "allow": ids.iter().map(|id| crate::webauthn::b64u(id)).collect::<Vec<_>>(),
        "userVerification": "required", "extensions": {}, "immediate": true, "conditional": false, "payment": true,
    });
    let response = crate::webauthn::authenticate(&page, &request);
    match response["status"].as_str() {
        Some("ok") => {}
        Some("error") => {
            let name = response["name"].as_str().unwrap_or("NotAllowedError").to_owned();
            return Err(JsError::dom_named(name, response["message"].as_str().unwrap_or_default().to_owned()));
        }
        // No authenticator can answer a confirmation nobody is waiting for.
        _ => return Err(not_allowed()),
    }
    let out = s.object();
    for key in ["id", "clientDataJSON", "authenticatorData", "signature", "attachment"] {
        out.set_atom(key, s.string(response[key].as_str().unwrap_or_default()))?;
    }
    out.set_atom("userHandle", response["userHandle"].as_str().map_or_else(|| s.null(), |handle| s.string(handle)))?;
    out.set_atom("extensions", s.object().value())?;
    crate::credentials::MODULE.helper(s, &page, "assertionCredential", &[out.value()])
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    crate::video_decoder::install_queue_tasks(s, &native)?;
    // active() -> whether the realm's document is fully active.
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    // policy(feature) -> whether the document's permissions policy lets it use `feature` (a refusal is reported).
    native.set_atom(
        "policy",
        s.function("policy", |s, _, a| {
            let page = crate::target::page_of(s)?;
            Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, &a.get(0).to_string()?)))
        })?
        .value(),
    )?;
    // check() -> why show() may not go on ('inactive', 'policy', 'hidden', 'activation'), '' if it may.
    native.set_atom(
        "check",
        s.function("check", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.string(refusal(s, &page)))
        })?
        .value(),
    )?;
    // claim() -> the same codes after checking again; then it spends the user activation and answers 'showing'
    // when the top-level page's payment sheet is taken, '' when this document took it.
    native.set_atom(
        "claim",
        s.function("claim", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let code = refusal(s, &page);
            if !code.is_empty() {
                return Ok(s.string(code));
            }
            // HTML "consume user activation" comes before the "payment request is showing" check.
            if page.has_transient_activation() {
                page.consume_transient_activation();
            } else {
                page.consume_delegated_payment();
            }
            if !claim_sheet(&page) {
                return Ok(s.string("showing"));
            }
            Ok(s.string(""))
        })?
        .value(),
    )?;
    // release() gives this document's payment sheet back.
    native.set_atom(
        "release",
        s.function("release", |s, _, _| {
            let page = crate::target::page_of(s)?;
            release_document(&page);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // spcMode() -> the context's SPC transaction mode.
    native.set_atom(
        "spcMode",
        s.function("spcMode", |s, _, _| {
            let services = crate::target::page_of(s)?.context_services();
            Ok(s.string(payment_ctx(&services).spc_mode.get().as_str()))
        })?
        .value(),
    )?;
    // hasCredential(rpId, credentialIds) -> whether an authenticator holds a payment credential of `rpId`
    // that one of the IDs names (SPC "steps to check if a payment can be made").
    native.set_atom(
        "hasCredential",
        s.function("hasCredential", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let rp_id = text(a.get(0), 1024, "rpId")?;
            let ids = byte_strings(s, a.get(1), "credentialIds")?;
            Ok(s.boolean(crate::webauthn::has_payment_credential(&page, &rp_id, &ids)))
        })?
        .value(),
    )?;
    native.set_atom("spcAssert", s.function("spcAssert", |s, _, a| spc_assert(s, &a))?.value())?;
    native.set_atom("fetchManifests", s.function("fetchManifests", |s, _, a| fetch_manifests(s, &a))?.value())?;
    Ok(native)
}

// ---- Payment Method Manifest fetching (https://w3c.github.io/payment-method-manifest/) --------

/// Parses RFC 8288 `Link` headers and returns the first target URL whose `rel` parameter contains
/// `payment-method-manifest` (ASCII case-insensitive), resolved against `base` and restricted to `https:`.
fn parse_pmm_link_header(headers: &HeaderMap, base: &Url) -> Option<Url> {
    for raw in headers.get_all(header::LINK) {
        let Ok(s) = raw.to_str() else { continue };
        for entry in split_link_entries(s) {
            let entry = entry.trim();
            let Some(rest) = entry.strip_prefix('<') else { continue };
            let Some((target, params)) = rest.split_once('>') else { continue };
            let mut is_pmm = false;
            for param in split_link_params(params) {
                let param = param.trim();
                let Some((k, v)) = param.split_once('=') else { continue };
                if k.trim().eq_ignore_ascii_case("rel") {
                    let v = v.trim();
                    let unquoted = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
                    if unquoted.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("payment-method-manifest")) {
                        is_pmm = true;
                        break;
                    }
                }
            }
            if is_pmm {
                if let Ok(resolved) = base.join(target.trim()) {
                    if resolved.scheme() == "https" {
                        return Some(resolved);
                    }
                }
                return None;
            }
        }
    }
    None
}

fn split_link_entries(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_angle = false;
    let mut in_quote = false;
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quote => escaped = true,
            b'"' if !in_angle => in_quote = !in_quote,
            b'<' if !in_quote => in_angle = true,
            b'>' if !in_quote => in_angle = false,
            b',' if !in_angle && !in_quote => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn split_link_params(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_quote = false;
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quote => escaped = true,
            b'"' => in_quote = !in_quote,
            b';' if !in_quote => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn pmm_request(url: Url, method: Method) -> Request {
    let mut req = Request::get(url, Destination::Fetch);
    req.method = method;
    req.redirect = RedirectMode::Manual;
    req.credentials = Credentials::Omit;
    req.mode = RequestMode::NoCors;
    req.cache = CacheMode::NoStore;
    req.max_body = Some(1024 * 1024);
    req
}

fn fetch_pmi(net: NetClient, url: Url, hops: usize, on_done: Box<dyn FnOnce() + Send>) {
    let req = pmm_request(url.clone(), Method::HEAD);
    let mut status = 0u16;
    let mut location: Option<String> = None;
    let mut pmm_url: Option<Url> = None;
    let mut done_cb = Some(on_done);
    let net2 = net.clone();
    net.fetch(
        req,
        Box::new(move |event| match event {
            ResponseEvent::EarlyHints { .. } | ResponseEvent::Data(_) | ResponseEvent::Redirect { .. } => {}
            ResponseEvent::Response(h) => {
                status = h.status.as_u16();
                location = h.headers.get(header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_owned);
                pmm_url = parse_pmm_link_header(&h.headers, &url);
            }
            ResponseEvent::Finished { .. } => {
                let Some(cb) = done_cb.take() else { return };
                if (300..400).contains(&status) {
                    if hops < 3 {
                        if let Some(next) = location.as_deref().and_then(|l| url.join(l.trim()).ok()) {
                            let same_site = pyro_net::cookies::partition_key(&url)
                                .is_some_and(|a| pyro_net::cookies::partition_key(&next).is_some_and(|b| a == b));
                            if next.scheme() == "https" && same_site {
                                fetch_pmi(net2.clone(), next, hops + 1, cb);
                                return;
                            }
                        }
                    }
                    cb();
                } else if (200..300).contains(&status) {
                    if let Some(manifest) = pmm_url.take() {
                        fetch_pmm(net2.clone(), manifest, url.clone(), cb);
                    } else {
                        cb();
                    }
                } else {
                    cb();
                }
            }
            ResponseEvent::Failed(_) => {
                if let Some(cb) = done_cb.take() {
                    cb();
                }
            }
        }),
    );
}

fn fetch_pmm(net: NetClient, pmm_url: Url, pmi_url: Url, on_done: Box<dyn FnOnce() + Send>) {
    let mut req = pmm_request(pmm_url.clone(), Method::GET);
    req.referrer = Some(pmi_url);
    let mut status = 0u16;
    let mut body = Vec::new();
    let mut done_cb = Some(on_done);
    let net2 = net.clone();
    net.fetch(
        req,
        Box::new(move |event| match event {
            ResponseEvent::EarlyHints { .. } | ResponseEvent::Redirect { .. } => {}
            ResponseEvent::Response(h) => {
                status = h.status.as_u16();
            }
            ResponseEvent::Data(bytes) => {
                if body.len() + bytes.len() <= 1024 * 1024 {
                    body.extend_from_slice(&bytes);
                }
            }
            ResponseEvent::Finished { .. } => {
                let Some(cb) = done_cb.take() else { return };
                if status != 200 {
                    cb();
                    return;
                }
                let Ok(Json::Object(map)) = serde_json::from_slice::<Json>(&body) else {
                    cb();
                    return;
                };
                if let Some(origins_val) = map.get("supported_origins") {
                    let Some(arr) = origins_val.as_array() else {
                        cb();
                        return;
                    };
                    if arr.is_empty() {
                        cb();
                        return;
                    }
                    for item in arr {
                        let Some(s) = item.as_str() else {
                            cb();
                            return;
                        };
                        let Ok(u) = Url::parse(s) else {
                            cb();
                            return;
                        };
                        let rest = s.strip_prefix("https://");
                        let valid_origin = u.scheme() == "https"
                            && u.username().is_empty()
                            && u.password().is_none()
                            && u.query().is_none()
                            && u.fragment().is_none()
                            && rest.is_some_and(|r| !r.contains('/') && !r.contains('?') && !r.contains('#'));
                        if !valid_origin {
                            cb();
                            return;
                        }
                    }
                }
                let Some(apps_val) = map.get("default_applications") else {
                    cb();
                    return;
                };
                let Some(arr) = apps_val.as_array() else {
                    cb();
                    return;
                };
                let mut unique = Vec::new();
                for item in arr {
                    let Some(s) = item.as_str() else {
                        cb();
                        return;
                    };
                    let Ok(resolved) = pmm_url.join(s) else {
                        cb();
                        return;
                    };
                    if resolved.scheme() != "https" {
                        cb();
                        return;
                    }
                    if !unique.iter().any(|u: &Url| u.as_str() == resolved.as_str()) {
                        unique.push(resolved);
                    }
                }
                if unique.is_empty() {
                    cb();
                    return;
                }
                let remaining = Arc::new(AtomicUsize::new(unique.len()));
                let shared_cb = Arc::new(Mutex::new(Some(cb)));
                for wam_url in unique {
                    let req = pmm_request(wam_url, Method::GET);
                    let remaining = remaining.clone();
                    let shared_cb = shared_cb.clone();
                    let mut finished = false;
                    net2.fetch(
                        req,
                        Box::new(move |event| match event {
                            ResponseEvent::Finished { .. } | ResponseEvent::Failed(_) => {
                                if finished {
                                    return;
                                }
                                finished = true;
                                if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                                    if let Some(cb) = shared_cb.lock().unwrap().take() {
                                        cb();
                                    }
                                }
                            }
                            _ => {}
                        }),
                    );
                }
            }
            ResponseEvent::Failed(_) => {
                if let Some(cb) = done_cb.take() {
                    cb();
                }
            }
        }),
    );
}

static NEXT_MANIFEST_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static PENDING_MANIFESTS: RefCell<HashMap<u64, (WeakRealm, Persistent)>> = RefCell::new(HashMap::new());
}

fn complete_manifest_fetch(id: u64) {
    let entry = PENDING_MANIFESTS.with(|m| m.borrow_mut().remove(&id));
    let Some((realm, cb_root)) = entry else { return };
    let Some(realm) = realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    if let Some(f) = cb_root.get(&s).as_object() {
        let _ = f.call(None, &[]);
    }
}

fn fetch_manifests<'s>(s: &Scope<'s>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let cb_val = a.get(1);
    let Some(cb_fn) = cb_val.as_object() else {
        return Ok(s.undefined());
    };
    let mut urls = Vec::new();
    if let Some(arr) = a.get(0).as_object() {
        let len = crate::util::to_u32(arr.get_atom("length")?)? as usize;
        for i in 0..len {
            if let Some(raw) = arr.get_index(i as u32)?.as_string() {
                if let Ok(u) = Url::parse(&raw) {
                    if u.scheme() == "https" {
                        urls.push(u);
                    }
                }
            }
        }
    }
    let net = page.net.borrow().clone();
    let (Some(net), Some(poster)) = (net, page.remote_poster()) else {
        let _ = cb_fn.call(None, &[]);
        return Ok(s.undefined());
    };
    if urls.is_empty() {
        let _ = cb_fn.call(None, &[]);
        return Ok(s.undefined());
    }
    let id = NEXT_MANIFEST_ID.fetch_add(1, Ordering::Relaxed);
    PENDING_MANIFESTS.with(|m| m.borrow_mut().insert(id, (s.realm().downgrade(), Persistent::new(s, cb_val))));
    let remaining = Arc::new(AtomicUsize::new(urls.len()));
    let finish_fn: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>> = Arc::new(Mutex::new(Some(Box::new(move || {
        poster(Box::new(move || complete_manifest_fetch(id)));
    }))));
    for url in urls {
        let remaining = remaining.clone();
        let finish_fn = finish_fn.clone();
        fetch_pmi(
            net.clone(),
            url,
            0,
            Box::new(move || {
                if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                    if let Some(f) = finish_fn.lock().unwrap().take() {
                        f();
                    }
                }
            }),
        );
    }
    Ok(s.undefined())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_modes_are_the_automation_modes() {
        let services = ContextServices::default();
        assert_eq!(payment_ctx(&services).spc_mode.get(), SpcMode::None);
        for (name, mode) in [
            ("autoAccept", SpcMode::AutoAccept),
            ("autoChooseToAuthAnotherWay", SpcMode::AutoChooseToAuthAnotherWay),
            ("autoReject", SpcMode::AutoReject),
            ("autoOptOut", SpcMode::AutoOptOut),
            ("none", SpcMode::None),
        ] {
            assert!(services.set_spc_transaction_mode(name));
            assert_eq!(payment_ctx(&services).spc_mode.get(), mode);
            assert_eq!(mode.as_str(), name);
        }
        // A name that is no mode changes nothing.
        assert!(services.set_spc_transaction_mode("autoAccept"));
        assert!(!services.set_spc_transaction_mode("autoaccept"));
        assert_eq!(payment_ctx(&services).spc_mode.get(), SpcMode::AutoAccept);
    }

    #[test]
    fn the_confirmations_fields_are_checked_where_the_browser_signs_them() {
        for value in ["0", "0.01", "1234567.890"] {
            assert!(decimal(value), "{value}");
        }
        for value in ["", "-1", "1.", ".5", "1.2.3", "1e3", " 1", "1 ", "+1", "\u{661}"] {
            assert!(!decimal(value), "{value}");
        }
        assert!(valid_domain("web-platform.test") && valid_domain("a.b.example") && valid_domain("localhost"));
        for name in ["", "has space.example", "127.0.0.1", "example.com:443", "a..b", "-a.example", "example.com/path", "[::1]"] {
            assert!(!valid_domain(name), "{name}");
        }
        assert!(image_url("") && image_url("https://example.test/i.png") && image_url("data:image/png;base64,AAAA"));
        assert!(!image_url("http://example.test/i.png") && !image_url("javascript:1") && !image_url("thisisnotaurl"));
    }
}
