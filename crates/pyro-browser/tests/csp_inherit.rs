//! CSP inheritance into local-scheme documents (`about:blank`, `blob:`, a `javascript:` result): the
//! policy list a document takes is its navigation INITIATOR's (HTML "determining navigation params
//! policy container"), never one that belongs to another origin than the document's own, and a popup's
//! note of who navigates it is spent by the navigation it was made for.

use pyro_browser::*;
use pyro_js::Realm;
use pyro_webapi::PopupTicket;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn eval(realm: &Realm, source: &str) -> String {
    let scope = realm.scope().unwrap();
    scope
        .eval(source, Some("csp-inherit-test.js"), 1)
        .unwrap_or_else(|e| panic!("{}: {}", source, e.details(&scope).text()))
        .to_string()
        .unwrap()
}

fn main_realm(t: &BrowserThread, page: PageId) -> Realm {
    t.browser.page(page).unwrap().main_frame.main_realm().unwrap().clone()
}

fn settle(t: &mut BrowserThread) {
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(3)));
}

#[derive(Default)]
struct Events(RefCell<Vec<(PageId, PageEvent)>>);
impl PageObserver for Events {
    fn on_page_event(&self, page: PageId, event: &PageEvent) {
        self.0.borrow_mut().push((page, event.clone()));
    }
}
impl Events {
    /// (opener page, url, ticket) of every popup requested so far.
    fn popups(&self) -> Vec<(PageId, String, Option<Rc<PopupTicket>>)> {
        self.0
            .borrow()
            .iter()
            .filter_map(|(page, e)| match e {
                PageEvent::PopupRequested { url, ticket, .. } => Some((*page, url.clone(), ticket.clone())),
                _ => None,
            })
            .collect()
    }
    /// The URL of the last named-window navigation the opener asked for (`PopupCommand::OpenNamed`).
    fn last_named_navigation(&self) -> Option<String> {
        self.0.borrow().iter().rev().find_map(|(_, e)| match e {
            PageEvent::PopupCommand { command: pyro_webapi::PopupCommand::OpenNamed { url, .. }, .. } => Some(url.clone()),
            _ => None,
        })
    }
}

/// A navigation as pyro-cdp starts a popup's after the opener asked for it (`PopupAction::Navigate`): the
/// address bar's, with the opener's origin as its initiator.
fn asked_by(url: &str, initiator: &str) -> NavigateOpts {
    NavigateOpts { initiator_origin: Some(initiator.to_owned()), ..NavigateOpts::address_bar(url) }
}

fn site() -> (Rc<StaticLoader>, Rc<Events>, BrowserThread) {
    let t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    let events = Rc::new(Events::default());
    (loader, events, t)
}

fn start(t: &mut BrowserThread, loader: &Rc<StaticLoader>, events: &Rc<Events>, url: &str) -> PageId {
    t.browser.set_loader(Some(loader.clone()));
    t.browser.set_observer(Some(events.clone()));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar(url)).unwrap();
    settle(t);
    page
}

fn child_realm(t: &BrowserThread, page: PageId, url: &str) -> Realm {
    let child = t.browser.frames(page).into_iter().find(|f| f.url == url).unwrap_or_else(|| panic!("a frame at {url}"));
    t.browser.frame(page, &child.id).unwrap().main_realm().unwrap().clone()
}

/// Injects an inline script (no nonce) into the document of `window` (an expression) and says whether it
/// ran: "number" if it did, "undefined" if the document's policy list blocked it.
fn inline_script_runs(realm: &Realm, window: &str, marker: &str) -> bool {
    eval(
        realm,
        &format!(
            "(function(c){{var s=c.document.createElement('script');s.textContent='window.{marker}=1';\
             c.document.body.appendChild(s);return typeof c.{marker}}})({window})"
        ),
    ) == "number"
}

