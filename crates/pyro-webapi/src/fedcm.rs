//! Federated Credential Management (https://w3c-fedid.github.io/FedCM/).
//!
//! **Where the trust is.** Everything that handles what an identity provider says, or decides whether the
//! user is signed in, runs here, in Rust, and never as script of the page: the requests to the IdP (the
//! well-known file, config, accounts, client metadata, ID assertion and disconnect endpoints) are made with
//! the destination `webidentity`, with the origin, credentials mode, headers and body each endpoint kind
//! has ([`fetch`] derives them; a caller names only the kind and the URL), their responses are parsed
//! here (no IdP response body is ever a value in the page's realm, except the token the specification
//! hands to the site at the end), the Content Security Policy and same-origin checks, the login status,
//! the connected accounts, the auto re-authentication decision, the cooldowns and the rejection delay and
//! its randomness are decided here (`fedcm_flow.rs`). `fedcm.js` is the IDL surface only: it converts the
//! arguments into a plain request, hands it to this module with one callback, and builds the objects
//! (`IdentityCredential`, `IdentityCredentialError`, promises) from the values the callback gets.
//!
//! The dialog's user is the automation: a dialog is shown to the `FedCm` CDP domain (`dialogShown`) and
//! waits for its answer (`selectAccount`, `clickDialogButton`, `dismissDialog`), WebDriver's FedCM commands.
//! With no `FedCm` session listening there is no one to answer: the request ends as a dismissal.
//!
//! `[SecureContext]` (`crate::secure_context`).

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pyro_js::{JsError, JsResult, Object, Persistent, Scope, Value};
use pyro_net::http::{header, HeaderValue, Method};
use pyro_net::{Credentials, Destination, RedirectMode, Request, RequestMode, ResponseEvent, Url};
use rustc_hash::FxHashMap;
use serde_json::{json, Value as Json};

use crate::fedcm_flow::Task;
use crate::lazy_module::LazyModule;
use crate::navigator_extras::ContextServices;
use crate::page::{FrameContainer, PageDom};

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpFedcm",
    source: include_str!("fedcm.js"),
    url: "pyro://internal/fedcm.js",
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
    interface!("IdentityProvider", "IdentityCredentialError", "NavigatorLogin");
}

/// `navigator.login`: the realm's `NavigatorLogin` in a secure context.
pub(crate) fn login<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("login")
}

/// How long the user's declining a site's request keeps FedCM from it (the specification's cooldown).
pub(crate) const COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// How long after an auto re-authentication the next one for the same site waits (Chrome's 10 minutes).
pub(crate) const AUTO_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// The largest response a FedCM endpoint may send.
const MAX_BODY: usize = 1 << 20;
/// What a context remembers of connected accounts and of login status; the oldest entry goes when it is full
/// (an entry that is gone is "not connected" / "not logged in": the closed way).
const MAX_APPROVED: usize = 4096;
const MAX_LOGIN: usize = 1024;

/// The answer of the automation to a dialog.
pub(crate) enum Answer {
    Select(usize),
    Button(String),
    /// The user closed the dialog (`cooldown`: the dismissal starts the site's cooldown).
    Dismiss { cooldown: bool },
}

/// The window a request opened at an IdP's URL answered.
pub(crate) enum Closed {
    /// `IdentityProvider.close()`.
    Close,
    /// `IdentityProvider.resolve(token, {accountId})`: the token as JSON text.
    Resolve { token: String, account_id: Option<String> },
    /// Another window or the request's end took its place.
    Replaced,
}

struct Dialog {
    id: String,
    /// The `FedCm.dialogShown` parameters (what a selection is checked against).
    shown: Json,
    page: Weak<PageDom>,
    cont: Option<Box<dyn FnOnce(Answer)>>,
}

pub(crate) struct Continuation {
    pub(crate) task: u64,
    pub(crate) url: String,
    pub(crate) idp_origin: String,
    pub(crate) page: Weak<PageDom>,
    pub(crate) cont: Option<Box<dyn FnOnce(Closed)>>,
}

