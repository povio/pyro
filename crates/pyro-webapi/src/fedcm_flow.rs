//! The FedCM request flows (`navigator.credentials.get({identity})`, `IdentityCredential.disconnect()`,
//! `IdentityProvider.getUserInfo()`), as a state machine of continuations: each network answer, dialog answer
//! and window answer runs the next step as a task of the page. Nothing here is script: what the IdP says is
//! parsed by `serde_json`, kept in these structures and judged here; the page's callback is told only the
//! outcome (`Task::settle`): the token, for a request that ended in one.
//!
//! The steps of a `get`, in the specification's order: the checks that need no network, then for each
//! provider its login status, the well-known file (not for an IdP of the requesting site), the config, the
//! accounts; the "log in" dialog and the IdP's window when the user is logged in but has no account to show;
//! the client metadata (links of the disclosure); the account chooser or the auto re-authentication; the ID
//! assertion request; and its token, its `continue_on` window or its error.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pyro_js::{JsError, JsResult, Persistent, Scope, Value, WeakRealm};
use pyro_net::Url;
use rustc_hash::FxHashMap;
use serde_json::{json, Value as Json};

use crate::fedcm::{fetch, run_on, top_of, Answer, Closed, Continuation, Fetched, Kind, Pending};
use crate::page::{NavigationRequest, PageDom};

/// The fields the disclosure text can show: asking for none of them shows no disclosure.
const DEFAULT_FIELDS: [&str; 3] = ["name", "email", "picture"];
const MAX_PROVIDERS: usize = 10;
/// How many times the user may be sent to the IdP's login window in one request.
const MAX_LOGINS: u8 = 3;

static NEXT_TASK: AtomicU64 = AtomicU64::new(1);

/// What a request tells the page's callback when it ends.
pub(crate) enum Outcome {
    /// `get`: the token (JSON text, from the ID assertion or `IdentityProvider.resolve()`).
    Token { token: String, auto: bool, config_url: String },
    /// `disconnect`, `getUserInfo`: the result as JSON text.
    Json(String),
    /// A `DOMException` of this name.
    Dom { name: &'static str, message: String },
    /// An `IdentityCredentialError`.
    Credential { message: String, error: String, url: String },
    /// The page aborted the request.
    Abort,
}

/// A failure; `late` ones wait the rejection delay (the user saw no reason for them).
pub(crate) struct Fail {
    name: &'static str,
    message: String,
    late: bool,
}

fn net_fail(message: &str) -> Fail {
    Fail { name: "NetworkError", message: message.to_owned(), late: false }
}

fn late_fail(message: &str) -> Fail {
    Fail { name: "NetworkError", message: message.to_owned(), late: true }
}

/// One request of the page and what it needs to end: its page, realm and callback.
pub(crate) struct Task {
    pub(crate) id: u64,
    pub(crate) page: Weak<PageDom>,
    /// The page id of the top-level page it belongs to: dialogs, windows and the pending request are its.
    pub(crate) top: u64,
    realm: WeakRealm,
    /// The origin the requests are made for: the site's, or for `getUserInfo` the embedding site's.
    pub(crate) rp: String,
    done: Cell<bool>,
    callback: RefCell<Option<Persistent>>,
    dialog: RefCell<Option<String>>,
    window: Cell<bool>,
    disconnect: bool,
    /// When the request began and how long a rejection the user saw no reason for waits after that: the same
    /// whatever the request did before it failed (a logged-in user's round trips must not show in the time).
    started: Instant,
    delay: Duration,
}

impl Task {
    fn new(s: &Scope<'_>, page: &Rc<PageDom>, top: u64, rp: String, callback: Persistent, disconnect: bool) -> Rc<Task> {
        Rc::new(Task {
            id: NEXT_TASK.fetch_add(1, Ordering::Relaxed),
            page: Rc::downgrade(page),
            top,
            realm: s.realm().downgrade(),
            rp,
            done: Cell::new(false),
            callback: RefCell::new(Some(callback)),
            dialog: RefCell::new(None),
            window: Cell::new(false),
            disconnect,
            started: Instant::now(),
            delay: crate::fedcm::state(&page.context_services()).borrow().rejection_delay(),
        })
    }

    /// What is left of the rejection delay.
    fn delay_left(&self) -> Duration {
        self.delay.saturating_sub(self.started.elapsed())
    }

    pub(crate) fn is_done(&self) -> bool {
        self.done.get()
    }

    /// Ends the request: its dialog and window go, and the page's callback is told, as a task of the page.
    pub(crate) fn settle(self: &Rc<Self>, outcome: Outcome) {
        if self.done.replace(true) {
            return;
        }
        let Some(page) = self.page.upgrade() else { return };
        {
            let services = page.context_services();
            let fedcm = crate::fedcm::state(&services);
            let mut state = fedcm.borrow_mut();
            if let Some(id) = self.dialog.borrow_mut().take() {
                state.close_dialog(self.top, &id);
            }
            if self.window.get() && state.continuations.get(&self.top).is_some_and(|c| c.task == self.id) {
                state.continuations.remove(&self.top);
            }
            if state.pending.get(&self.top).is_some_and(|p| p.id == self.id) {
                state.pending.remove(&self.top);
            }
            if self.disconnect {
                state.disconnecting.retain(|t| *t != self.top);
            }
        }
        let Some(callback) = self.callback.borrow_mut().take() else { return };
        // Told as a task of the page, never inside the native call that started the request.
        let realm = self.realm.clone();
        page.post_task(Box::new(move || {
            let Some(realm) = realm.upgrade() else { return };
            let Ok(s) = realm.scope() else { return };
            let Some(f) = callback.get(&s).as_object() else { return };
            let json = |text: &str| s.parse_json(text).unwrap_or_else(|| s.null());
            let args: Vec<Value<'_>> = match &outcome {
                Outcome::Token { token, auto, config_url } => vec![s.number(0.0), json(token), s.boolean(*auto), s.string(config_url)],
                Outcome::Json(text) => vec![s.number(0.0), json(text)],
                Outcome::Dom { name, message } => vec![s.number(1.0), s.string(name), s.string(if *name == "NetworkError" { crate::fedcm::UNIFORM } else { message.as_str() })],
                Outcome::Credential { message, error, url } => vec![s.number(2.0), s.string(message), s.string(error), s.string(url)],
                Outcome::Abort => vec![s.number(3.0)],
            };
            if let Err(e) = f.call(None, &args) {
                s.report_exception(&e);
            }
        }));
    }

    /// Ends the request with a failure (after the rejection delay for a `late` one).
    pub(crate) fn fail(self: &Rc<Self>, f: Fail) {
        // Every `NetworkError` of a request says the same: what failed would tell the page what the user's login
        // status at the identity provider is. (`f.message` is for whoever debugs; the page does not get it.)
        let message = if f.name == "NetworkError" { crate::fedcm::UNIFORM.to_owned() } else { f.message };
        let outcome = Outcome::Dom { name: f.name, message };
        let Some(page) = self.page.upgrade() else { return };
        // A `NetworkError` always waits out the rejection delay, `late` or not: one that arrived sooner would say
        // the request got as far as the identity provider's answers, which only a logged-in user's does.
        if f.late || f.name == "NetworkError" {
            let left = self.delay_left();
            if !left.is_zero() {
                let task = self.clone();
                page.post_delayed_task(left, Box::new(move || task.settle(outcome)));
                return;
            }
        }
        self.settle(outcome);
    }
}