/// Loads an image in `window`'s document and returns the number of `securitypolicyviolation` events for
/// `img-src` it saw (`img-src 'none'` in the document's list makes it one; no such policy, none).
fn img_violations(t: &mut BrowserThread, realm: &Realm, window: &str, key: &str) -> usize {
    eval(
        realm,
        &format!(
            "(function(c){{c.{key}=0;c.document.addEventListener('securitypolicyviolation',function(e){{\
             if(e.violatedDirective.indexOf('img-src')==0)c.{key}++}});\
             var i=c.document.createElement('img');i.src='http://app.test/i.png';c.document.body.appendChild(i);\
             return 'ok'}})({window})"
        ),
    );
    settle(t);
    eval(realm, &format!("String(({window}).{key})")).parse().unwrap()
}

const STRICT: &str = "script-src 'nonce-abc'";

/// Runs the loop until frame `index` of `page` shows a `blob:` document (the network loader answers it on a
/// later task), or the time is up.
fn settle_blob(t: &mut BrowserThread, page: PageId) {
    t.run_until(Some(Instant::now() + Duration::from_secs(5)), |b| {
        b.frames(page).iter().any(|f| f.url.starts_with("blob:") && f.loaded)
    });
}

/// A page and a lax document served from a static directory by the network loader (which serves `blob:`
/// URLs from the document's store; the StaticLoader does not): the page has `policy` as a `<meta>`.
fn blob_site(name: &str, policy: &str) -> (BrowserThread, PageId) {
    let dir = std::env::temp_dir().join(format!("pyro-browser-csp-inherit-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.html"),
        format!(
            "<meta http-equiv='Content-Security-Policy' content=\"{policy}\">\
             <iframe src='/lax.html'></iframe><iframe></iframe>"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("lax.html"), "<p>lax</p>").unwrap();
    let origin = "http://127.0.0.1:1";
    let mut t = crate::browser_thread().unwrap();
    t.enable_network(pyro_net::NetConfig {
        static_files: pyro_net::StaticFiles::new(vec![(origin.into(), dir)]).unwrap(),
        static_direct: true,
        ..pyro_net::NetConfig::default()
    })
    .unwrap();
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar(format!("{origin}/index.html"))).unwrap();
    settle(&mut t);
    (t, page)
}

/// A blob a LAX document made is imposed the list of the STRICT page that navigates its own child frame to
/// it (Chrome 158 and base: blocked; `blob:` takes the initiator's list, not its creator's).
#[test]
fn a_blob_a_lax_frame_made_has_the_strict_list_of_the_page_that_navigates_it() {
    let (mut t, page) = blob_site("strict", STRICT);
    let strict = main_realm(&t, page);
    let lax = child_realm(&t, page, "http://127.0.0.1:1/lax.html");
    let blob = eval(&lax, "URL.createObjectURL(new Blob(['<p>b</p>'],{type:'text/html'}))");
    assert!(blob.starts_with("blob:"), "{blob}");
    eval(&strict, &format!("frames[1].location = '{blob}'"));
    settle_blob(&mut t, page);
    assert_eq!(eval(&strict, "frames[1].location.protocol"), "blob:");
    assert!(!inline_script_runs(&strict, "frames[1]", "m1"), "the strict page's list applies to a document it navigated");
}

/// ...and a blob the strict page made, navigated by the lax document, is lax (the initiator's), so
/// base's stricter behaviour here is a conformance gap, not something this change reintroduces.
#[test]
fn a_blob_takes_the_list_of_a_lax_navigator_whoever_made_it() {
    let (mut t, page) = blob_site("lax", STRICT);
    let strict = main_realm(&t, page);
    let lax = child_realm(&t, page, "http://127.0.0.1:1/lax.html");
    let blob = eval(&strict, "URL.createObjectURL(new Blob(['<p>b</p>'],{type:'text/html'}))");
    eval(&lax, &format!("parent.frames[1].location = '{blob}'"));
    settle_blob(&mut t, page);
    assert_eq!(eval(&strict, "frames[1].location.protocol"), "blob:");
    assert!(inline_script_runs(&strict, "frames[1]", "m2"), "the lax navigator's (empty) list is the blob document's");
}