pub(crate) struct Pending {
    pub(crate) id: u64,
    pub(crate) active: bool,
    pub(crate) task: Weak<Task>,
}

struct Approved {
    rp: String,
    idp: String,
    account: String,
    /// The user may be signed in again without asking (cleared by `preventSilentAccess()`).
    silent: bool,
}

/// What a browser context remembers for FedCM.
#[derive(Default)]
pub(crate) struct State {
    /// Login status by IdP origin (`true`: logged in), oldest first. An origin that never said is not logged in.
    login: Vec<(String, bool)>,
    /// The accounts the user connected to a site, oldest first.
    approved: Vec<Approved>,
    /// RP origins and when the cooldown after the user's declining ends.
    cooldown: Vec<(String, Instant)>,
    /// RP origins and when the next auto re-authentication may happen.
    auto_cooldown: Vec<(String, Instant)>,
    /// `FedCm.enable { disableRejectionDelay }`: the automation turned the rejection delay off.
    delay_disabled: bool,
    /// A `FedCm` CDP session is enabled: someone can answer a dialog, and only then are events kept.
    pub(crate) listening: bool,
    seq: u64,
    /// The dialog a top-level page shows, by its page id.
    dialogs: FxHashMap<u64, Dialog>,
    /// The window a top-level page's request waits for.
    pub(crate) continuations: FxHashMap<u64, Continuation>,
    /// The request a top-level page has in flight.
    pub(crate) pending: FxHashMap<u64, Pending>,
    /// Top-level pages with a disconnect in flight.
    pub(crate) disconnecting: Vec<u64>,
    /// `FedCm.*` events (method, params) the CDP layer has yet to deliver.
    events: Vec<(&'static str, Json)>,
}

impl State {
    pub(crate) fn logged_in(&self, origin: &str) -> bool {
        self.login.iter().any(|(o, v)| o == origin && *v)
    }

    pub(crate) fn set_login(&mut self, origin: &str, logged_in: bool) {
        self.login.retain(|(o, _)| o != origin);
        if self.login.len() >= MAX_LOGIN {
            self.login.remove(0);
        }
        self.login.push((origin.to_owned(), logged_in));
    }

    /// Whether the user connected `account` (any account: `None`) of `idp` to `rp`.
    pub(crate) fn approved(&self, rp: &str, idp: &str, account: Option<&str>) -> bool {
        self.approved.iter().any(|a| a.rp == rp && a.idp == idp && account.is_none_or(|id| id == a.account))
    }

    /// Whether the user may be signed in to `rp` again without asking.
    pub(crate) fn silent_ok(&self, rp: &str, idp: &str, account: &str) -> bool {
        self.approved.iter().any(|a| a.rp == rp && a.idp == idp && a.account == account && a.silent)
    }

    /// Whether any of `idps` has a connected account for `rp` that may sign in silently.
    pub(crate) fn silent_possible(&self, rp: &str, idps: &[String]) -> bool {
        self.approved.iter().any(|a| a.rp == rp && a.silent && idps.contains(&a.idp))
    }

    pub(crate) fn approve(&mut self, rp: &str, idp: &str, account: &str) {
        if let Some(a) = self.approved.iter_mut().find(|a| a.rp == rp && a.idp == idp && a.account == account) {
            a.silent = true;
            return;
        }
        if self.approved.len() >= MAX_APPROVED {
            self.approved.remove(0);
        }
        self.approved.push(Approved { rp: rp.to_owned(), idp: idp.to_owned(), account: account.to_owned(), silent: true });
    }

    pub(crate) fn forget(&mut self, rp: &str, idp: &str, account: &str) {
        self.approved.retain(|a| !(a.rp == rp && a.idp == idp && a.account == account));
    }

    /// `preventSilentAccess()` for `rp`: its connected accounts need the user again (until the user signs in).
    pub(crate) fn prevent_silent(&mut self, rp: &str) {
        for a in self.approved.iter_mut().filter(|a| a.rp == rp) {
            a.silent = false;
        }
    }

