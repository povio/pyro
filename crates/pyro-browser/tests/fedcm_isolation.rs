//! FedCM (`navigator.credentials.get({identity})`) is native: the page's script cannot patch what handles an
//! identity provider's answers. With the built-ins FedCM's JS surface could use (`JSON.parse`, `JSON.stringify`,
//! `URL`, the array iterator, `Promise.prototype.then`, `setTimeout`, `Math.random`) patched before the first use
//! and after it, no patched function ever sees a word of the IdP's config, accounts, client metadata or token
//! (the token reaches the page as the value of the credential, not through them), and the requests the IdP
//! receives are the same, byte for byte, as without the patches. The `webidentity` requests carry the destination
//! the specification names; the user's `SameSite=Lax` cookie goes only with the accounts request of an IdP that is
//! same-site with every document above the requesting one (never with another IdP's, nor the ID assertion's); a
//! request that nobody can answer ends as a dismissal; and the page cannot tell whether the user is logged in at
//! an identity provider: the same error name and message either way, and no `securitypolicyviolation` for a
//! request its `connect-src` refuses either way. (Two origins of two sites: `127.0.0.1` and `localhost`.)
use pyro_browser::{BrowserThread, NavigateOpts, PageId};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// One received request: its method, path, headers (lower-case names, as sent) and body.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// The relying party and the identity provider in one origin (`http://127.0.0.1` is a secure context, and an
/// IdP of the requesting site needs no well-known file).
struct Server {
    origin: String,
    /// The same server by another name: another site.
    localhost: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    thread: Option<JoinHandle<()>>,
}

const CONFIG: &str = r#"{"accounts_endpoint":"/accounts","id_assertion_endpoint":"/token","client_metadata_endpoint":"/meta","login_url":"/login","marker":"CFG-SECRET"}"#;
const ACCOUNTS: &str = r#"{"accounts":[{"id":"1","name":"ACCT-SECRET","given_name":"ACCT-SECRET","email":"acct-secret@example.test","approved_clients":[]}]}"#;
const META: &str = r#"{"privacy_policy_url":"https://example.test/privacy","marker":"META-SECRET"}"#;
const TOKEN: &str = r#"{"token":{"t":"TOKEN-SECRET"}}"#;

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let localhost = format!("http://localhost:{port}");
        let listed = localhost.clone();
        let framed = origin.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                if reader.read_line(&mut request).unwrap_or(0) == 0 {
                    continue;
                }
                let mut parts = request.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_owned();
                let path = parts.next().unwrap_or("/").to_owned();
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.trim_end().split_once(':') {
                        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
                    }
                }
                let length = headers.iter().find(|(n, _)| n == "content-length").and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                if path == "/stop" {
                    break;
                }
                let cors = match headers.iter().find(|(n, _)| n == "origin") {
                    Some((_, o)) => format!("Access-Control-Allow-Origin: {o}\r\nAccess-Control-Allow-Credentials: true\r\n"),
                    None => String::new(),
                };
                let (mime, extra, text): (&str, String, String) = match path.split('?').next().unwrap_or("/") {
                    // The document: the user is logged in at the IdP, and has a Lax cookie and a None one.
                    "/" => (
                        "text/html",
                        "Set-Login: logged-in\r\nSet-Cookie: lax=1; Path=/\r\nSet-Cookie: none=1; Path=/; SameSite=None\r\n".to_owned(),
                        "<!doctype html><title>rp</title><p>rp</p>".to_owned(),
                    ),
                    // A document whose Content Security Policy refuses the other site.
                    "/csp" => (
                        "text/html",
                        "Content-Security-Policy: connect-src 'self'\r\n".to_owned(),
                        "<!doctype html><title>csp</title><p>csp</p>".to_owned(),
                    ),
                    // A page of another site that embeds the relying party.
                    "/frame-host" => (
                        "text/html",
                        String::new(),
                        format!("<!doctype html><iframe allow=\"identity-credentials-get\" src=\"{framed}/frame-rp\"></iframe><script>addEventListener('message', (e) => {{ globalThis.framed = e.data; }});</script>"),
                    ),
                    "/frame-rp" => (
                        "text/html",
                        String::new(),
                        "<!doctype html><script>navigator.credentials.get({ identity: { providers: [{ configURL: location.origin + '/config.json', clientId: 'c1' }] }, mediation: 'required' }).then(() => parent.postMessage('ok', '*'), (e) => parent.postMessage('failed ' + e.name, '*'));</script>".to_owned(),
                    ),
                    "/.well-known/web-identity" => ("application/json", String::new(), format!("{{\"provider_urls\":[\"{listed}/config.json\"]}}")),
                    "/config.json" => ("application/json", String::new(), CONFIG.to_owned()),
                    "/accounts" => ("application/json", String::new(), ACCOUNTS.to_owned()),
                    "/meta" => ("application/json", String::new(), META.to_owned()),
                    "/token" => ("application/json", cors, TOKEN.to_owned()),
                    _ => ("application/json", String::new(), "{}".to_owned()),
                };
                log.lock().unwrap().push(Seen { method, path, headers, body: String::from_utf8_lossy(&body).into_owned() });
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        Self { origin, localhost, seen, thread: Some(thread) }
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Ok(mut stream) = TcpStream::connect(self.origin.trim_start_matches("http://")) {
            let _ = stream.write_all(b"GET /stop HTTP/1.1\r\nHost: localhost\r\n\r\n");
        }
        let _ = self.thread.take().unwrap().join();
    }
}