/// Shows a dialog for `task`. With `wait`, a dialog nobody can answer (no `FedCm` session listens) ends as a
/// dismissal after the rejection delay, so that an identity provider's login status is not an oracle with no
/// visible user interface. The dialog the page had is closed (a dismissal for its request).
fn ask(task: &Rc<Task>, info: Json, wait: bool, cont: Box<dyn FnOnce(Answer)>) {
    let Some(page) = task.page.upgrade() else { return };
    let guard = task.clone();
    let cont: Box<dyn FnOnce(Answer)> = Box::new(move |answer| {
        if !guard.is_done() {
            cont(answer);
        }
    });
    let services = page.context_services();
    let (id, replaced, listening) = {
        let fedcm = crate::fedcm::state(&services);
            let mut state = fedcm.borrow_mut();
        let (id, replaced) = state.show(task.top, info, task.page.clone(), cont);
        (id, replaced, state.listening)
    };
    if let Some((old_page, old)) = replaced {
        run_on(&old_page, Box::new(move || old(Answer::Dismiss { cooldown: false })));
    }
    *task.dialog.borrow_mut() = Some(id.clone());
    if wait && !listening {
        let weak = task.page.clone();
        page.post_delayed_task(
            task.delay_left(),
            Box::new(move || {
                if let Some(page) = weak.upgrade() {
                    let _ = page.context_services().fedcm_command("dismissDialog", &json!({ "dialogId": id, "triggerCooldown": false }));
                }
            }),
        );
    }
}

/// Opens the IdP's URL in a window of its own (no opener, no referrer): the login window and the window of
/// `continue_on`. `cont` runs when that window calls `IdentityProvider.close()` or `resolve()`.
fn open_window(task: &Rc<Task>, url: Url, idp_origin: String, cont: Box<dyn FnOnce(Closed)>) -> Result<(), Fail> {
    let Some(page) = task.page.upgrade() else { return Ok(()) };
    if page.popups_sandboxed() {
        return Err(net_fail("The document's sandbox does not allow opening windows."));
    }
    let guard = task.clone();
    let cont: Box<dyn FnOnce(Closed)> = Box::new(move |closed| {
        if !guard.is_done() {
            cont(closed);
        }
    });
    let replaced = crate::fedcm::state(&page.context_services()).borrow_mut().expect_window(
        task.top,
        Continuation { task: task.id, url: url.to_string(), idp_origin, page: task.page.clone(), cont: Some(cont) },
    );
    if let Some((old_page, old)) = replaced {
        run_on(&old_page, Box::new(move || old(Closed::Replaced)));
    }
    task.window.set(true);
    page.navigate(NavigationRequest {
        url: url.to_string(),
        target: Some("_blank".into()),
        method: "GET".into(),
        body: None,
        content_type: None,
        opener: false,
        popup: None,
        window_features: Default::default(),
        referrer_policy: Some(pyro_net::ReferrerPolicy::NoReferrer),
        source: None,
        form_entries: None,
        replace: false,
        user_initiated: false,
        creator_base_url: None,
    });
    Ok(())
}

/// A document of an IdP calls `IdentityProvider.close()` (`kind` "close") or `resolve()` ("resolve"): whether
/// it is the window a request of its context waits for, by the URL and origin it was opened at. The answer
/// goes to the request and the window closes.
pub(crate) fn answer_window(s: &Scope<'_>, page: &Rc<PageDom>, kind: &str, token: String, account_id: Option<String>) -> bool {
    // Only a top-level window (not a frame of one, nor the site's own page) can be the one a request opened.
    let (this_top, top_level, _) = top_of(s, page);
    if !top_level {
        return false;
    }
    let origin = crate::storage::tuple_origin(s, page);
    let document = page.document_url();
    let here = document.split('#').next().unwrap_or("").to_owned();
    let services = page.context_services();
    let taken = {
        let fedcm = crate::fedcm::state(&services);
            let mut state = fedcm.borrow_mut();
        let key = state
            .continuations
            .iter()
            .find(|(k, c)| **k != this_top && Some(c.idp_origin.as_str()) == origin.as_deref() && c.url.split('#').next() == Some(here.as_str()))
            .map(|(k, _)| *k);
        key.and_then(|k| state.continuations.remove(&k))
    };
    let Some(mut continuation) = taken else { return false };
    let closed = if kind == "resolve" { Closed::Resolve { token, account_id } } else { Closed::Close };
    if let Some(cont) = continuation.cont.take() {
        run_on(&continuation.page, Box::new(move || cont(closed)));
    }
    page.close_window();
    true
}

// ---- configuration and accounts of an identity provider

/// The IdP's config, its endpoints resolved.
pub(crate) struct Config {
    url: Url,
    origin: String,
    accounts: Option<Url>,
    assertion: Url,
    login: Url,
    metadata: Option<Url>,
    disconnect: Option<Url>,
    /// The IdP can log in another account (the chooser's "use other account" button).
    use_other: bool,
}

pub(crate) struct Account {
    id: String,
    email: String,
    name: String,
    given_name: String,
    picture: String,
    /// The clients the IdP says the user used before; `None`: the IdP does not say (the browser's record counts).
    approved_clients: Option<Vec<String>>,
    login_hints: Vec<String>,
    domain_hints: Vec<String>,
}

pub(crate) fn same_site(a: &Url, b: &Url) -> bool {
    if a.scheme() != b.scheme() {
        return false;
    }
    match (a.host(), b.host()) {
        (Some(url::Host::Domain(x)), Some(url::Host::Domain(y))) => {
            pyro_net::cookies::site_of(x) == pyro_net::cookies::site_of(y)
        }
        (Some(x), Some(y)) => x.to_owned() == y.to_owned(),
        _ => false,
    }
}

/// The IdP's well-known file: at the registrable domain of the config's host, over https, at its default port.
fn well_known_url(config: &Url) -> Option<Url> {
    match config.host()? {
        url::Host::Domain(host) if config.scheme() == "https" => {
            Url::parse(&format!("https://{}/.well-known/web-identity", pyro_net::cookies::site_of(host))).ok()
        }
        // An IdP with no registrable domain (an address, a loopback development server): its own origin.
        _ => config.join("/.well-known/web-identity").ok(),
    }
}

fn strings(v: &Json) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Json::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

