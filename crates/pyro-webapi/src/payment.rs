//! The Payment Request API (`PaymentRequest`, `PaymentResponse`, `PaymentRequestUpdateEvent`,
//! `PaymentMethodChangeEvent`), made in JS (payment.js). What needs the engine is native: the document's
//! facts (fully active, transient activation, visibility, the `payment` permissions policy) and the
//! user agent's "payment request is showing" flag, held for the browser context.
//!
//! A headless browser has no payment handler and no payment sheet, so `show()` of a request no installed
//! handler can serve is rejected with `NotSupportedError`, as Chrome with no handlers does.
//! `[SecureContext]`: `crate::secure_context` removes the interfaces from an insecure window.

use pyro_js::{ClassDef, JsClass, JsResult, Object, Scope};

use crate::lazy_module::{lazy_globals, LazyModule};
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
    lazy_globals!(def, MODULE, "PaymentRequest", "PaymentResponse", "PaymentRequestUpdateEvent", "PaymentMethodChangeEvent");
}

/// The document is gone: it no longer holds the "payment request is showing" flag (its payment sheet
/// went with it). Also a payment request's end.
pub(crate) fn release_document(page: &crate::page::PageDom) {
    let services = page.context_services();
    if services.payment_showing.get() == page.id() {
        services.payment_showing.set(0);
    }
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    crate::video_decoder::install_queue_tasks(s, &native)?;
    // active() -> whether the realm's document is fully active.
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    // hidden() -> `document.visibilityState` is "hidden".
    native.set_atom("hidden", s.function("hidden", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_hidden())))?.value())?;
    // activation() -> transient user activation; consume() -> HTML "consume user activation".
    native.set_atom("activation", s.function("activation", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation())))?.value())?;
    native.set_atom(
        "consume",
        s.function("consume", |s, _, _| {
            crate::target::page_of(s)?.consume_transient_activation();
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // policy(feature) -> whether the document's permissions policy lets it use `feature` (a refusal is reported).
    native.set_atom(
        "policy",
        s.function("policy", |s, _, a| {
            let page = crate::target::page_of(s)?;
            Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, &a.get(0).to_string()?)))
        })?
        .value(),
    )?;
    // claim() -> whether this document took the user agent's "payment request is showing" flag (one payment
    // sheet at a time in the browser context, whichever frame shows it); release() gives it back.
    native.set_atom(
        "claim",
        s.function("claim", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let services = page.context_services();
            if services.payment_showing.get() != 0 {
                return Ok(s.boolean(false));
            }
            services.payment_showing.set(page.id());
            Ok(s.boolean(true))
        })?
        .value(),
    )?;
    native.set_atom(
        "release",
        s.function("release", |s, _, _| {
            release_document(&crate::target::page_of(s)?);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    Ok(native)
}