fn eval(thread: &BrowserThread, page: PageId, script: &str) -> String {
    let realm = thread.browser.page(page).unwrap().main_frame.main_realm().unwrap();
    let scope = realm.scope().unwrap();
    scope.eval(script, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&scope).text())).to_string().unwrap()
}

/// Runs the browser until `condition` holds in the page, answering every FedCM dialog by selecting its first account.
fn until_answering(thread: &mut BrowserThread, page: PageId, condition: &str, seconds: u64) {
    until_answered(thread, page, condition, seconds, false);
}

/// ... or, with `dismiss`, by closing it.
fn until_answered(thread: &mut BrowserThread, page: PageId, condition: &str, seconds: u64, dismiss: bool) {
    let context = thread.browser.page(page).unwrap().context;
    let result = thread.run_until(Some(Instant::now() + Duration::from_secs(seconds)), |b| {
        if let Some(services) = b.context_services(context) {
            for (method, params) in services.take_fedcm_events() {
                if method == "dialogShown" && dismiss {
                    let _ = services.fedcm_command("dismissDialog", &serde_json::json!({ "dialogId": params["dialogId"], "triggerCooldown": false }));
                } else if method == "dialogShown" {
                    let _ = services.fedcm_command("selectAccount", &serde_json::json!({ "dialogId": params["dialogId"], "accountIndex": 0 }));
                }
            }
        }
        let realm = b.page(page).unwrap().main_frame.main_realm().unwrap();
        let scope = realm.scope().unwrap();
        scope.eval(condition, None, 1).unwrap().to_bool()
    });
    assert_eq!(result, pyro_runtime::RunOutcome::Done, "waiting for {condition}");
}

fn setup(listening: bool) -> (Server, BrowserThread, PageId) {
    let server = Server::new();
    let mut thread = crate::browser_thread().unwrap();
    thread.enable_network(Default::default()).unwrap();
    let page = thread.browser.create_page().unwrap();
    let context = thread.browser.page(page).unwrap().context;
    let services = thread.browser.context_services(context).unwrap();
    if listening {
        // The automation is there, and the rejection delay is off.
        services.fedcm_command("enable", &serde_json::json!({ "disableRejectionDelay": true })).unwrap();
    }
    thread.browser.navigate(page, NavigateOpts::address_bar(format!("{}/", server.origin))).unwrap();
    until_answering(&mut thread, page, "document.readyState === 'complete' && location.pathname === '/'", 5);
    // The `Set-Login` header of that navigation is the IdP saying so; say it again where a test sink may be absent.
    services.fedcm_set_login(&pyro_net::Url::parse(&server.origin).unwrap(), "logged-in");
    (server, thread, page)
}