/// Trusted Types follow the same list: a blob a lax document made, navigated by a page that requires them.
#[test]
fn a_blob_a_lax_frame_made_requires_trusted_types_when_the_navigating_page_does() {
    let (mut t, page) = blob_site("tt", "require-trusted-types-for 'script'");
    let strict = main_realm(&t, page);
    let lax = child_realm(&t, page, "http://127.0.0.1:1/lax.html");
    let blob = eval(
        &lax,
        "URL.createObjectURL(new Blob([\"<body><script>try{document.body.innerHTML='x';window.tt='allowed'}catch(e){window.tt='blocked'}</scr\"+\"ipt></body>\"],{type:'text/html'}))",
    );
    eval(&strict, &format!("frames[1].location = '{blob}'"));
    settle_blob(&mut t, page);
    assert_eq!(eval(&strict, "String(frames[1].tt)"), "blocked");
}

/// A cross-origin ancestor that navigates a victim's child frame to about:blank gets a document of the
/// VICTIM's origin: the attacker's policy list is not imposed on it, and nothing of it is reported to the
/// attacker's endpoint (the document has the victim's own list: the parent's).
#[test]
fn a_cross_origin_initiator_does_not_set_the_policy_of_a_victim_origin_document() {
    let (loader, events, mut t) = site();
    loader.insert("http://other.test/", "text/html", "<iframe src='http://app.test/v'></iframe>", Duration::ZERO);
    loader.set_csp("http://other.test/", "script-src 'nonce-abc'; img-src 'none'; report-uri http://other.test/report");
    loader.insert("http://app.test/v", "text/html", "<iframe></iframe>", Duration::ZERO);
    let page = start(&mut t, &loader, &events, "http://other.test/");
    let attacker = main_realm(&t, page);
    let victim = child_realm(&t, page, "http://app.test/v");
    // The attacker navigates the victim's (initial about:blank) child frame to about:blank.
    eval(&attacker, "frames[0].frames[0].location = 'about:blank'");
    settle(&mut t);
    assert!(inline_script_runs(&victim, "frames[0]", "m3"), "the document is the victim's: the attacker's script-src is not on it");
    assert_eq!(img_violations(&mut t, &victim, "frames[0]", "v3"), 0, "nor its img-src 'none', whose violations would go to the attacker's report-uri");
}

/// The same-origin counterpart: the initiator that owns the document's origin does set its list.
#[test]
fn a_same_origin_initiator_sets_the_policy_of_the_document_it_navigates() {
    let (loader, events, mut t) = site();
    loader.insert("http://app.test/", "text/html", "<iframe src='http://app.test/v'></iframe>", Duration::ZERO);
    loader.set_csp("http://app.test/", "script-src 'nonce-abc'");
    loader.insert("http://app.test/v", "text/html", "<iframe></iframe>", Duration::ZERO);
    let page = start(&mut t, &loader, &events, "http://app.test/");
    let top = main_realm(&t, page);
    eval(&top, "frames[0].frames[0].location = 'about:blank'");
    settle(&mut t);
    assert!(!inline_script_runs(&top, "frames[0].frames[0]", "m4"), "the strict top page navigated it: its list applies");
}

/// A function of the strict page, called by a lax same-origin frame, is the navigation's initiator (the
/// incumbent, as in Chrome: WPT inheritance-from-initiator "indirectly"): the strict list applies. Also when
/// the strict page was loaded with a query, which the engine leaves out of an inline script's URL.
#[test]
fn a_function_of_another_document_is_the_initiator_also_when_its_page_has_a_query() {
    for top in ["http://app.test/", "http://app.test/?scheme=blob"] {
        let (loader, events, mut t) = site();
        loader.insert(
            top,
            "text/html",
            "<script nonce='abc'>function go(w) { w.location = 'about:blank'; }</script><iframe src='http://app.test/v'></iframe>",
            Duration::ZERO,
        );
        loader.set_csp(top, "script-src 'nonce-abc'");
        loader.insert("http://app.test/v", "text/html", "<iframe></iframe>", Duration::ZERO);
        let page = start(&mut t, &loader, &events, top);
        let lax = child_realm(&t, page, "http://app.test/v");
        eval(&lax, "parent.go(frames[0])");
        settle(&mut t);
        assert!(!inline_script_runs(&lax, "frames[0]", "m9"), "{top}: the strict page's function navigated it: its list applies");
    }
}