    pub(crate) fn in_cooldown(&mut self, rp: &str) -> bool {
        let now = Instant::now();
        self.cooldown.retain(|(_, until)| *until > now);
        self.cooldown.iter().any(|(r, _)| r == rp)
    }

    pub(crate) fn start_cooldown(&mut self, rp: &str) {
        Self::timer(&mut self.cooldown, rp, COOLDOWN);
    }

    pub(crate) fn auto_blocked(&mut self, rp: &str) -> bool {
        let now = Instant::now();
        self.auto_cooldown.retain(|(_, until)| *until > now);
        self.auto_cooldown.iter().any(|(r, _)| r == rp)
    }

    pub(crate) fn note_auto(&mut self, rp: &str) {
        Self::timer(&mut self.auto_cooldown, rp, AUTO_COOLDOWN);
    }

    fn timer(list: &mut Vec<(String, Instant)>, rp: &str, wait: Duration) {
        list.retain(|(r, _)| r != rp);
        if list.len() >= MAX_LOGIN {
            list.remove(0);
        }
        list.push((rp.to_owned(), Instant::now() + wait));
    }

    /// How long a rejection the user saw no reason for waits: the specification's delay, which keeps a site
    /// from timing how far a request got; none when the automation turned it off.
    pub(crate) fn rejection_delay(&self) -> Duration {
        if self.delay_disabled {
            return Duration::ZERO;
        }
        Duration::from_millis(1000 + getrandom::u64().unwrap_or(0) % 2000)
    }

    /// Keeps an event for the CDP sessions that listen (none: nothing piles up).
    fn event(&mut self, method: &'static str, params: Json) {
        if self.listening {
            self.events.push((method, params));
        }
    }

    /// Shows a dialog of the top-level page `top`; the one it showed is closed (its answer is a dismissal that
    /// starts no cooldown). Returns the new dialog's id and the closed one's waiter.
    pub(crate) fn show(
        &mut self,
        top: u64,
        mut info: Json,
        page: Weak<PageDom>,
        cont: Box<dyn FnOnce(Answer)>,
    ) -> (String, Option<(Weak<PageDom>, Box<dyn FnOnce(Answer)>)>) {
        let mut replaced = None;
        if let Some(mut previous) = self.dialogs.remove(&top) {
            self.event("dialogClosed", json!({ "dialogId": previous.id }));
            replaced = previous.cont.take().map(|c| (previous.page.clone(), c));
        }
        self.seq += 1;
        let id = self.seq.to_string();
        if let Some(object) = info.as_object_mut() {
            object.insert("dialogId".to_owned(), Json::String(id.clone()));
        }
        self.event("dialogShown", info.clone());
        self.dialogs.insert(top, Dialog { id: id.clone(), shown: info, page, cont: Some(cont) });
        (id, replaced)
    }

    /// The flow closes its dialog (it settled, was aborted, or was replaced).
    pub(crate) fn close_dialog(&mut self, top: u64, id: &str) {
        if self.dialogs.get(&top).is_some_and(|d| d.id == id) {
            self.dialogs.remove(&top);
            self.event("dialogClosed", json!({ "dialogId": id }));
        }
    }

    /// The automation answers dialog `id`: the dialog is over and its waiter is handed back.
    fn take_dialog(&mut self, id: &str, index: Option<u64>) -> Result<(Weak<PageDom>, Box<dyn FnOnce(Answer)>), String> {
        let Some((&top, dialog)) = self.dialogs.iter().find(|(_, d)| d.id == id) else {
            return Err(format!("No dialog with id {id} is showing"));
        };
        if let Some(index) = index {
            let accounts = dialog.shown["accounts"].as_array().map_or(0, Vec::len);
            if dialog.shown["dialogType"] != "AccountChooser" || index >= accounts as u64 {
                return Err("The dialog has no such account to select".to_owned());
            }
        }
        let Some(mut dialog) = self.dialogs.remove(&top) else { return Err("The dialog is gone".to_owned()) };
        self.event("dialogClosed", json!({ "dialogId": id }));
        match dialog.cont.take() {
            Some(cont) => Ok((dialog.page, cont)),
            None => Err("The dialog was answered".to_owned()),
        }
    }