fn parse_config(config: &Url, body: &str, allow_missing_accounts: bool) -> Result<Config, Fail> {
    let bad = |what: &str| late_fail(&format!("The config's {what} is not usable."));
    let Some(j) = serde_json::from_str::<Json>(body).ok().filter(Json::is_object) else {
        return Err(late_fail("The config file is not an object."));
    };
    let origin = config.origin();
    let endpoint = |key: &str, same_origin: bool| -> Result<Option<Url>, Fail> {
        let Some(v) = j.get(key) else { return Ok(None) };
        let Some(text) = v.as_str().filter(|t| !t.is_empty()) else { return Err(bad(key)) };
        let Ok(url) = config.join(text) else { return Err(bad(key)) };
        if !crate::fedcm::secure_idp(&url) || (same_origin && url.origin() != origin) {
            return Err(bad(key));
        }
        Ok(Some(url))
    };
    let accounts = endpoint("accounts_endpoint", true)?;
    let assertion = endpoint("id_assertion_endpoint", true)?;
    let login = endpoint("login_url", false)?;
    let metadata = endpoint("client_metadata_endpoint", true)?;
    let disconnect = endpoint("disconnect_endpoint", false)?;
    let (Some(assertion), Some(login)) = (assertion, login) else {
        return Err(late_fail("The config lacks a required endpoint."));
    };
    if accounts.is_none() && !allow_missing_accounts {
        return Err(late_fail("The config lacks a required endpoint."));
    }
    // The login window is the IdP's own: same site as the config.
    if !same_site(config, &login) {
        return Err(bad("login_url"));
    }
    let use_other = j.get("supports_use_other_account").and_then(Json::as_bool).unwrap_or(false);
    Ok(Config { url: config.clone(), origin: origin.ascii_serialization(), accounts, assertion, login, metadata, disconnect, use_other })
}

/// The config of the IdP at `config_url` (its well-known file asked first unless the IdP is the requesting site,
/// whom it could track anyway, or the caller says it is not needed).
fn load_config(task: &Rc<Task>, rp: &Url, config_url: &Url, skip_well_known: bool, done: Box<dyn FnOnce(Result<Rc<Config>, Fail>)>) {
    let fetch_config = {
        let task = task.clone();
        let config_url = config_url.clone();
        move |done: Box<dyn FnOnce(Result<Rc<Config>, Fail>)>| {
            let url = config_url.clone();
            let weak_page = task.page.clone();
            fetch(
                &task,
                Kind::Anonymous,
                &config_url,
                None,
                Box::new(move |r| match r {
                    Ok((200, body)) => {
                        let origin = url.origin().ascii_serialization();
                        let allow_missing = weak_page
                            .upgrade()
                            .is_some_and(|p| crate::fedcm::state(&p.context_services()).borrow().pushed_accounts(&origin).is_some());
                        done(parse_config(&url, &body, allow_missing).map(Rc::new));
                    }
                    _ => done(Err(late_fail("The config file is not available."))),
                }),
            );
        }
    };
    if skip_well_known || same_site(rp, config_url) {
        return fetch_config(done);
    }
    let Some(well_known) = well_known_url(config_url) else {
        return done(Err(late_fail("The identity provider has no registrable domain.")));
    };
    let wanted = config_url.clone();
    let wk_base = well_known.clone();
    fetch(
        task,
        Kind::Anonymous,
        &well_known,
        None,
        Box::new(move |r| {
            let parsed = match r {
                Ok((200, body)) => serde_json::from_str::<Json>(&body).ok(),
                _ => None,
            };
            let listed = parsed
                .as_ref()
                .and_then(|j| j.get("provider_urls"))
                .map(|list| strings(list).iter().any(|u| Url::parse(u).is_ok_and(|u| u == wanted)))
                .unwrap_or(false);
            if listed {
                fetch_config(done);
                return;
            }
            let direct = parsed.as_ref().and_then(|j| {
                let accounts = j.get("accounts_endpoint").and_then(Json::as_str).filter(|s| !s.is_empty())?;
                let login = j.get("login_url").and_then(Json::as_str).filter(|s| !s.is_empty())?;
                Some((wk_base.join(accounts).ok()?, wk_base.join(login).ok()?))
            });
            if let Some((wk_accounts, wk_login)) = direct {
                fetch_config(Box::new(move |res| match res {
                    Ok(cfg) if cfg.accounts.as_ref() == Some(&wk_accounts) && cfg.login == wk_login => done(Ok(cfg)),
                    Ok(_) => done(Err(late_fail("The config URL is not in the identity provider's well-known file."))),
                    Err(e) => done(Err(e)),
                }));
            } else {
                done(Err(late_fail("The config URL is not in the identity provider's well-known file.")));
            }
        }),
    );
}

/// The accounts of the user at the IdP: `None` for an answer that is no list of accounts.
fn load_accounts(task: &Rc<Task>, cfg: &Config, done: Box<dyn FnOnce(Option<Vec<Account>>)>) {
    if let Some(page) = task.page.upgrade() {
        let pushed = crate::fedcm::state(&page.context_services())
            .borrow()
            .pushed_accounts(&cfg.origin)
            .map(|list| {
                list.iter()
                    .map(|a| Account {
                        id: a.id.clone(),
                        email: a.email.clone(),
                        name: a.name.clone(),
                        given_name: a.given_name.clone(),
                        picture: a.picture.clone(),
                        approved_clients: None,
                        login_hints: Vec::new(),
                        domain_hints: Vec::new(),
                    })
                    .collect::<Vec<_>>()
            });
        if let Some(list) = pushed {
            page.post_task(Box::new(move || done(Some(list))));
            return;
        }
    }
    let Some(accounts_url) = &cfg.accounts else {
        if let Some(page) = task.page.upgrade() {
            page.post_task(Box::new(move || done(None)));
        }
        return;
    };
    fetch(
        task,
        Kind::Accounts,
        accounts_url,
        None,
        Box::new(move |r| {
            let Ok((200, body)) = r else { return done(None) };
            let Some(j) = serde_json::from_str::<Json>(&body).ok() else { return done(None) };
            let Some(list) = j.get("accounts").and_then(Json::as_array) else { return done(None) };
            let mut out = Vec::new();
            for a in list {
                let Some(id) = a.get("id").and_then(Json::as_str).filter(|id| !id.is_empty()) else { return done(None) };
                let text = |k: &str| a.get(k).and_then(Json::as_str).unwrap_or("").to_owned();
                out.push(Account {
                    id: id.to_owned(),
                    email: text("email"),
                    name: text("name"),
                    given_name: text("given_name"),
                    picture: text("picture"),
                    approved_clients: a.get("approved_clients").filter(|v| v.is_array()).map(strings),
                    login_hints: a.get("login_hints").map(strings).unwrap_or_default(),
                    domain_hints: a.get("domain_hints").map(strings).unwrap_or_default(),
                });
            }
            done(Some(out));
        }),
    );
}

// ---- IdentityCredential get

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mediation {
    Silent,
    Optional,
    Required,
}

struct Provider {
    config_url: Url,
    is_any: bool,
    origin: String,
    client_id: String,
    nonce: Option<String>,
    login_hint: Option<String>,
    domain_hint: Option<String>,
    fields: Option<Vec<String>>,
    /// The IdP's own parameters, as a JSON object's text.
    params: Option<String>,
}

struct GetRequest {
    providers: Vec<Provider>,
    active: bool,
    context: String,
}

fn invalid(message: &str) -> JsError {
    JsError::dom("InvalidStateError", message.to_owned())
}

