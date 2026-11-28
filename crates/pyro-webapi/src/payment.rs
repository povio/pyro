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

use pyro_js::{ClassDef, JsClass, JsResult, Object, Scope};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::navigator_extras::ContextServices;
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

/// The document is gone: it no longer holds the "payment request is showing" flag (its payment sheet
/// went with it). Also a payment request's end.
pub(crate) fn release_document(page: &crate::page::PageDom) {
    let services = page.context_services();
    if services.payment_showing.get() == page.id() {
        services.payment_showing.set(0);
    }
}

impl ContextServices {
    /// `Page.setSPCTransactionMode`: the mode every document of the context's pages gets for its next
    /// SPC transaction. False for a name that is no mode (nothing changes).
    pub fn set_spc_transaction_mode(&self, mode: &str) -> bool {
        match SpcMode::parse(mode) {
            Some(mode) => {
                self.spc_mode.set(mode);
                true
            }
            None => false,
        }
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
    // origins() -> JSON {origin, top, same}: the document's origin (null when opaque), the top-level document's,
    // and whether the document is same-origin with its ancestors (the client data's `crossOrigin` is the opposite).
    native.set_atom(
        "origins",
        s.function("origins", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let origin = crate::storage::tuple_origin(s, &page);
            let top = page.hooks().and_then(|h| h.top_level_origin()).or_else(|| origin.clone());
            let same = crate::credentials::same_origin_with_ancestors(&page, origin.as_deref());
            Ok(s.string(&serde_json::json!({ "origin": origin, "top": top, "same": same }).to_string()))
        })?
        .value(),
    )?;
    // spcMode() -> the context's SPC transaction mode.
    native.set_atom(
        "spcMode",
        s.function("spcMode", |s, _, _| {
            let services = crate::target::page_of(s)?.context_services();
            Ok(s.string(services.spc_mode.get().as_str()))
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
            let page = crate::target::page_of(s)?;
            release_document(&page);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // hasCredential(rpId, idsJson) -> whether an authenticator holds a payment credential of `rpId` that one
    // of the base64url IDs in `idsJson` names (SPC "steps to check if a payment can be made").
    native.set_atom(
        "hasCredential",
        s.function("hasCredential", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let ids: Vec<String> = serde_json::from_str(&a.get(1).to_string()?).unwrap_or_default();
            Ok(s.boolean(crate::webauthn::has_payment_credential(&page, &a.get(0).to_string()?, &ids)))
        })?
        .value(),
    )?;
    // spcGet(clientData, rpId, ids, timeout, signal) -> Promise<PublicKeyCredential>: the assertion of the
    // context's virtual authenticators over `clientData`, made by the credentials module (credentials.js).
    native.set_atom(
        "spcGet",
        s.function("spcGet", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let args: Vec<pyro_js::Value<'_>> = (0..a.len()).map(|i| a.get(i)).collect();
            crate::credentials::MODULE.helper(s, &page, "spcGet", &args)
        })?
        .value(),
    )?;
    Ok(native)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_modes_are_the_automation_modes() {
        let services = ContextServices::default();
        assert_eq!(services.spc_mode.get(), SpcMode::None);
        for (name, mode) in [
            ("autoAccept", SpcMode::AutoAccept),
            ("autoChooseToAuthAnotherWay", SpcMode::AutoChooseToAuthAnotherWay),
            ("autoReject", SpcMode::AutoReject),
            ("autoOptOut", SpcMode::AutoOptOut),
            ("none", SpcMode::None),
        ] {
            assert!(services.set_spc_transaction_mode(name));
            assert_eq!(services.spc_mode.get(), mode);
            assert_eq!(mode.as_str(), name);
        }
        // A name that is no mode changes nothing.
        assert!(services.set_spc_transaction_mode("autoAccept"));
        assert!(!services.set_spc_transaction_mode("autoaccept"));
        assert_eq!(services.spc_mode.get(), SpcMode::AutoAccept);
    }
}