    /// Opens the continuation of a request: the window at `url` it waits for; the one the page had gets `Replaced`.
    pub(crate) fn expect_window(&mut self, top: u64, c: Continuation) -> Option<(Weak<PageDom>, Box<dyn FnOnce(Closed)>)> {
        let previous = self.continuations.insert(top, c);
        previous.and_then(|mut p| p.cont.take().map(|cont| (p.page, cont)))
    }
}

/// Runs `task` as a task of `page` (nothing when the page is gone).
pub(crate) fn run_on(page: &Weak<PageDom>, task: Box<dyn FnOnce()>) {
    if let Some(page) = page.upgrade() {
        page.post_task(task);
    }
}

impl ContextServices {
    /// A `FedCm.<method>` command (CDP; WebDriver's FedCM extension commands).
    pub fn fedcm_command(&self, method: &str, params: &Json) -> Result<Json, String> {
        let mut state = self.fedcm.borrow_mut();
        match method {
            "enable" => {
                state.listening = true;
                if let Some(disabled) = params["disableRejectionDelay"].as_bool() {
                    state.delay_disabled = disabled;
                }
                Ok(json!({}))
            }
            "disable" => {
                state.listening = false;
                state.delay_disabled = false;
                state.events.clear();
                Ok(json!({}))
            }
            "resetCooldown" => {
                state.cooldown.clear();
                state.auto_cooldown.clear();
                Ok(json!({}))
            }
            "selectAccount" | "clickDialogButton" | "dismissDialog" => {
                let id = params["dialogId"].as_str().ok_or("dialogId is required")?.to_owned();
                let (answer, index) = match method {
                    "selectAccount" => {
                        let index = params["accountIndex"].as_u64().ok_or("accountIndex is required")?;
                        (Answer::Select(index as usize), Some(index))
                    }
                    "clickDialogButton" => {
                        let button = params["dialogButton"].as_str().ok_or("dialogButton is required")?;
                        (Answer::Button(button.to_owned()), None)
                    }
                    // The user's own dismissal starts the cooldown, unless the automation says it does not.
                    _ => (Answer::Dismiss { cooldown: params["triggerCooldown"].as_bool().unwrap_or(true) }, None),
                };
                let (page, cont) = state.take_dialog(&id, index)?;
                drop(state);
                run_on(&page, Box::new(move || cont(answer)));
                Ok(json!({}))
            }
            "openUrl" => Err("This browser opens no FedCM windows".to_owned()),
            _ => Err(format!("Unknown FedCm method {method}")),
        }
    }

    /// The `FedCm.dialogShown` / `dialogClosed` events (method, params) raised since the last call.
    pub fn take_fedcm_events(&self) -> Vec<(&'static str, Json)> {
        std::mem::take(&mut self.fedcm.borrow_mut().events)
    }

    /// A response of `url` carried a `Set-Login` header: the origin's login status (FedCM "set the login status").
    pub fn fedcm_set_login(&self, url: &Url, value: &str) {
        if !pyro_net::is_potentially_trustworthy_url(url) {
            return;
        }
        let logged_in = match value.trim().to_ascii_lowercase().as_str() {
            "logged-in" => true,
            "logged-out" => false,
            _ => return,
        };
        self.fedcm.borrow_mut().set_login(&url.origin().ascii_serialization(), logged_in);
    }

    /// `navigator.credentials.preventSilentAccess()` for the site `rp`.
    pub(crate) fn fedcm_prevent_silent_access(&self, rp: &str) {
        self.fedcm.borrow_mut().prevent_silent(rp);
    }
}

// ---- the browser's requests to an identity provider

/// What a FedCM request is for; the kind decides the request's mode, credentials, origin and headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `/.well-known/web-identity` and the config file: anonymous, no cookies.
    Anonymous,
    /// The accounts endpoint: the user's cookies (`SameSite=None` only), no origin.
    Accounts,
    /// The client metadata endpoint: anonymous, naming the site in `Origin`.
    ClientMetadata,
    /// The ID assertion and disconnect endpoints: a CORS POST with the user's cookies from the site's origin.
    Post,
}