/// The page's request, validated again here (the JSON came through the page's own script).
fn parse_get(text: &str) -> JsResult<GetRequest> {
    let bad = || JsError::Type("The identity request is not valid.".into());
    let j: Json = serde_json::from_str(text).map_err(|_| bad())?;
    let list = j.get("providers").and_then(Json::as_array).ok_or_else(bad)?;
    if list.is_empty() || list.len() > MAX_PROVIDERS {
        return Err(bad());
    }
    let active = match j.get("mode").and_then(Json::as_str) {
        Some("active") => true,
        Some("passive") | None => false,
        _ => return Err(bad()),
    };
    if active && list.len() != 1 {
        return Err(bad());
    }
    let context = j.get("context").and_then(Json::as_str).unwrap_or("signin");
    if !["signin", "signup", "use", "continue"].contains(&context) {
        return Err(bad());
    }
    let mut providers = Vec::new();
    for p in list {
        let text = |k: &str| p.get(k).and_then(Json::as_str).map(str::to_owned);
        let client_id = text("clientId").ok_or_else(bad)?;
        let config_str = text("configURL").ok_or_else(bad)?;
        let (config_url, is_any, origin) = if config_str == "any" {
            if client_id.is_empty() {
                return Err(invalid("The configURL must be a secure URL and the clientId must not be empty."));
            }
            (Url::parse("https://any.invalid/").expect("valid fallback url"), true, String::new())
        } else {
            let config_url = Url::parse(&config_str).map_err(|_| invalid("The configURL is not a valid URL."))?;
            if client_id.is_empty() || !crate::fedcm::secure_idp(&config_url) {
                return Err(invalid("The configURL must be a secure URL and the clientId must not be empty."));
            }
            let origin = config_url.origin().ascii_serialization();
            (config_url, false, origin)
        };
        let params = match p.get("params").and_then(Json::as_str) {
            Some(t) if serde_json::from_str::<Json>(t).is_ok_and(|v| v.is_object()) => Some(t.to_owned()),
            Some(_) => return Err(bad()),
            None => None,
        };
        providers.push(Provider {
            origin,
            config_url,
            is_any,
            client_id,
            nonce: text("nonce"),
            login_hint: text("loginHint"),
            domain_hint: text("domainHint"),
            fields: p.get("fields").filter(|v| v.is_array()).map(strings),
            params,
        });
    }
    Ok(GetRequest { providers, active, context: context.to_owned() })
}

struct Loaded {
    cfg: Rc<Config>,
    accounts: Option<Vec<Account>>,
}

struct Entry {
    provider: usize,
    cfg: Rc<Config>,
    account: Account,
}

struct Flow {
    task: Rc<Task>,
    req: GetRequest,
    mediation: Mediation,
    rp_url: Url,
    loaded: RefCell<Vec<Option<Result<Loaded, Fail>>>>,
    remaining: Cell<usize>,
    logins: Cell<u8>,
    /// The client metadata (links of the disclosure) by config URL.
    meta: RefCell<FxHashMap<String, Json>>,
    /// The accounts the chooser showed: after the user logged in at the IdP again, the ones that are new come first.
    known: RefCell<Vec<String>>,
}

/// `navigator.credentials.get({identity})` past the argument conversion: the checks that need no network,
/// then the flow. Returns the request's handle (for `abort`). The callback is told the outcome as a task.
pub(crate) fn start_get(s: &Scope<'_>, page: &Rc<PageDom>, request: &str, mediation: &str, callback: Persistent) -> JsResult<u64> {
    let req = parse_get(request)?;
    let mediation = match mediation {
        "silent" => Mediation::Silent,
        "optional" => Mediation::Optional,
        "required" => Mediation::Required,
        "conditional" => return Err(JsError::dom("NotSupportedError", "Conditional mediation is not supported for identity credentials.".to_owned())),
        _ => return Err(JsError::Type("The mediation is not valid.".into())),
    };
    if req.active && mediation == Mediation::Silent {
        return Err(JsError::dom("NotSupportedError", "Silent mediation cannot be used in the active mode.".to_owned()));
    }
    if !page.is_fully_active() {
        return Err(invalid("The document is not fully active."));
    }
    if !crate::permissions_policy::check_feature(s, page, "identity-credentials-get") {
        return Err(JsError::dom("NotAllowedError", "The 'identity-credentials-get' feature is not enabled in this document.".to_owned()));
    }
    let (top, _, _) = top_of(s, page);
    // An opaque origin has no site to sign in to; a credentialless document has no user's cookies to use.
    let Some(rp) = crate::storage::tuple_origin(s, page).filter(|_| !page.is_credentialless()) else {
        return Err(JsError::dom("NetworkError", crate::fedcm::UNIFORM.to_owned()));
    };
    let rp_url = Url::parse(&rp).map_err(|_| invalid("The origin is not a URL."))?;
    let services = page.context_services();
    // One request at a time; the user's own (active) request replaces a script's (passive) one.
    let replaced = {
        let fedcm = crate::fedcm::state(&services);
            let mut state = fedcm.borrow_mut();
        state.prune();
        let live = state.pending.get(&top).and_then(|p| p.task.upgrade().filter(|t| !t.is_done()).map(|t| (p.active, t)));
        match live {
            Some((active, task)) => {
                if active || !req.active {
                    return Err(JsError::dom("NotAllowedError", "A FedCM request is already pending.".to_owned()));
                }
                Some(task)
            }
            None => {
                state.pending.remove(&top);
                None
            }
        }
    };
    if let Some(old) = replaced {
        old.settle(Outcome::Dom { name: "NetworkError", message: "The request was replaced by one the user started.".to_owned() });
    }
    if req.active {
        if !page.has_transient_activation() {
            return Err(JsError::dom("NetworkError", crate::fedcm::UNIFORM.to_owned()));
        }
        page.consume_transient_activation();
    }
    let task = Task::new(s, page, top, rp.clone(), callback, false);
    let idps: Vec<String> = req.providers.iter().map(|p| p.origin.clone()).collect();
    let (cooling, silent_ok) = {
        let fedcm = crate::fedcm::state(&services);
            let mut state = fedcm.borrow_mut();
        state.pending.insert(top, Pending { id: task.id, active: req.active, task: Rc::downgrade(&task) });
        (state.in_cooldown(&rp), state.silent_possible(&rp, &idps))
    };
    if cooling {
        task.fail(late_fail("FedCM is in its cooldown after the user declined it."));
        return Ok(task.id);
    }
    if mediation == Mediation::Silent && !silent_ok {
        task.fail(late_fail("Silent mediation is not possible: the user has not signed in here, or asked not to be signed in silently."));
        return Ok(task.id);
    }
    let count = req.providers.len();
    let flow = Rc::new(Flow {
        task: task.clone(),
        req,
        mediation,
        rp_url,
        loaded: RefCell::new(Vec::new()),
        remaining: Cell::new(0),
        logins: Cell::new(0),
        meta: RefCell::new(FxHashMap::default()),
        known: RefCell::new(Vec::new()),
    });
    gather(&flow, count);
    Ok(task.id)
}