/// Hooks that record what they are given (and call the original): the built-ins FedCM's JS could have used.
const HOOKS: &str = r#"
globalThis.seen = [];
{
  const stringify = JSON.stringify;
  const rec = (name, self, args) => { try { seen.push(name + ' ' + (typeof self === 'string' ? self : stringify(self)) + ' ' + stringify(args)); } catch (e) { seen.push(name + ' (unprintable)'); } };
  const wrap = (object, key, name) => {
    const original = object[key];
    object[key] = function (...args) { rec(name, this, args); return original.apply(this, args); };
  };
  wrap(JSON, 'parse', 'JSON.parse');
  wrap(JSON, 'stringify', 'JSON.stringify');
  wrap(Math, 'random', 'Math.random');
  wrap(globalThis, 'setTimeout', 'setTimeout');
  wrap(Promise.prototype, 'then', 'then');
  const iterator = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function () { rec('Array iterator', this, []); return iterator.call(this); };
  wrap(Object, 'defineProperty', 'Object.defineProperty');
  wrap(Reflect, 'apply', 'Reflect.apply');
  // (Not WeakMap: the credential's own slot holds the token, which is the page's by design.)
  wrap(Map.prototype, 'set', 'Map.set');
  wrap(Array.prototype, 'map', 'Array.map');
  wrap(Array.prototype, 'includes', 'Array.includes');
  wrap(String.prototype, 'replace', 'String.replace');
  wrap(String.prototype, 'toWellFormed', 'String.toWellFormed');
  const OriginalURL = URL;
  globalThis.URL = class extends OriginalURL { constructor(...args) { super(...args); rec('URL', this.href, args); } };
}
0
"#;

/// One `get` of the page; its token is read in the page (not through the hooks).
const GET: &str = r#"
globalThis.done = false; globalThis.token = undefined; globalThis.failure = undefined;
navigator.credentials.get({ identity: { providers: [{ configURL: location.origin + '/config.json', clientId: 'c1', nonce: 'n1' }] }, mediation: 'required' })
  .then((c) => { globalThis.token = c.token.t; globalThis.done = true; }, (e) => { globalThis.failure = String(e); globalThis.done = true; });
0
"#;

fn run_get(thread: &mut BrowserThread, page: PageId, server: &Server) -> Vec<Seen> {
    server.take();
    eval(thread, page, GET);
    until_answering(thread, page, "globalThis.done", 10);
    assert_eq!(eval(thread, page, "String(globalThis.failure)"), "undefined");
    assert_eq!(eval(thread, page, "globalThis.token"), "TOKEN-SECRET");
    server.take()
}