thread_local! {
    /// The requests in flight, by id: what runs when each ends (the network thread knows only the id).
    static FETCHES: RefCell<FxHashMap<u64, (Weak<PageDom>, Box<dyn FnOnce(Fetched)>)>> = RefCell::new(FxHashMap::default());
}
static NEXT_FETCH: AtomicU64 = AtomicU64::new(1);

/// This module's part of [`crate::thread_state::reset_thread`]: the requests of dropped pages go; one still held
/// names the static.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    FETCHES
        .with(|f| {
            let mut f = f.borrow_mut();
            f.retain(|_, (page, _)| page.strong_count() > 0);
            !f.is_empty()
        })
        .then_some("fedcm::FETCHES")
}

/// An answer: its status and body, or why there is none.
pub(crate) type Fetched = Result<(u16, String), String>;

fn finish_fetch(id: u64, result: Fetched) {
    let Some((_, cont)) = FETCHES.with(|f| f.borrow_mut().remove(&id)) else { return };
    cont(result);
}

/// The request of kind `kind` to `url` for the site `rp` of `task`'s page: everything but the URL and the body is
/// derived here, never taken from the caller. Mixed content, the document's Content Security Policy
/// (`connect-src`), and a response that is not an answer (a redirect, a body over 1 MiB) end it as an error.
pub(crate) fn fetch(task: &Rc<Task>, kind: Kind, url: &Url, body: Option<String>, cont: Box<dyn FnOnce(Fetched)>) {
    let Some(page) = task.page.upgrade() else { return };
    let weak = task.page.clone();
    if !pyro_net::is_potentially_trustworthy_url(url) {
        page.post_task(Box::new(move || cont(Err("not a secure URL".to_owned()))));
        return;
    }
    let check = pyro_net::csp::CspRequest::new(url.clone(), pyro_net::csp::RequestDest::Empty);
    if crate::csp::check_request(&page, check, None).is_err() {
        page.post_task(Box::new(move || cont(Err("blocked by Content Security Policy".to_owned()))));
        return;
    }
    let net = page.net.borrow().clone();
    let (Some(net), Some(poster)) = (net, page.remote_poster()) else {
        page.post_task(Box::new(move || cont(Err("the page has no network".to_owned()))));
        return;
    };
    let mut request = Request::get(url.clone(), Destination::WebIdentity);
    request.redirect = RedirectMode::Error;
    request.cache = pyro_net::CacheMode::NoStore;
    // FedCM requests are cross-site whoever the IdP is: only `SameSite=None` cookies go with them.
    request.cross_site_ancestor = true;
    request.max_body = Some(MAX_BODY);
    request.headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    // The request's origin "null" is the network layer's anonymous one: `Sec-Fetch-Site: cross-site`, no `Origin`.
    request.origin = Some("null".to_owned());
    match kind {
        Kind::Anonymous => request.credentials = Credentials::Omit,
        Kind::Accounts => {
            request.credentials = Credentials::Include;
            // An IdP of the site's own: its cookies are as much the site's (the site could ask for the accounts
            // itself, with them), so the request is a same-site one. Another IdP's gets only `SameSite=None` cookies.
            if Url::parse(&task.rp).is_ok_and(|rp| crate::fedcm_flow::same_site(&rp, url)) {
                request.origin = Some(task.rp.clone());
                request.cross_site_ancestor = false;
            }
        }
        Kind::ClientMetadata => {
            request.credentials = Credentials::Omit;
            if let Ok(origin) = HeaderValue::from_str(&task.rp) {
                request.headers.insert(header::ORIGIN, origin);
            }
        }
        Kind::Post => {
            request.method = Method::POST;
            request.mode = RequestMode::Cors;
            request.credentials = Credentials::Include;
            request.origin = Some(task.rp.clone());
            request.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-www-form-urlencoded"));
            request.body = Some(bytes::Bytes::from(body.unwrap_or_default()));
        }
    }
    let id = NEXT_FETCH.fetch_add(1, Ordering::Relaxed);
    FETCHES.with(|f| f.borrow_mut().insert(id, (weak, cont)));
    let mut head: Option<u16> = None;
    let mut received: Vec<u8> = Vec::new();
    let mut ended = false;
    net.fetch(
        request,
        Box::new(move |event| {
            if ended {
                return;
            }
            let result: Fetched = match event {
                ResponseEvent::Response(h) => {
                    head = Some(h.status.as_u16());
                    return;
                }
                ResponseEvent::Data(bytes) => {
                    if received.len() + bytes.len() > MAX_BODY {
                        Err("the response is too large".to_owned())
                    } else {
                        received.extend_from_slice(&bytes);
                        return;
                    }
                }
                ResponseEvent::Redirect { .. } => return,
                ResponseEvent::Finished { .. } => Ok((head.take().unwrap_or(0), String::from_utf8_lossy(&received).into_owned())),
                ResponseEvent::Failed(error) => Err(error.to_string()),
            };
            ended = true;
            poster(Box::new(move || finish_fetch(id, result)));
        }),
    );
}