/// The page aborts request `handle` (its callback then tells the page to reject with the signal's reason).
pub(crate) fn abort(s: &Scope<'_>, page: &Rc<PageDom>, handle: u64) -> bool {
    let (top, _, _) = top_of(s, page);
    let services = page.context_services();
    let found = crate::fedcm::state(&services).borrow().pending.get(&top).filter(|p| p.id == handle).and_then(|p| p.task.upgrade());
    match found {
        Some(task) => {
            task.settle(Outcome::Abort);
            true
        }
        // Already over (its outcome is on its way): that outcome is the request's, as when it fails before the abort.
        None => false,
    }
}

/// Loads every provider (login status, config, accounts) and goes on once all answered.
fn gather(flow: &Rc<Flow>, count: usize) {
    *flow.loaded.borrow_mut() = (0..count).map(|_| None).collect();
    flow.remaining.set(count);
    for i in 0..count {
        provider_start(flow, i);
    }
}

fn provider_start(flow: &Rc<Flow>, i: usize) {
    let Some(page) = flow.task.page.upgrade() else { return };
    let p = &flow.req.providers[i];
    if p.is_any {
        return provider_done(flow, i, Err(late_fail("No registered identity providers.")));
    }
    // The login status is the IdP's to set (`Set-Login`, `navigator.login.setStatus()`): one that never said, or
    // said it logged the user out, is not logged in, and no request goes to it (a site must not learn from FedCM
    // whether the user has a session there).
    if !crate::fedcm::state(&page.context_services()).borrow().logged_in(&p.origin) {
        return provider_done(flow, i, Err(late_fail("The user is not logged in at the identity provider.")));
    }
    let f = flow.clone();
    load_config(
        &flow.task,
        &flow.rp_url,
        &p.config_url,
        false,
        Box::new(move |r| match r {
            Err(e) => provider_done(&f, i, Err(e)),
            Ok(cfg) => {
                let f2 = f.clone();
                let c = cfg.clone();
                load_accounts(&f.task, &cfg, Box::new(move |accounts| provider_done(&f2, i, Ok(Loaded { cfg: c, accounts }))));
            }
        }),
    );
}

fn provider_done(flow: &Rc<Flow>, i: usize, r: Result<Loaded, Fail>) {
    if flow.task.is_done() {
        return;
    }
    flow.loaded.borrow_mut()[i] = Some(r);
    flow.remaining.set(flow.remaining.get() - 1);
    if flow.remaining.get() == 0 {
        gathered(flow);
    }
}

fn hinted<'a>(p: &Provider, accounts: &'a [Account]) -> Vec<&'a Account> {
    accounts
        .iter()
        .filter(|a| p.login_hint.as_ref().is_none_or(|h| a.login_hints.contains(h)))
        .filter(|a| match p.domain_hint.as_deref() {
            None => true,
            Some("any") => !a.domain_hints.is_empty(),
            Some(h) => a.domain_hints.iter().any(|d| d == h),
        })
        .collect()
}

fn gathered(flow: &Rc<Flow>) {
    let results: Vec<Option<Result<Loaded, Fail>>> = flow.loaded.borrow_mut().iter_mut().map(Option::take).collect();
    let mut entries: Vec<Entry> = Vec::new();
    let mut mismatch: Option<Rc<Config>> = None;
    let mut failure: Option<Fail> = None;
    for (i, r) in results.into_iter().enumerate() {
        match r {
            Some(Ok(l)) => {
                let shown: Vec<Account> = match &l.accounts {
                    Some(accounts) => hinted(&flow.req.providers[i], accounts).into_iter().map(clone_account).collect(),
                    None => Vec::new(),
                };
                if shown.is_empty() {
                    mismatch.get_or_insert_with(|| l.cfg.clone());
                }
                for account in shown {
                    entries.push(Entry { provider: i, cfg: l.cfg.clone(), account });
                }
            }
            Some(Err(f)) => {
                failure.get_or_insert(f);
            }
            None => {}
        }
    }
    {
        // Accounts the user has not seen yet (they logged in again) first.
        let known = flow.known.borrow();
        if !known.is_empty() {
            entries.sort_by_key(|e| known.contains(&e.account.id));
        }
    }
    if entries.is_empty() {
        match mismatch {
            Some(cfg) => mismatch_dialog(flow, cfg),
            None => flow.task.fail(failure.unwrap_or_else(|| late_fail("The identity provider has no account to offer."))),
        }
        return;
    }
    metadata(flow, Rc::new(entries));
}

fn clone_account(a: &Account) -> Account {
    Account {
        id: a.id.clone(),
        email: a.email.clone(),
        name: a.name.clone(),
        given_name: a.given_name.clone(),
        picture: a.picture.clone(),
        approved_clients: a.approved_clients.clone(),
        login_hints: a.login_hints.clone(),
        domain_hints: a.domain_hints.clone(),
    }
}

fn host(origin: &str) -> String {
    Url::parse(origin).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| origin.to_owned())
}

fn title(context: &str, rp: &str, idps: &[String]) -> String {
    let idp = idps.iter().map(|i| host(i)).collect::<Vec<_>>().join(", ");
    match context {
        "signup" => format!("Sign up to {} with {idp}", host(rp)),
        "use" => format!("Use {} with {idp}", host(rp)),
        "continue" => format!("Continue to {} with {idp}", host(rp)),
        _ => format!("Sign in to {} with {idp}", host(rp)),
    }
}

/// The user is logged in (as far as the browser knows) but the IdP has no account to show: the "log in" dialog;
/// its Continue button opens the IdP's login window, which has to say (`navigator.login.setStatus`) that the user
/// is logged in when it closes.
fn mismatch_dialog(flow: &Rc<Flow>, cfg: Rc<Config>) {
    let f = flow.clone();
    let info = json!({
        "dialogType": "ConfirmIdpLogin",
        "title": title("signin", &flow.task.rp, &[cfg.url.to_string()]),
        "subtitle": "",
        "accounts": [],
    });
    ask(&flow.task, info, true, Box::new(move |answer| match answer {
        Answer::Button(b) if b == "ConfirmIdpLoginContinue" && f.logins.get() < MAX_LOGINS => login_window(&f, cfg),
        Answer::Dismiss { cooldown } => declined(&f, cooldown),
        _ => declined(&f, false),
    }));
}

fn declined(flow: &Rc<Flow>, cooldown: bool) {
    if cooldown {
        if let Some(page) = flow.task.page.upgrade() {
            crate::fedcm::state(&page.context_services()).borrow_mut().start_cooldown(&flow.task.rp);
        }
    }
    flow.task.fail(late_fail("The user declined to use the identity provider."));
}

fn login_window(flow: &Rc<Flow>, cfg: Rc<Config>) {
    let Some(page) = flow.task.page.upgrade() else { return };
    flow.logins.set(flow.logins.get() + 1);
    // A mismatch means the status was wrong: the IdP has to set it again.
    crate::fedcm::state(&page.context_services()).borrow_mut().set_login(&cfg.origin, false);
    let f = flow.clone();
    let origin = cfg.origin.clone();
    let opened = open_window(
        &flow.task,
        cfg.login.clone(),
        cfg.origin.clone(),
        Box::new(move |closed| {
            let Some(page) = f.task.page.upgrade() else { return };
            if matches!(closed, Closed::Replaced) || !crate::fedcm::state(&page.context_services()).borrow().logged_in(&origin) {
                return f.task.fail(late_fail("The identity provider's login window did not log the user in."));
            }
            gather(&f, f.req.providers.len());
        }),
    );
    if let Err(e) = opened {
        flow.task.fail(e);
    }
}