/// What an IdP sees of a request, for comparing two runs (the same server, so the same host and port).
fn fingerprint(seen: &[Seen], origin: &str) -> Vec<Seen> {
    let host = origin.trim_start_matches("http://");
    let mut out: Vec<Seen> = seen.iter().filter(|s| s.path != "/").cloned().collect();
    for s in &mut out {
        // (Each run has a server of its own, at a port of its own.)
        for (_, v) in &mut s.headers {
            *v = v.replace(origin, "ORIGIN").replace(host, "HOST");
        }
        s.body = s.body.replace(origin, "ORIGIN");
        s.headers.sort();
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[test]
fn the_flow_makes_the_requests_the_specification_names() {
    let (server, mut thread, page) = setup(true);
    let seen = run_get(&mut thread, page, &server);
    let paths: Vec<&str> = seen.iter().map(|s| s.path.as_str()).collect();
    for want in ["/config.json", "/accounts", "/meta?client_id=c1", "/token"] {
        assert!(paths.contains(&want), "{want} in {paths:?}");
    }
    let by = |path: &str| seen.iter().find(|s| s.path == path).unwrap();
    for s in &seen {
        assert_eq!(s.get("sec-fetch-dest"), Some("webidentity"), "{s:?}");
        assert_eq!(s.get("referer"), None, "{s:?}");
        // The requests that carry the user's cookies (the accounts and the ID assertion) to an IdP of the site's own,
        // from a top-level document, carry the `SameSite=Lax` one too (checked with headless Chrome, whose
        // `Sec-Fetch-Site` for them is `same-site`: the IdP's login window sets its account cookie without
        // `SameSite`); the rest is anonymous.
        match s.path.as_str() {
            "/accounts" | "/token" => assert!(s.get("cookie").unwrap_or("").contains("lax=1"), "{s:?}"),
            _ => assert!(!s.get("cookie").unwrap_or("").contains("lax=1"), "{s:?}"),
        }
    }
    assert_eq!((by("/config.json").get("sec-fetch-mode"), by("/config.json").get("cookie")), (Some("no-cors"), None));
    assert_eq!(by("/accounts").get("origin"), None);
    assert_eq!(by("/meta?client_id=c1").get("origin"), Some(server.origin.as_str()));
    let token = by("/token");
    assert_eq!((token.method.as_str(), token.get("sec-fetch-mode"), token.get("origin")), ("POST", Some("cors"), Some(server.origin.as_str())));
    assert_eq!(token.get("content-type"), Some("application/x-www-form-urlencoded"));
    for field in ["client_id=c1", "nonce=n1", "account_id=1", "disclosure_text_shown=true", "is_auto_selected=false", "mode=passive"] {
        assert!(token.body.contains(field), "{field} in {}", token.body);
    }
    // The user's cookie is the page's own: a plain same-origin fetch sends it.
    server.take();
    eval(&thread, page, "globalThis.plain = false; fetch('/plain').then(() => { globalThis.plain = true; }); 0");
    until_answering(&mut thread, page, "globalThis.plain", 5);
    let plain = server.take();
    assert!(plain.iter().any(|s| s.path == "/plain" && s.get("cookie").unwrap_or("").contains("lax=1")), "{plain:?}");
}

#[test]
fn patched_built_ins_see_nothing_of_the_identity_provider_and_change_nothing_it_receives() {
    // The reference: nothing patched.
    let (server, mut thread, page) = setup(true);
    let reference = fingerprint(&run_get(&mut thread, page, &server), &server.origin);
    assert!(reference.len() >= 4, "{reference:?}");
    drop((thread, server));

    // Patched before the first use.
    let (server, mut thread, page) = setup(true);
    eval(&thread, page, HOOKS);
    let before = fingerprint(&run_get(&mut thread, page, &server), &server.origin);
    let log = eval(&thread, page, "seen.join('\\n')");
    assert!(log.contains("JSON.stringify"), "the hooks run: {log}");
    for secret in ["CFG-SECRET", "ACCT-SECRET", "acct-secret", "META-SECRET", "TOKEN-SECRET", "privacy", "accounts_endpoint", "id_assertion"] {
        assert!(!log.contains(secret), "a patched built-in saw {secret}:\n{log}");
    }
    assert_eq!(before, reference);
    drop((thread, server));

    // Patched after the first use.
    let (server, mut thread, page) = setup(true);
    run_get(&mut thread, page, &server);
    eval(&thread, page, HOOKS);
    let after = fingerprint(&run_get(&mut thread, page, &server), &server.origin);
    let log = eval(&thread, page, "seen.join('\\n')");
    assert!(log.contains("JSON.stringify"), "the hooks run: {log}");
    for secret in ["CFG-SECRET", "ACCT-SECRET", "acct-secret", "META-SECRET", "TOKEN-SECRET", "privacy", "accounts_endpoint", "id_assertion"] {
        assert!(!log.contains(secret), "a patched built-in saw {secret}:\n{log}");
    }
    assert_eq!(after, reference);
}

#[test]
fn a_request_nobody_can_answer_ends_as_a_dismissal() {
    // No FedCm session listens: the chooser has no user, and the request is rejected (after the delay).
    let (server, mut thread, page) = setup(false);
    server.take();
    eval(&thread, page, GET);
    until_answering(&mut thread, page, "globalThis.done", 10);
    assert!(eval(&thread, page, "String(globalThis.failure)").contains("NetworkError"), "{}", eval(&thread, page, "String(globalThis.failure)"));
    // It got as far as the dialog (the IdP was asked for its accounts) but never asked for a token.
    let seen = server.take();
    assert!(seen.iter().any(|s| s.path == "/accounts"), "{seen:?}");
    assert!(!seen.iter().any(|s| s.path == "/token"), "{seen:?}");
}

/// Navigates the page to `url` and waits for it.
fn go(thread: &mut BrowserThread, page: PageId, url: &str, pathname: &str) {
    thread.browser.navigate(page, NavigateOpts::address_bar(url.to_owned())).unwrap();
    // (The address, not only the path: going back to `/` of another host, the document that is still there has the
    // path already, and a request the test started on it would end with it when the navigation commits.)
    until_answering(thread, page, &format!("document.readyState === 'complete' && location.pathname === '{pathname}' && location.href === '{url}'"), 5);
}

/// The relying party at `127.0.0.1` and the identity provider at `localhost` (another site), which the user has
/// visited (a `SameSite=Lax` cookie there) and is, or is not, logged in at.
fn two_sites(logged_in: bool, listening: bool) -> (Server, BrowserThread, PageId) {
    let (server, mut thread, page) = setup(listening);
    let context = thread.browser.page(page).unwrap().context;
    let services = thread.browser.context_services(context).unwrap();
    go(&mut thread, page, &format!("{}/", server.localhost), "/");
    go(&mut thread, page, &format!("{}/", server.origin), "/");
    // (The `Set-Login` header of the first navigation said "logged in"; the test says what it wants.)
    let idp = pyro_net::Url::parse(&server.localhost).unwrap();
    services.fedcm_set_login(&idp, if logged_in { "logged-in" } else { "logged-out" });
    server.take();
    (server, thread, page)
}

const GET_OTHER_SITE: &str = r#"
globalThis.done = false; globalThis.failure = undefined; globalThis.violations = [];
document.addEventListener('securitypolicyviolation', (e) => violations.push(e.violatedDirective + ' ' + e.blockedURI));
navigator.credentials.get({ identity: { providers: [{ configURL: 'http://localhost:' + location.port + '/config.json', clientId: 'c1', nonce: 'n1' }] }, mediation: 'required' })
  .then(() => { globalThis.failure = 'resolved'; globalThis.done = true; }, (e) => { globalThis.failure = e.name + '|' + e.message; globalThis.done = true; });
0
"#;

/// What a page that asks for a token of an identity provider of another site is told, and what it saw on the way.
fn ask_other_site(logged_in: bool, document: &str) -> (String, String, Vec<Seen>) {
    let (server, mut thread, page) = two_sites(logged_in, true);
    if document != "/" {
        go(&mut thread, page, &format!("{}{document}", server.origin), document);
        server.take();
    }
    eval(&thread, page, GET_OTHER_SITE);
    // A user who is there declines.
    until_answered(&mut thread, page, "globalThis.done", 10, true);
    // (A violation event is a task of its own; give it every chance.)
    let _ = thread.run_until_idle(Some(Instant::now() + Duration::from_millis(300)));
    let failure = eval(&thread, page, "globalThis.failure");
    let violations = eval(&thread, page, "violations.join(';')");
    (failure, violations, server.take())
}

#[test]
fn a_page_cannot_tell_whether_the_user_is_logged_in_at_an_identity_provider() {
    let (out_failure, out_violations, out_seen) = ask_other_site(false, "/");
    let (in_failure, in_violations, in_seen) = ask_other_site(true, "/");
    // The same name and message, whatever happened on the way (logged out: nothing; logged in: the well-known
    // file is asked, lists the config, and the user declines the chooser).
    assert_eq!(out_failure, "NetworkError|Error retrieving a token.");
    assert_eq!(in_failure, out_failure);
    assert_eq!((out_violations.as_str(), in_violations.as_str()), ("", ""));
    assert!(out_seen.is_empty(), "no request for a user who is logged out: {out_seen:?}");
    let paths: Vec<&str> = in_seen.iter().map(|s| s.path.as_str()).collect();
    for want in ["/.well-known/web-identity", "/config.json", "/accounts"] {
        assert!(paths.contains(&want), "{want} in {paths:?}");
    }
    // The IdP of another site gets no `SameSite=Lax` cookie, whatever the user has there.
    for s in &in_seen {
        assert!(!s.get("cookie").unwrap_or("").contains("lax=1"), "{s:?}");
        assert_eq!(s.get("sec-fetch-site"), Some("cross-site"), "{s:?}");
    }
}

#[test]
fn a_content_security_policy_violation_is_not_reported_for_a_fedcm_request() {
    // `connect-src 'self'` refuses the other site's IdP. The request is not made, for a user logged in or not, the
    // page is told the same, and no `securitypolicyviolation` (event or report) says that it got as far as asking.
    let (out_failure, out_violations, out_seen) = ask_other_site(false, "/csp");
    let (in_failure, in_violations, in_seen) = ask_other_site(true, "/csp");
    assert_eq!(out_failure, "NetworkError|Error retrieving a token.");
    assert_eq!(in_failure, out_failure);
    assert_eq!((out_violations.as_str(), in_violations.as_str()), ("", ""));
    assert!(out_seen.is_empty() && in_seen.is_empty(), "{out_seen:?} {in_seen:?}");

    // (The listener works: the page's own fetch to that site is reported.)
    let (server, mut thread, page) = two_sites(true, true);
    go(&mut thread, page, &format!("{}/csp", server.origin), "/csp");
    eval(
        &thread,
        page,
        "globalThis.violations = []; document.addEventListener('securitypolicyviolation', (e) => violations.push(e.violatedDirective));
         fetch('http://localhost:' + location.port + '/x').catch(() => {}); 0",
    );
    let _ = thread.run_until_idle(Some(Instant::now() + Duration::from_millis(500)));
    assert!(eval(&thread, page, "violations.join(';')").contains("connect-src"));
}

#[test]
fn the_lax_cookie_goes_only_with_a_fully_same_site_chain_of_documents() {
    // The relying party framed by a page of another site: the frame's own origin is the IdP's, but the chain of
    // documents above it is not same-site, so the accounts request is a cross-site one.
    let (server, mut thread, page) = setup(true);
    server.take();
    go(&mut thread, page, &format!("{}/frame-host", server.localhost), "/frame-host");
    until_answering(&mut thread, page, "globalThis.framed !== undefined", 15);
    assert_eq!(eval(&thread, page, "String(globalThis.framed)"), "ok");
    let seen = server.take();
    for path in ["/accounts", "/token"] {
        let request = seen.iter().find(|s| s.path == path).unwrap_or_else(|| panic!("{path} in {seen:?}"));
        assert!(!request.get("cookie").unwrap_or("").contains("lax=1"), "{request:?}");
        assert_eq!(request.get("sec-fetch-site"), Some("cross-site"), "{request:?}");
    }
    // (The same request from a top-level document of the site carries it: `the_flow_makes_the_requests_...`.)
}