/// A popup the opener navigates by name (`window.open(url, name)` of an existing window) takes the
/// opener's list for about:blank, and the opener's note of it is spent by the navigation it was for.
fn popup_setup() -> (BrowserThread, Rc<Events>, PageId, PageId) {
    let (loader, events, mut t) = site();
    loader.insert("http://app.test/a", "text/html", "<p>a</p>", Duration::ZERO);
    loader.insert("http://app.test/b", "text/html", "<p>b</p>", Duration::ZERO);
    loader.insert("http://app.test/c", "text/html", "<p>c</p>", Duration::ZERO);
    loader.set_csp("http://app.test/a", STRICT);
    let a = start(&mut t, &loader, &events, "http://app.test/a");
    eval(&main_realm(&t, a), "globalThis.p = window.open('http://app.test/b', 'pop')");
    settle(&mut t);
    let (opener, url, ticket) = events.popups().pop().expect("a popup was requested");
    // As pyro-cdp makes it: the page `window.open` made ahead, which has its creator's policies.
    let prebuilt = ticket.as_ref().and_then(|t| t.take_prebuilt()).expect("a prebuilt popup");
    let popup = t.browser.create_page_with(DEFAULT_CONTEXT, prebuilt).expect("the prebuilt page");
    t.browser.adopt_popup(popup, opener, ticket);
    t.browser.navigate(popup, NavigateOpts::address_bar(&url)).unwrap();
    settle(&mut t);
    (t, events, a, popup)
}

#[test]
fn a_popup_navigated_by_name_to_about_blank_has_the_opener_list() {
    let (mut t, events, a, popup) = popup_setup();
    assert!(inline_script_runs(&main_realm(&t, popup), "window", "m5"), "the popup's own document (b) has no policy");
    eval(&main_realm(&t, a), "window.open('about:blank', 'pop')");
    settle(&mut t);
    let url = events.last_named_navigation().expect("the opener asked its popup to navigate");
    assert_eq!(url, "about:blank");
    // The embedder (pyro-cdp) navigates the popup; it knows nothing of who asked.
    t.browser.navigate(popup, asked_by(&url, "http://app.test")).unwrap();
    settle(&mut t);
    assert!(!inline_script_runs(&main_realm(&t, popup), "window", "m6"), "the opener's strict list is on the popup's about:blank");
}

/// What the opener noted is for the navigation it asked for. A popup that goes elsewhere first spends the
/// note, so a later navigation to the same URL that nobody asked for takes the creator's list, not a snapshot
/// of the opener as it was (which here also carried an `img-src 'none'` added after the popup was made).
#[test]
fn a_popups_navigator_note_is_spent_by_the_first_commit_whatever_its_url() {
    let (mut t, events, a, popup) = popup_setup();
    let opener = main_realm(&t, a);
    // The opener's list changes after the popup was made: its creator snapshot lacks this policy.
    eval(&opener, "var m=document.createElement('meta');m.httpEquiv='Content-Security-Policy';m.content=\"img-src 'none'\";document.head.appendChild(m)");
    eval(&opener, "window.open('about:blank', 'pop')");
    settle(&mut t);
    assert_eq!(events.last_named_navigation().as_deref(), Some("about:blank"));
    // The popup goes somewhere else first (as when the navigation was refused or superseded).
    t.browser.navigate(popup, NavigateOpts::address_bar("http://app.test/c")).unwrap();
    settle(&mut t);
    // (Asked by the noted origin, so only the first commit having spent the note keeps it from applying:
    // an address-bar navigation would be turned away by the origin check alone.)
    t.browser.navigate(popup, asked_by("about:blank", "http://app.test")).unwrap();
    settle(&mut t);
    let realm = main_realm(&t, popup);
    assert_eq!(img_violations(&mut t, &realm, "window", "v6"), 0, "the stale snapshot (img-src 'none') was not applied");
    assert!(!inline_script_runs(&realm, "window", "m7"), "the creator's strict list is: a navigation nobody noted falls back to it");
}