/// The client metadata (the links of the disclosure) of the providers that have an account the user has not
/// used with this client before. Never cached: the IdP must not learn from it what the user visited.
fn metadata(flow: &Rc<Flow>, entries: Rc<Vec<Entry>>) {
    let Some(page) = flow.task.page.upgrade() else { return };
    let services = page.context_services();
    let mut wanted: Vec<(Rc<Config>, String)> = Vec::new();
    for e in entries.iter() {
        let p = &flow.req.providers[e.provider];
        if e.cfg.metadata.is_some() && !is_approved(&services, &flow.task.rp, p, e) && !wanted.iter().any(|(c, _)| Rc::ptr_eq(c, &e.cfg)) {
            wanted.push((e.cfg.clone(), p.client_id.clone()));
        }
    }
    if wanted.is_empty() {
        return choose(flow, entries);
    }
    let left = Rc::new(Cell::new(wanted.len()));
    for (cfg, client_id) in wanted {
        let Some(mut url) = cfg.metadata.clone() else { continue };
        url.query_pairs_mut().append_pair("client_id", &client_id);
        let (f, entries, left) = (flow.clone(), entries.clone(), left.clone());
        fetch(
            &flow.task,
            Kind::ClientMetadata,
            &url,
            None,
            Box::new(move |r| {
                if let Ok((200, body)) = r {
                    if let Some(j) = serde_json::from_str::<Json>(&body).ok().filter(Json::is_object) {
                        f.meta.borrow_mut().insert(cfg.url.to_string(), j);
                    }
                }
                left.set(left.get() - 1);
                if left.get() == 0 {
                    choose(&f, entries);
                }
            }),
        );
    }
}

/// The IdP says the user used this client before (so no consent is asked again), or, when it does not say, this
/// browser has the account connected.
fn is_approved(services: &crate::navigator_extras::ContextServices, rp: &str, p: &Provider, e: &Entry) -> bool {
    match &e.account.approved_clients {
        Some(list) => list.contains(&p.client_id),
        None => crate::fedcm::state(&services).borrow().approved(rp, &e.cfg.origin, Some(&e.account.id)),
    }
}

/// ... and this browser signed this account in at this site and was not asked to stop: then it may sign in again
/// without the user.
fn can_auto(services: &crate::navigator_extras::ContextServices, rp: &str, p: &Provider, e: &Entry) -> bool {
    is_approved(services, rp, p, e) && crate::fedcm::state(&services).borrow().silent_ok(rp, &e.cfg.origin, &e.account.id)
}

fn account_json(flow: &Flow, e: &Entry, state: &str) -> Json {
    let meta = flow.meta.borrow();
    let m = if state == "SignUp" { meta.get(&e.cfg.url.to_string()) } else { None };
    let link = |k: &str| m.and_then(|m| m.get(k)).and_then(Json::as_str).unwrap_or("").to_owned();
    json!({
        "accountId": e.account.id, "email": e.account.email, "name": e.account.name, "givenName": e.account.given_name,
        "pictureUrl": e.account.picture, "idpConfigUrl": e.cfg.url.to_string(), "idpLoginUrl": e.cfg.login.to_string(),
        "loginState": state, "termsOfServiceUrl": link("terms_of_service_url"), "privacyPolicyUrl": link("privacy_policy_url"),
    })
}

fn choose(flow: &Rc<Flow>, entries: Rc<Vec<Entry>>) {
    let Some(page) = flow.task.page.upgrade() else { return };
    let services = page.context_services();
    let rp = flow.task.rp.clone();
    let returning: Vec<usize> =
        (0..entries.len()).filter(|&i| can_auto(&services, &rp, &flow.req.providers[entries[i].provider], &entries[i])).collect();
    // Auto re-authentication: the one account the user signed in with before signs in again, without a chooser
    // (not the user's own active request, not within a while of the last time, not after preventSilentAccess()).
    let auto = flow.mediation != Mediation::Required
        && !flow.req.active
        && returning.len() == 1
        && !crate::fedcm::state(&services).borrow_mut().auto_blocked(&rp);
    if auto {
        let index = returning[0];
        crate::fedcm::state(&services).borrow_mut().note_auto(&rp);
        let info = json!({
            "dialogType": "AutoReauthn",
            "title": title(&flow.req.context, &rp, &[entries[index].cfg.url.to_string()]),
            "subtitle": "",
            "accounts": [account_json(flow, &entries[index], "SignIn")],
        });
        ask(&flow.task, info, false, Box::new(|_| {}));
        return assert_token(flow, entries, index, true);
    }
    if flow.mediation == Mediation::Silent {
        return flow.task.fail(late_fail("Silent mediation is not possible: no account can sign in again without the user."));
    }
    let mut idps: Vec<String> = Vec::new();
    for e in entries.iter() {
        let url = e.cfg.url.to_string();
        if !idps.contains(&url) {
            idps.push(url);
        }
    }
    *flow.known.borrow_mut() = entries.iter().map(|e| e.account.id.clone()).collect();
    let accounts: Vec<Json> = entries
        .iter()
        .map(|e| {
            let state = if is_approved(&services, &rp, &flow.req.providers[e.provider], e) { "SignIn" } else { "SignUp" };
            account_json(flow, e, state)
        })
        .collect();
    let info = json!({ "dialogType": "AccountChooser", "title": title(&flow.req.context, &rp, &idps), "subtitle": "", "accounts": accounts });
    let f = flow.clone();
    ask(&flow.task, info, true, Box::new(move |answer| match answer {
        Answer::Select(i) if i < entries.len() => assert_token(&f, entries, i, false),
        // "Use other account": the IdP's login window, then the accounts again.
        Answer::Button(b) if b == "ConfirmIdpLoginContinue" && f.logins.get() < MAX_LOGINS && entries.iter().any(|e| e.cfg.use_other) => {
            let cfg = entries.iter().find(|e| e.cfg.use_other).map(|e| e.cfg.clone());
            match cfg {
                Some(cfg) => login_window(&f, cfg),
                None => declined(&f, false),
            }
        }
        Answer::Dismiss { cooldown } => declined(&f, cooldown),
        _ => declined(&f, false),
    }));
}

