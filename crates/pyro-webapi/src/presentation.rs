//! Presentation API, controlling user agent (`navigator.presentation`, `PresentationRequest`, ...): made in JS
//! (presentation.js), secure-context only (`secure_context.rs` removes the names from an insecure window). A
//! headless browser has no presentation display, so the module is the API's state machine with every display
//! availability false; the natives are the document facts the steps read.

use std::rc::Rc;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpPresentation",
    source: include_str!("presentation.js"),
    url: "pyro://internal/presentation.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "Presentation",
        "PresentationRequest",
        "PresentationAvailability",
        "PresentationConnection",
        "PresentationConnectionAvailableEvent",
        "PresentationConnectionCloseEvent",
        "PresentationReceiver",
        "PresentationConnectionList"
    );
}

/// `navigator.presentation`: the realm's `Presentation` ([SameObject], secure context only).
pub(crate) fn presentation<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("presentation")
}

/// The URL schemes headless Chrome's presentation providers take: web pages, Cast and DIAL.
const SUPPORTED_SCHEMES: &[&str] = &["http", "https", "cast", "cast-dial"];
/// The most URLs a request names; Chrome has no limit, a page naming more is not asking for displays.
const MAX_URLS: usize = 1000;

fn resolve_urls<'s>(s: &Scope<'s>, a: &pyro_js::Args<'s>) -> JsResult<u8> {
    let page = crate::target::page_of(s)?;
    // Step 2: the sandboxed presentation browsing context flag.
    if page.presentation_sandboxed() {
        return Ok(4);
    }
    if a.len() == 0 || a.len() > MAX_URLS {
        return Ok(3);
    }
    // Step 4: each URL against the document's base URL (taken here, not from script).
    let base = {
        let dom = page.dom.borrow();
        let base = dom.document_base_url(page.document()).ok().and_then(|b| pyro_net::Url::parse(b).ok());
        base
    };
    let mut urls = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        let raw = a.get(i).to_string()?;
        match base.as_ref().map_or_else(|| pyro_net::Url::parse(&raw), |b| b.join(&raw)) {
            Ok(url) => urls.push(url),
            Err(_) => return Ok(1),
        }
    }
    // URLs no provider handles are dropped first (Chrome: `ftp://` next to an `http:` URL is no mixed content), then
    // step 5, mixed content: in a secure context every URL left must be a priori authenticated, which an `http:` one
    // is only when its host is potentially trustworthy.
    urls.retain(|u| SUPPORTED_SCHEMES.contains(&u.scheme()));
    if urls.is_empty() {
        return Ok(3);
    }
    if crate::secure_context::secure(s, &page) && urls.iter().any(|u| u.scheme() == "http" && !pyro_net::is_potentially_trustworthy_url(u)) {
        return Ok(2);
    }
    Ok(0)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // active() -> whether the realm's document is fully active.
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    // activation() -> whether the document has transient user activation.
    let activation = s.function("activation", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation())))?;
    native.set_atom("activation", activation.value())?;
    // resolve(...urls) -> the verdict of "constructing a PresentationRequest" (Presentation API 6.2.1) for the URLs
    // the page gave, decided here and not in the module's script, which runs after the page's and so reads whatever
    // `URL` or `Array.prototype` the page left: 0 accepted, 1 a URL does not parse (SyntaxError), 2 an unauthenticated
    // URL in a secure context (SecurityError), 3 no supported URL or none given or too many (NotSupportedError),
    // 4 the sandboxed presentation browsing context flag (SecurityError).
    let resolve = s.function("resolve", |s, _, a| Ok(s.number(f64::from(resolve_urls(s, &a)?))))?;
    native.set_atom("resolve", resolve.value())?;
    Ok(native)
}