/// The control of the test above: the note of a navigation that does commit applies, `img-src 'none'` included.
#[test]
fn a_popups_navigator_note_applies_to_the_navigation_it_was_made_for() {
    let (mut t, events, a, popup) = popup_setup();
    let opener = main_realm(&t, a);
    eval(&opener, "var m=document.createElement('meta');m.httpEquiv='Content-Security-Policy';m.content=\"img-src 'none'\";document.head.appendChild(m)");
    eval(&opener, "window.open('about:blank', 'pop')");
    settle(&mut t);
    let url = events.last_named_navigation().unwrap();
    t.browser.navigate(popup, asked_by(&url, "http://app.test")).unwrap();
    settle(&mut t);
    let realm = main_realm(&t, popup);
    assert_eq!(img_violations(&mut t, &realm, "window", "v7"), 1);
}

/// `window.open("javascript:...")` whose script returns a string: that string is the popup's document, with
/// the policies of the initial about:blank document it replaces (its creator's).
fn open_javascript_popup(t: &mut BrowserThread, events: &Events, opener: PageId, n: usize) -> PageId {
    let (page_opener, url, ticket) = events.popups().into_iter().nth(n).expect("a popup was requested");
    assert_eq!((page_opener, url.as_str()), (opener, "about:blank"), "the popup opens on about:blank");
    let prebuilt = ticket.as_ref().and_then(|t| t.take_prebuilt()).expect("a prebuilt popup");
    let page = t.browser.create_page_with(DEFAULT_CONTEXT, prebuilt).expect("the prebuilt page");
    t.browser.adopt_popup(page, opener, ticket);
    // pyro-cdp keeps the initial document of a prebuilt popup that opens on about:blank.
    t.browser.announce_initial_document(page, "about:blank");
    settle(t);
    page
}

#[test]
fn a_javascript_url_result_is_the_popups_document_and_keeps_the_creators_list() {
    let (loader, events, mut t) = site();
    loader.insert("http://app.test/a", "text/html", "<p>a</p>", Duration::ZERO);
    loader.set_csp("http://app.test/a", "img-src 'none'");
    let a = start(&mut t, &loader, &events, "http://app.test/a");
    eval(&main_realm(&t, a), "window.open('javascript:\"<p id=r>result</p>\"')");
    settle(&mut t);
    let popup = open_javascript_popup(&mut t, &events, a, 0);
    let realm = main_realm(&t, popup);
    assert_eq!(eval(&realm, "String(document.getElementById('r') && document.getElementById('r').textContent)"), "result");
    assert_eq!(img_violations(&mut t, &realm, "window", "v8"), 1, "the result document has its creator's img-src 'none'");
}

/// At most 64 results wait for their popup page. The OLDEST one is dropped to make room, and what is dropped
/// FAILS CLOSED: its popup stays on its initial about:blank document, which has its creator's policies (the
/// parent/creator rule), never a document without them.
#[test]
fn the_pending_javascript_result_cap_drops_the_oldest_and_leaves_that_popup_blank_with_the_creators_list() {
    let (loader, events, mut t) = site();
    loader.insert("http://app.test/a", "text/html", "<p>a</p>", Duration::ZERO);
    loader.set_csp("http://app.test/a", "img-src 'none'");
    let a = start(&mut t, &loader, &events, "http://app.test/a");
    eval(&main_realm(&t, a), "for (var i = 0; i < 65; i++) window.open('javascript:\"<p id=r>result</p>\"')");
    settle(&mut t);
    assert_eq!(events.popups().len(), 65);
    // The newest result is still pending: its popup gets the document.
    let newest = open_javascript_popup(&mut t, &events, a, 64);
    let realm = main_realm(&t, newest);
    assert_eq!(eval(&realm, "String(!!document.getElementById('r'))"), "true");
    // The oldest was dropped: that popup is its blank initial document, with the creator's list.
    let oldest = open_javascript_popup(&mut t, &events, a, 0);
    let realm = main_realm(&t, oldest);
    assert_eq!(eval(&realm, "String(!!document.getElementById('r'))"), "false");
    assert_eq!(img_violations(&mut t, &realm, "window", "v9"), 1, "still has its creator's img-src 'none'");
}