fn form(pairs: &[(&str, String)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

/// The ID assertion request: the account, the client and what the user was shown.
fn assert_token(flow: &Rc<Flow>, entries: Rc<Vec<Entry>>, index: usize, auto: bool) {
    let Some(page) = flow.task.page.upgrade() else { return };
    let services = page.context_services();
    let e = &entries[index];
    let p = &flow.req.providers[e.provider];
    let fields: Vec<String> = p.fields.clone().unwrap_or_else(|| DEFAULT_FIELDS.iter().map(|f| (*f).to_owned()).collect());
    let disclosed: Vec<&str> = DEFAULT_FIELDS.iter().copied().filter(|f| fields.iter().any(|x| x == f)).collect();
    let showed = !auto && !is_approved(&services, &flow.task.rp, p, e) && !disclosed.is_empty();
    let mut pairs: Vec<(&str, String)> = vec![("client_id", p.client_id.clone())];
    if let Some(nonce) = &p.nonce {
        pairs.push(("nonce", nonce.clone()));
    }
    pairs.push(("account_id", e.account.id.clone()));
    pairs.push(("disclosure_text_shown", showed.to_string()));
    pairs.push(("is_auto_selected", auto.to_string()));
    pairs.push(("fields", fields.join(",")));
    if showed {
        pairs.push(("disclosure_shown_for", disclosed.join(",")));
    }
    if let Some(params) = &p.params {
        if params != "{}" {
            pairs.push(("params", params.clone()));
        }
    }
    pairs.push(("mode", if flow.req.active { "active" } else { "passive" }.to_owned()));
    let f = flow.clone();
    let url = e.cfg.assertion.clone();
    fetch(&flow.task, Kind::Post, &url, Some(form(&pairs)), Box::new(move |r| after_assertion(&f, entries, index, auto, r)));
}

fn after_assertion(flow: &Rc<Flow>, entries: Rc<Vec<Entry>>, index: usize, auto: bool, r: Fetched) {
    let Some(page) = flow.task.page.upgrade() else { return };
    let e = &entries[index];
    let rp = flow.task.rp.clone();
    let body = r.as_ref().ok().filter(|(status, _)| *status == 200).and_then(|(_, b)| serde_json::from_str::<Json>(b).ok());
    let error_free = |j: &Json| !j.get("error").is_some_and(Json::is_object);
    if let Some(j) = body.as_ref().filter(|j| j.is_object() && error_free(j)) {
        if let Some(token) = j.get("token") {
            crate::fedcm::state(&page.context_services()).borrow_mut().approve(&rp, &e.cfg.origin, &e.account.id);
            flow.task.settle(Outcome::Token { token: token.to_string(), auto, config_url: e.cfg.url.to_string() });
            return;
        }
        if let Some(next) = j.get("continue_on").and_then(Json::as_str) {
            return continue_on(flow, entries, index, auto, next);
        }
    }
    // A failed assertion: what the IdP named, if it did (a bad link is dropped), after the error dialog.
    let (mut code, mut link) = (String::new(), String::new());
    let all = r.ok().and_then(|(_, b)| serde_json::from_str::<Json>(&b).ok());
    if let Some(err) = all.as_ref().and_then(|j| j.get("error")).filter(|v| v.is_object()) {
        code = err.get("code").or_else(|| err.get("error")).and_then(Json::as_str).unwrap_or("").to_owned();
        if let Some(url) = err.get("url").and_then(Json::as_str).and_then(|u| e.cfg.assertion.join(u).ok()) {
            if crate::fedcm::secure_idp(&url) && same_site(&url, &e.cfg.url) {
                link = url.to_string();
            }
        }
    }
    let info = json!({ "dialogType": "Error", "title": title(&flow.req.context, &rp, &[e.cfg.url.to_string()]), "subtitle": "", "accounts": [] });
    let task = flow.task.clone();
    ask(&flow.task, info, true, Box::new(move |_| {
        task.settle(Outcome::Credential { message: "The identity provider could not issue a token.".to_owned(), error: code, url: link });
    }));
}

/// The IdP wants the user in a window of its own first (authorization); the request ends with the token the
/// window gives `IdentityProvider.resolve()`. Not without the user (silent mediation).
fn continue_on(flow: &Rc<Flow>, entries: Rc<Vec<Entry>>, index: usize, auto: bool, next: &str) {
    let e = &entries[index];
    let target = e.cfg.assertion.join(next).ok().filter(|t| t.origin() == e.cfg.url.origin() && crate::fedcm::secure_idp(t));
    let Some(target) = target.filter(|_| flow.mediation != Mediation::Silent) else {
        return flow.task.fail(net_fail("The identity provider's continue_on cannot be followed."));
    };
    // After an auto re-authentication nobody chose anything: a window opens only for a user who just acted.
    if auto {
        let Some(page) = flow.task.page.upgrade().filter(|p| p.has_transient_activation()) else {
            return flow.task.fail(net_fail("continue_on after an automatic sign-in needs a user activation."));
        };
        page.consume_transient_activation();
    }
    let f = flow.clone();
    let opened = open_window(
        &flow.task,
        target,
        e.cfg.origin.clone(),
        Box::new(move |closed| {
            let Some(page) = f.task.page.upgrade() else { return };
            let e = &entries[index];
            let Closed::Resolve { token, account_id } = closed else {
                return f.task.fail(net_fail("The identity provider's window closed without a token."));
            };
            let Some(token) = serde_json::from_str::<Json>(&token).ok() else {
                return f.task.fail(net_fail("The identity provider's token is not valid."));
            };
            let account = account_id.unwrap_or_else(|| e.account.id.clone());
            crate::fedcm::state(&page.context_services()).borrow_mut().approve(&f.task.rp, &e.cfg.origin, &account);
            f.task.settle(Outcome::Token { token: token.to_string(), auto, config_url: e.cfg.url.to_string() });
        }),
    );
    if let Err(err) = opened {
        flow.task.fail(err);
    }
}

// ---- IdentityCredential.disconnect, IdentityProvider.getUserInfo

fn parse_options(text: &str, keys: &[&str]) -> JsResult<Vec<String>> {
    let j: Json = serde_json::from_str(text).map_err(|_| JsError::Type("The options are not valid.".into()))?;
    keys.iter()
        .map(|k| j.get(*k).and_then(Json::as_str).map(str::to_owned).ok_or_else(|| JsError::Type(format!("{k} is required").into())))
        .collect()
}

fn check_config_url(config: &str, client_id: &str) -> JsResult<Url> {
    let url = Url::parse(config).map_err(|_| invalid("The configURL is not a valid URL."))?;
    if !crate::fedcm::secure_idp(&url) || client_id.is_empty() {
        return Err(invalid("The configURL must be a secure URL and the clientId must not be empty."));
    }
    Ok(url)
}

/// `IdentityCredential.disconnect()` past the argument conversion.
pub(crate) fn start_disconnect(s: &Scope<'_>, page: &Rc<PageDom>, options: &str, callback: Persistent) -> JsResult<()> {
    let o = parse_options(options, &["configURL", "clientId", "accountHint"])?;
    if !page.is_fully_active() {
        return Err(invalid("The document is not fully active."));
    }
    if !crate::permissions_policy::check_feature(s, page, "identity-credentials-get") {
        return Err(JsError::dom("NotAllowedError", "The 'identity-credentials-get' feature is not enabled in this document.".to_owned()));
    }
    let Some(rp) = crate::storage::tuple_origin(s, page).filter(|_| !page.is_credentialless()) else {
        return Err(JsError::dom("NetworkError", crate::fedcm::UNIFORM.to_owned()));
    };
    let config_url = check_config_url(&o[0], &o[1])?;
    let rp_url = Url::parse(&rp).map_err(|_| invalid("The origin is not a URL."))?;
    let (top, _, _) = top_of(s, page);
    let services = page.context_services();
    {
        let fedcm = crate::fedcm::state(&services);
            let mut state = fedcm.borrow_mut();
        if state.disconnecting.contains(&top) {
            return Err(JsError::dom("NetworkError", crate::fedcm::UNIFORM.to_owned()));
        }
        state.disconnecting.push(top);
    }
    let task = Task::new(s, page, top, rp.clone(), callback, true);
    let (client_id, hint) = (o[1].clone(), o[2].clone());
    let t = task.clone();
    // No account of this IdP connected to the site: nothing to disconnect, and no request to any IdP.
    if !crate::fedcm::state(&page.context_services()).borrow().approved(&rp, &config_url.origin().ascii_serialization(), None) {
        task.fail(late_fail("No account of this identity provider is connected to this site."));
        return Ok(());
    }
    load_config(
        &task,
        &rp_url,
        &config_url,
        false,
        Box::new(move |r| {
            let cfg = match r {
                Ok(cfg) => cfg,
                Err(e) => return t.fail(e),
            };
            let Some(page) = t.page.upgrade() else { return };
            if !crate::fedcm::state(&page.context_services()).borrow().approved(&t.rp, &cfg.origin, None) {
                return t.fail(net_fail("No account of this identity provider is connected to this site."));
            }
            let Some(endpoint) = cfg.disconnect.clone().filter(|d| d.origin() == cfg.url.origin()) else {
                return t.fail(net_fail("The identity provider has no same-origin disconnect endpoint."));
            };
            let t2 = t.clone();
            let body = form(&[("account_hint", hint), ("client_id", client_id)]);
            fetch(
                &t,
                Kind::Post,
                &endpoint,
                Some(body),
                Box::new(move |r| {
                    let account = match r {
                        Ok((200, body)) => serde_json::from_str::<Json>(&body).ok().and_then(|j| j.get("account_id").and_then(Json::as_str).map(str::to_owned)),
                        _ => None,
                    };
                    let (Some(account), Some(page)) = (account, t2.page.upgrade()) else {
                        return t2.fail(net_fail("The disconnect request failed."));
                    };
                    crate::fedcm::state(&page.context_services()).borrow_mut().forget(&t2.rp, &cfg.origin, &account);
                    t2.settle(Outcome::Json(Json::String(account).to_string()));
                }),
            );
        }),
    );
    Ok(())
}

/// `IdentityProvider.getUserInfo()` past the argument conversion: only in a frame of the IdP's own origin
/// below the site, for accounts the user already uses with that site and client.
pub(crate) fn start_user_info(s: &Scope<'_>, page: &Rc<PageDom>, options: &str, callback: Persistent) -> JsResult<()> {
    let o = parse_options(options, &["configURL", "clientId"])?;
    if !page.is_fully_active() {
        return Err(invalid("The document is not fully active."));
    }
    let (top, top_level, top_origin) = top_of(s, page);
    if top_level {
        return Err(invalid("getUserInfo() is only available in a frame of the identity provider."));
    }
    if !crate::permissions_policy::check_feature(s, page, "identity-credentials-get") || page.is_credentialless() {
        return Err(JsError::dom("NotAllowedError", "The 'identity-credentials-get' feature is not enabled in this document.".to_owned()));
    }
    let config_url = check_config_url(&o[0], &o[1])?;
    let own = crate::storage::tuple_origin(s, page);
    let Some(top_origin) = top_origin else {
        return Err(JsError::dom("NotAllowedError", "The top-level document has an opaque origin.".to_owned()));
    };
    if own.as_deref() != Some(config_url.origin().ascii_serialization().as_str()) {
        return Err(JsError::dom("NotAllowedError", "getUserInfo() is only available to frames of the identity provider's origin.".to_owned()));
    }
    let rp_url = Url::parse(&top_origin).map_err(|_| invalid("The origin is not a URL."))?;
    let task = Task::new(s, page, top, top_origin.clone(), callback, false);
    if !crate::fedcm::state(&page.context_services()).borrow().logged_in(&config_url.origin().ascii_serialization()) {
        task.fail(net_fail("The user is not logged in at the identity provider."));
        return Ok(());
    }
    let client_id = o[1].clone();
    let t = task.clone();
    load_config(
        &task,
        &rp_url,
        &config_url,
        true,
        Box::new(move |r| {
            let cfg = match r {
                Ok(cfg) => cfg,
                Err(e) => return t.fail(e),
            };
            let t2 = t.clone();
            let c = cfg.clone();
            load_accounts(
                &t,
                &cfg,
                Box::new(move |accounts| {
                    let (Some(accounts), Some(page)) = (accounts, t2.page.upgrade()) else {
                        return t2.fail(net_fail("The identity provider gave no accounts."));
                    };
                    let services = page.context_services();
                    let fedcm = crate::fedcm::state(&services);
                    let state = fedcm.borrow();
                    let list: Vec<Json> = accounts
                        .iter()
                        .filter(|a| a.approved_clients.as_ref().is_none_or(|l| l.contains(&client_id)) && state.approved(&t2.rp, &c.origin, Some(&a.id)))
                        .map(|a| json!({ "email": a.email, "name": a.name, "givenName": a.given_name, "picture": a.picture }))
                        .collect();
                    drop(state);
                    t2.settle(Outcome::Json(Json::Array(list).to_string()));
                }),
            );
        }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn sites_follow_the_public_suffix_list_private_section_included() {
        assert!(same_site(&u("https://a.example.com/"), &u("https://b.example.com:8443/")));
        assert!(!same_site(&u("https://a.example.com/"), &u("http://a.example.com/")));
        assert!(!same_site(&u("https://example.com/"), &u("https://example.org/")));
        // github.io is a public suffix of the private section: two of its users are two sites.
        assert!(!same_site(&u("https://a.github.io/"), &u("https://b.github.io/")));
        assert!(same_site(&u("https://x.a.github.io/"), &u("https://a.github.io/")));
        assert!(!same_site(&u("http://localhost:1/"), &u("http://127.0.0.1:1/")));
        assert!(same_site(&u("http://127.0.0.1:1/"), &u("http://127.0.0.1:2/")));
    }

    #[test]
    fn the_well_known_file_is_at_the_registrable_domain() {
        assert_eq!(well_known_url(&u("https://login.idp.example.com:8443/fedcm/config.json")).unwrap().as_str(), "https://example.com/.well-known/web-identity");
        // The registrable domain (eTLD+1) is example.com whatever the subdomain depth: idp.example.com is not it.
        assert_eq!(well_known_url(&u("https://idp.example.com/config.json")).unwrap().as_str(), "https://example.com/.well-known/web-identity");
        // A multi-label public suffix: the registrable domain is one label more than it.
        assert_eq!(well_known_url(&u("https://a.idp.example.co.uk/config.json")).unwrap().as_str(), "https://example.co.uk/.well-known/web-identity");
        // A development IdP with no registrable domain: its own origin.
        assert_eq!(well_known_url(&u("http://127.0.0.1:8080/a/config.json")).unwrap().as_str(), "http://127.0.0.1:8080/.well-known/web-identity");
    }
}