// ---- natives (all the script of the page can ask for)

/// The document's top-level page: `(its page id, whether the document is it, the origin of the top-level
/// document (`None` when opaque))`.
pub(crate) fn top_of(s: &Scope<'_>, page: &Rc<PageDom>) -> (u64, bool, Option<String>) {
    let mut current = page.clone();
    // (Bounded: a frame tree is never this deep.)
    for _ in 0..64 {
        let parent = match current.container() {
            FrameContainer::Frame(parent, _) => parent,
            _ => break,
        };
        current = parent;
    }
    if Rc::ptr_eq(&current, page) {
        (current.id(), true, crate::storage::tuple_origin(s, page))
    } else {
        (current.id(), false, crate::credentials::document_origin(&current))
    }
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // get(requestJson, mediation, callback) -> handle: `navigator.credentials.get({identity})` past the argument
    // conversion. The JSON is the page's own request and is validated again; the callback gets what
    // `Task::settle` says.
    let get = s.function("get", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let request = a.get(0).to_string()?;
        let mediation = a.get(1).to_string()?;
        let id = crate::fedcm_flow::start_get(s, &page, &request, &mediation, Persistent::new(s, a.get(2)))?;
        Ok(s.number(id as f64))
    })?;
    native.set_atom("get", get.value())?;
    // abort(handle): the request ends as aborted (the callback tells the page to reject with the signal's reason).
    let abort = s.function("abort", |s, _, a| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::fedcm_flow::abort(s, &page, a.get(0).to_number()? as u64)))
    })?;
    native.set_atom("abort", abort.value())?;
    // disconnect(optionsJson, callback)
    let disconnect = s.function("disconnect", |s, _, a| {
        let page = crate::target::page_of(s)?;
        crate::fedcm_flow::start_disconnect(s, &page, &a.get(0).to_string()?, Persistent::new(s, a.get(1)))?;
        Ok(s.undefined())
    })?;
    native.set_atom("disconnect", disconnect.value())?;
    // userInfo(optionsJson, callback)
    let user_info = s.function("userInfo", |s, _, a| {
        let page = crate::target::page_of(s)?;
        crate::fedcm_flow::start_user_info(s, &page, &a.get(0).to_string()?, Persistent::new(s, a.get(1)))?;
        Ok(s.undefined())
    })?;
    native.set_atom("userInfo", user_info.value())?;
    // setStatus(loggedIn): `navigator.login.setStatus()` past the argument conversion.
    let set_status = s.function("setStatus", |s, _, a| {
        let page = crate::target::page_of(s)?;
        if !page.is_fully_active() {
            return Err(JsError::dom("InvalidStateError", "The document is not fully active."));
        }
        let (_, top_level, top_origin) = top_of(s, &page);
        let Some(origin) = crate::storage::tuple_origin(s, &page) else {
            return Err(JsError::dom("SecurityError", "The origin of the document is opaque."));
        };
        // Only the identity provider's own top-level document, or a frame of its origin in it, may say.
        if !top_level && top_origin.as_deref() != Some(origin.as_str()) {
            return Err(JsError::dom("NotAllowedError", "Only a top-level document or a frame of its origin sets the login status."));
        }
        page.context_services().fedcm.borrow_mut().set_login(&origin, a.get(0).to_bool());
        Ok(s.undefined())
    })?;
    native.set_atom("setStatus", set_status.value())?;
    // resolveContinuation(kind, tokenJson, accountId) -> whether this document is the window a request waits
    // for (the URL and origin it was opened at): the answer then goes to the request and the window closes.
    let resolve = s.function("resolveContinuation", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let kind = a.get(0).to_string()?;
        let token = a.get(1).to_string()?;
        let account = a.get(2);
        let account_id = if account.is_nullish() { None } else { Some(account.to_string()?) };
        Ok(s.boolean(crate::fedcm_flow::answer_window(s, &page, &kind, token, account_id)))
    })?;
    native.set_atom("resolveContinuation", resolve.value())?;
    // topLevel() -> whether this is the top-level document.
    let top_level = s.function("topLevel", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(top_of(s, &page).1))
    })?;
    native.set_atom("topLevel", top_level.value())?;
    Ok(native)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_status_is_bounded_and_forgets_the_oldest() {
        let mut state = State::default();
        assert!(!state.logged_in("https://idp.test"));
        state.set_login("https://idp.test", true);
        assert!(state.logged_in("https://idp.test"));
        state.set_login("https://idp.test", false);
        assert!(!state.logged_in("https://idp.test"));
        state.set_login("https://victim.test", true);
        for i in 0..MAX_LOGIN + 5 {
            state.set_login(&format!("https://a{i}.test"), true);
        }
        // A full table evicts: what is gone is "not logged in", never a stale yes.
        assert_eq!(state.login.len(), MAX_LOGIN);
        assert!(!state.logged_in("https://victim.test"));
        assert!(state.logged_in(&format!("https://a{}.test", MAX_LOGIN + 4)));
    }

    #[test]
    fn silent_access_fails_closed_when_the_table_is_full() {
        let mut state = State::default();
        let idps = vec!["https://idp.test".to_owned()];
        assert!(!state.silent_possible("https://rp.test", &idps));
        state.approve("https://rp.test", "https://idp.test", "1");
        assert!(state.approved("https://rp.test", "https://idp.test", Some("1")));
        assert!(state.approved("https://rp.test", "https://idp.test", None));
        assert!(!state.approved("https://other.test", "https://idp.test", None));
        assert!(state.silent_possible("https://rp.test", &idps));
        assert!(state.silent_ok("https://rp.test", "https://idp.test", "1"));
        // preventSilentAccess() is a property of the record: filling the table cannot lose it, only the record.
        state.prevent_silent("https://rp.test");
        assert!(!state.silent_possible("https://rp.test", &idps));
        for i in 0..MAX_APPROVED + 5 {
            state.approve(&format!("https://a{i}.test"), "https://idp.test", "1");
        }
        assert!(!state.silent_possible("https://rp.test", &idps));
        assert_eq!(state.approved.len(), MAX_APPROVED);
        // Signing in again makes it possible again.
        state.approve("https://rp.test", "https://idp.test", "1");
        assert!(state.silent_possible("https://rp.test", &idps));
        state.forget("https://rp.test", "https://idp.test", "1");
        assert!(!state.approved("https://rp.test", "https://idp.test", None));
    }

    #[test]
    fn cooldowns_follow_the_site_and_the_delay_obeys_the_automation() {
        let mut state = State::default();
        assert!(!state.in_cooldown("https://rp.test"));
        state.start_cooldown("https://rp.test");
        assert!(state.in_cooldown("https://rp.test"));
        assert!(!state.in_cooldown("https://other.test"));
        state.note_auto("https://rp.test");
        assert!(state.auto_blocked("https://rp.test"));
        assert!(!state.auto_blocked("https://other.test"));
        assert!(state.rejection_delay() >= Duration::from_millis(1000));
        state.delay_disabled = true;
        assert_eq!(state.rejection_delay(), Duration::ZERO);
    }
}
