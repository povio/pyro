//! `window.open` popups: the opener's stand-in, `window.opener`, session
//! storage copies, named reuse, `window.close()` and `BroadcastChannel`.
//!
//! The embedder (pyro-cdp) creates the popup page from `PopupRequested` and
//! hands it to `Browser::adopt_popup`; these tests play that part.
use pyro_browser::{BrowserThread, NavigateOpts, PageEvent, PageId, PageObserver, StaticLoader, DEFAULT_CONTEXT};
use pyro_webapi::PopupTicket;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn eval(t: &BrowserThread, page: PageId, source: &str) -> String {
    let s = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().scope().unwrap();
    s.eval(source, Some("popups-test.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&s).text()))
        .to_string()
        .unwrap()
}
fn settle(t: &mut BrowserThread) {
    assert_eq!(t.run_until_idle(Some(Instant::now() + Duration::from_secs(3))), pyro_runtime::RunOutcome::Idle);
}

#[derive(Default)]
struct Events(RefCell<Vec<(PageId, PageEvent)>>);
impl PageObserver for Events {
    fn on_page_event(&self, page: PageId, event: &PageEvent) {
        self.0.borrow_mut().push((page, event.clone()));
    }
}
impl Events {
    /// (opener page, url, keeps opener, ticket) of every popup requested so far.
    fn popups(&self) -> Vec<(PageId, String, bool, Option<Rc<PopupTicket>>)> {
        self.0
            .borrow()
            .iter()
            .filter_map(|(page, e)| match e {
                PageEvent::PopupRequested { url, opener, ticket, .. } => {
                    Some((*page, url.clone(), *opener, ticket.clone()))
                }
                _ => None,
            })
            .collect()
    }
    fn close_requests(&self) -> Vec<PageId> {
        self.0
            .borrow()
            .iter()
            .filter_map(|(page, e)| matches!(e, PageEvent::CloseRequested { .. }).then_some(*page))
            .collect()
    }
}

fn setup() -> (BrowserThread, Rc<Events>) {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    for url in ["http://app.test/a", "http://app.test/b", "http://app.test/c", "http://other.test/x", "http://other.test/y"] {
        loader.insert(url, "text/html", "<p>page</p>", Duration::ZERO);
    }
    loader.insert(
        "http://other.test/framed",
        "text/html",
        "<iframe name=kid src='http://app.test/c'></iframe><iframe src='/y'></iframe>",
        Duration::ZERO,
    );
    t.browser.set_loader(Some(loader));
    let events = Rc::new(Events::default());
    t.browser.set_observer(Some(events.clone()));
    (t, events)
}

fn open_page(t: &mut BrowserThread, url: &str) -> PageId {
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar(url)).unwrap();
    settle(t);
    page
}

/// Plays the embedder for the last popup request: a new page in the
/// opener's context adopted with the request's ticket and navigated to its URL.
fn create_popup(t: &mut BrowserThread, events: &Events) -> PageId {
    let (opener, url, _, ticket) = events.popups().pop().expect("a popup was requested");
    let page = t.browser.create_page_in(DEFAULT_CONTEXT).unwrap();
    t.browser.adopt_popup(page, opener, ticket);
    t.browser.navigate(page, NavigateOpts::address_bar(&url)).unwrap();
    settle(t);
    page
}

/// [`create_popup`] as pyro-cdp does it: the page is the one `window.open` made ahead (its
/// initial about:blank Window is the one the opener holds).
fn create_prebuilt_popup(t: &mut BrowserThread, events: &Events) -> PageId {
    let (opener, url, _, ticket) = events.popups().pop().expect("a popup was requested");
    let prebuilt = ticket.as_ref().and_then(|t| t.take_prebuilt()).expect("a prebuilt popup");
    let page = t.browser.create_page_with(DEFAULT_CONTEXT, prebuilt).expect("the prebuilt page");
    t.browser.adopt_popup(page, opener, ticket);
    t.browser.navigate(page, NavigateOpts::address_bar(&url)).unwrap();
    settle(t);
    page
}

#[test]
fn popup_keeps_its_opener_and_a_copy_of_the_session_storage() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    assert_eq!(
        eval(
            &t,
            a,
            "sessionStorage.setItem('FOO','BAR'); localStorage.setItem('L','1');
             globalThis.messages=[]; addEventListener('message', e => messages.push(JSON.stringify(e.data)));
             globalThis.storageEvents=0; addEventListener('storage', () => storageEvents++);
             globalThis.p = window.open('b', 'popname');
             sessionStorage.setItem('BAZ','QUX');
             [p.closed, typeof p.fetch, typeof p.document, p.name, p.window === p, p.opener === window].join()"
        ),
        "false,function,object,popname,true,true",
        "the stand-in reaches the popup's initial about:blank document at once"
    );
    settle(&mut t);
    let requests = events.popups();
    assert_eq!(requests.len(), 1);
    assert_eq!((requests[0].0, requests[0].1.as_str(), requests[0].2), (a, "http://app.test/b", true));
    assert!(requests[0].3.is_some(), "window.open hands the embedder a ticket");
    let b = create_popup(&mut t, &events);
    assert_eq!(t.browser.popup_opener(b), Some(a));
    assert_eq!(
        eval(
            &t,
            b,
            "[sessionStorage.getItem('FOO'), sessionStorage.getItem('BAZ'), localStorage.getItem('L'),
              window.opener === window.opener, window.opener.sessionStorage.getItem('BAZ'),
              window.opener.document.URL].join()"
        ),
        "BAR,,1,true,QUX,http://app.test/a",
        "session storage is copied at window.open; local storage and the opener window are shared"
    );
    eval(
        &t,
        b,
        "sessionStorage.setItem('FOO','NEW'); document.title='pop'; window.opener.postMessage({done:true}, '*')",
    );
    settle(&mut t);
    assert_eq!(
        eval(&t, a, "[sessionStorage.getItem('FOO'), storageEvents, messages.join('|')].join()"),
        "BAR,0,{\"done\":true}",
        "the popup's session storage diverged; its changes fire no storage event in the opener"
    );
    assert_eq!(
        eval(&t, a, "[p.sessionStorage.getItem('FOO'), p.document.title, p.location.href, p.length].join()"),
        "NEW,pop,http://app.test/b,0",
        "the stand-in reaches the popup's real window once it exists"
    );
    // Named reuse: the same object, no new page, navigation only with a URL.
    assert_eq!(eval(&t, a, "window.open('', 'popname') === p"), "true");
    settle(&mut t);
    assert_eq!(events.popups().len(), 1, "reopening a named popup requests no new page");
    assert_eq!(eval(&t, a, "window.open('b', 'other') === p"), "false");
    settle(&mut t);
    assert_eq!(events.popups().len(), 2);
    // Messages to the popup are cloned and delivered as a task.
    eval(
        &t,
        b,
        "globalThis.got=[]; addEventListener('message', e => got.push([e.origin, e.data.hello, e.source === opener].join(':')))",
    );
    assert_eq!(eval(&t, a, "const o={hello:1}; p.postMessage(o, '*'); o.hello=2; p.got.length"), "0");
    settle(&mut t);
    // The source is the window that posted (HTML: the incumbent's WindowProxy).
    assert_eq!(eval(&t, b, "got.join('|')"), "http://app.test:1:true");
    assert_eq!(
        eval(
            &t,
            a,
            "p.postMessage({}, 'http://other.test'); try { p.postMessage(() => 1, '*'); 'no' } catch (e) { e.name }"
        ),
        "DataCloneError"
    );
    settle(&mut t);
    assert_eq!(eval(&t, b, "got.length"), "1", "a mismatched target origin drops the message");
    // window.close() in a popup asks the embedder to close it; a dropped
    // ticket reads as closed in the opener.
    eval(&t, b, "window.close()");
    settle(&mut t);
    assert_eq!(events.close_requests(), vec![b]);
    eval(&t, a, "window.close()");
    settle(&mut t);
    assert_eq!(events.close_requests(), vec![b], "a page that is not a popup is not script-closable");
    // The ticket is held by the embedder's record of the page (here: the
    // recorded request); the page closing drops the last one.
    t.browser.close_page(b);
    drop(requests);
    events.0.borrow_mut().clear();
    assert_eq!(eval(&t, a, "p.closed"), "true");
}

#[test]
fn stand_in_storage_before_the_page_exists_is_the_popups_area() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    assert_eq!(
        eval(
            &t,
            a,
            "globalThis.p = window.open('', 'w'); sessionStorage.setItem('FOO','BAR');
             p.sessionStorage.setItem('K','V');
             [p.sessionStorage.getItem('FOO'), sessionStorage.getItem('FOO'), p.localStorage === localStorage,
              p.sessionStorage === sessionStorage, p.sessionStorage.getItem('K'), sessionStorage.getItem('K'),
              p.fetch('b') instanceof Promise].join()"
        ),
        // The popup's own window answers (its initial document exists at
        // once): its Storage objects and Promise are its own.
        ",BAR,false,false,V,,false"
    );
    settle(&mut t);
    let b = create_popup(&mut t, &events);
    assert_eq!(
        eval(&t, b, "[location.href, sessionStorage.getItem('K'), sessionStorage.getItem('FOO'), origin].join()"),
        "about:blank,V,,http://app.test",
        "an about:blank popup takes the opener's origin and the area the stand-in wrote to"
    );
}

#[test]
fn named_noopener_chooses_an_existing_frame_and_names_a_fresh_context() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    eval(&t, a, "let frame = document.createElement('iframe'); frame.name = 'Report'; document.body.append(frame)");
    settle(&mut t);
    // HTML "the rules for choosing a navigable" look the name up whatever noopener says: the
    // existing frame navigates, gets no opener, and window.open returns null.
    for (feature, path) in [("noopener", "b"), ("noreferrer", "c")] {
        assert_eq!(eval(&t, a, &format!("String(window.open('{path}', 'Report', '{feature}'))")), "null");
        settle(&mut t);
        assert_eq!(
            eval(&t, a, "[frame.contentWindow.location.href, String(frame.contentWindow.opener)].join()"),
            format!("http://app.test/{path},null")
        );
    }
    assert!(events.popups().is_empty(), "no new browsing context for an existing name");
    // A name no navigable has: a fresh top-level traversable with the requested name, no opener.
    for (i, feature) in ["noopener", "noreferrer"].into_iter().enumerate() {
        assert_eq!(eval(&t, a, &format!("String(window.open('b', 'Fresh', '{feature}'))")), "null");
        settle(&mut t);
        let requests: Vec<_> = events.0.borrow().iter().filter_map(|(_, event)| match event {
            PageEvent::PopupRequested { window_name, window_features, opener, ticket, .. } => {
                assert!(!*opener && ticket.is_none());
                Some((window_name.clone(), *window_features))
            }
            _ => None,
        }).collect();
        assert_eq!(requests.len(), i + 1);
        let (name, features) = &requests[i];
        assert_eq!(name, "Fresh");
        let child = t.browser.create_page_in(DEFAULT_CONTEXT).unwrap();
        t.browser.configure_popup(child, a, name, *features);
        t.browser.adopt_popup(child, a, None);
        assert_eq!(eval(&t, child, "[name,opener].join()"), "Fresh,");
    }
}

#[test]
fn a_noopener_popup_is_not_found_by_its_name() {
    // Its creator holds no handle to it (no ticket) and no window lookup reaches it: opening the same
    // name again makes another window, and the first keeps its document. (A prerender claim relies on
    // this: only the document that asked for a prerender can take it, whoever can navigate the tab.)
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    assert_eq!(eval(&t, a, "String(window.open('b', 'Hidden', 'noopener'))"), "null");
    settle(&mut t);
    let (opener, url, _, ticket) = events.popups().pop().expect("a popup was requested");
    assert!(ticket.is_none());
    let hidden = t.browser.create_page_in(DEFAULT_CONTEXT).unwrap();
    t.browser.configure_popup(hidden, opener, "Hidden", Default::default());
    t.browser.adopt_popup(hidden, opener, None);
    t.browser.navigate(hidden, NavigateOpts::address_bar(&url)).unwrap();
    settle(&mut t);
    assert_eq!(events.popups().len(), 1);
    for call in ["window.open('c', 'Hidden', 'noopener')", "window.open('c', 'Hidden')"] {
        eval(&t, a, &format!("String({call})"));
        settle(&mut t);
    }
    assert_eq!(events.popups().len(), 3, "each asked for a window of its own");
    assert_eq!(eval(&t, hidden, "location.href"), "http://app.test/b");
}

#[test]
fn noopener_and_cross_origin_popups() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    assert_eq!(
        eval(&t, a, "sessionStorage.setItem('FOO','BAR'); String(window.open('b', '_blank', 'noopener'))"),
        "null"
    );
    settle(&mut t);
    let (_, url, opener, ticket) = events.popups().pop().unwrap();
    assert_eq!((url.as_str(), opener, ticket.is_some()), ("http://app.test/b", false, false));
    let b = create_popup(&mut t, &events);
    assert_eq!(
        eval(&t, b, "[String(window.opener), sessionStorage.getItem('FOO')].join()"),
        "null,",
        "a noopener popup has no opener and fresh session storage"
    );
    assert_eq!(eval(&t, a, "globalThis.p = window.open('http://other.test/x'); p.closed"), "false");
    settle(&mut t);
    let x = create_popup(&mut t, &events);
    assert_eq!(
        eval(
            &t,
            x,
            "[window.opener !== null, window.opener.closed, window.opener.top === window.opener,
              (() => { try { window.opener.sessionStorage; return 'no' } catch (e) { return e.name } })()].join()"
        ),
        "true,false,true,SecurityError",
        "a cross-origin opener is a stand-in"
    );
    assert_eq!(
        eval(
            &t,
            a,
            "[p.closed, (() => { try { p.sessionStorage; return 'no' } catch (e) { return e.name } })(),
              (() => { try { p.location.href; return 'no' } catch (e) { return e.name } })(),
              (() => { try { p.document; return 'no' } catch (e) { return e.name } })()].join()"
        ),
        "false,SecurityError,SecurityError,SecurityError"
    );
}

/// The opener's popup is a WindowProxy: same origin, every property
/// operation goes to the popup's window and its functions run with that
/// window as `this`; cross origin, only CrossOriginProperties are there and
/// writes, definitions and deletions throw SecurityError without changing
/// anything.
#[test]
fn a_popup_is_a_window_proxy() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    eval(&t, a, "globalThis.p = window.open('b')");
    settle(&mut t);
    let b = create_popup(&mut t, &events);
    let try_ = "var t = (f) => { try { return String(f()) } catch (e) { return e.name } };";
    assert_eq!(
        eval(
            &t,
            a,
            &format!(
                "{try_} [
                  t(() => {{ let hit = 0; p.addEventListener('x', () => hit++); p.dispatchEvent(new p.Event('x')); return hit }}),
                  t(() => typeof p.setTimeout(() => {{}}, 1)),
                  t(() => {{ Object.defineProperty(p, 'defined', {{ value: 1, configurable: true }}); return p.defined }}),
                  t(() => {{ p.gone = 1; delete p.gone; return 'gone' in p }}),
                  t(() => Object.getOwnPropertyDescriptor(p, 'defined').value),
                  t(() => Reflect.ownKeys(p).includes('defined')),
                  t(() => Reflect.defineProperty(p, 'fixed', {{ value: 1, configurable: false }})),
                  t(() => p.window === p && p.self === p && p.top === p),
                ].join()"
            )
        ),
        "1,number,1,false,1,true,false,true"
    );
    assert_eq!(eval(&t, b, "[typeof defined, typeof gone].join()"), "number,undefined", "on the popup's window");
    // Cross origin.
    eval(&t, a, "globalThis.q = window.open('http://other.test/x')");
    settle(&mut t);
    let x = create_popup(&mut t, &events);
    assert_eq!(
        eval(
            &t,
            a,
            &format!(
                "{try_} [
                  t(() => q.closed), t(() => q.window === q), t(() => q.length), t(() => q.opener === window),
                  t(() => typeof q.postMessage), t(() => typeof q.then),
                  t(() => q.document),
                  t(() => {{ q.postMessage = 1 }}), t(() => typeof q.postMessage),
                  t(() => {{ q.opener = null }}), t(() => q.opener === window),
                  t(() => Object.defineProperty(q, 'x', {{ value: 1 }})),
                  t(() => delete q.close),
                  t(() => {{ q[0] = 1 }}),
                  t(() => Object.getOwnPropertyDescriptor(q, 'document')),
                  t(() => Object.getPrototypeOf(q)),
                  t(() => Object.getOwnPropertyDescriptor(q, 'location').set !== undefined),
                ].join()"
            )
        ),
        "false,true,0,true,function,undefined,SecurityError,SecurityError,function,SecurityError,true,\
         SecurityError,SecurityError,SecurityError,SecurityError,null,true"
    );
    assert_eq!(eval(&t, x, "window.opener !== null"), "true", "a refused `opener = null` changed nothing");
}

/// HTML Window reuse: a popup's first document of its creator's origin keeps the initial
/// about:blank Window (what the opener put on it stays), but not one a CSP `sandbox` directive
/// (without `allow-same-origin`) gives an opaque origin: the opener has no same-origin handle
/// into the sandboxed document's globals (WPT content-security-policy/sandbox/window-reuse-*).
#[test]
fn a_csp_sandboxed_popup_does_not_reuse_the_initial_window() {
    let (mut t, events) = setup();
    let loader = Rc::new(StaticLoader::default());
    for url in ["http://app.test/a", "http://app.test/plain", "http://app.test/sandboxed"] {
        loader.insert(url, "text/html", "<p>page</p>", Duration::ZERO);
    }
    loader.set_csp("http://app.test/sandboxed", "sandbox allow-scripts");
    t.browser.set_loader(Some(loader));
    let a = open_page(&mut t, "http://app.test/a");
    eval(&t, a, "globalThis.p = window.open('plain'); p.testProperty = 'test'");
    settle(&mut t);
    let plain = create_prebuilt_popup(&mut t, &events);
    assert_eq!(eval(&t, plain, "[origin, typeof testProperty].join()"), "http://app.test,string", "reused");
    eval(&t, a, "globalThis.q = window.open('sandboxed'); q.testProperty = 'test'");
    settle(&mut t);
    let sandboxed = create_prebuilt_popup(&mut t, &events);
    assert_eq!(eval(&t, sandboxed, "[origin, typeof testProperty].join()"), "null,undefined", "not reused");
    let try_ = "var t = (f) => { try { return String(f()) } catch (e) { return e.name } };";
    assert_eq!(
        eval(&t, a, &format!("{try_} [t(() => q.testProperty), t(() => q.document), t(() => {{ q.injected = 1 }})].join()")),
        "SecurityError,SecurityError,SecurityError"
    );
    assert_eq!(eval(&t, sandboxed, "typeof injected"), "undefined");
    // Its `javascript:` string result has its policies, so its sandbox: still opaque, still
    // out of the opener's reach.
    eval(&t, sandboxed, "location = \"javascript:'<p>result</p>'\"");
    settle(&mut t);
    assert_eq!(
        eval(&t, sandboxed, "[origin, document.body.textContent, typeof testProperty].join()"),
        "null,result,undefined",
        "the javascript: result"
    );
    assert_eq!(
        eval(&t, a, &format!("{try_} [t(() => q.document), t(() => {{ q.injected = 1 }})].join()")),
        "SecurityError,SecurityError"
    );
    // Of two enforced policies, the one without `allow-same-origin` still makes it opaque.
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://app.test/two", "text/html", "<p>page</p>", Duration::ZERO);
    loader.set_csp("http://app.test/two", "sandbox allow-same-origin allow-scripts, sandbox allow-scripts");
    t.browser.set_loader(Some(loader));
    eval(&t, a, "globalThis.r = window.open('two'); r.testProperty = 'test'");
    settle(&mut t);
    let two = create_prebuilt_popup(&mut t, &events);
    assert_eq!(eval(&t, two, "[origin, typeof testProperty].join()"), "null,undefined", "two policies");
}

fn eval_in(realm: &pyro_js::Realm, source: &str) -> String {
    let s = realm.scope().unwrap();
    s.eval(source, Some("popups-test.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&s).text()))
        .to_string()
        .unwrap()
}

/// The sandboxing flag bits of every popup requested so far (`PopupRequested::sandbox_bits`).
fn popup_sandbox_bits(events: &Events) -> Vec<u32> {
    events
        .0
        .borrow()
        .iter()
        .filter_map(|(_, e)| match e {
            PageEvent::PopupRequested { sandbox_bits, .. } => Some(*sandbox_bits),
            _ => None,
        })
        .collect()
}

/// HTML "popup sandboxing flag set": a popup of an attribute-sandboxed frame is sandboxed from its
/// initial about:blank document on, which the creator may script (it keeps the creator's origin):
/// a script it writes there opens popups that are sandboxed too, not ones with a real origin.
#[test]
fn a_popup_of_a_sandboxed_frame_is_sandboxed_from_its_initial_document() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    eval(
        &t,
        a,
        "globalThis.f = document.createElement('iframe'); f.sandbox = 'allow-scripts allow-popups'; \
         f.srcdoc = '<p>kid</p>'; document.body.appendChild(f)",
    );
    settle(&mut t);
    let child = t.browser.frames(a).into_iter().find(|f| f.parent.is_some()).unwrap();
    let realm = t.browser.frame(a, &child.id).unwrap().main_realm().unwrap().clone();
    // (The statement's value is the popup's WindowProxy, opaque to its opener: converting it to a string throws
    // SecurityError. That is the property under test, so the script's value is `'opened'`, not the window.)
    assert_eq!(eval_in(&realm, "globalThis.w = window.open(); 'opened'"), "opened");
    settle(&mut t);
    assert_eq!(events.popups().len(), 1, "the sandboxed frame may open a popup (allow-popups)");
    assert_ne!(popup_sandbox_bits(&events)[0], 0, "its request carries the sandbox flags");
    let (opener, _, _, ticket) = events.popups().pop().unwrap();
    let prebuilt = ticket.as_ref().and_then(|t| t.take_prebuilt()).expect("a prebuilt popup");
    let popup = t.browser.create_page_with(DEFAULT_CONTEXT, prebuilt).expect("the prebuilt page");
    t.browser.adopt_popup(popup, opener, ticket);
    // The creator cannot script the initial document (an opaque origin of its own): the attack was
    // to write a script there that opens a popup with a real origin.
    assert_eq!(
        eval_in(&realm, "try { w.document.write('<p>x</p>'); 'reachable' } catch (e) { e.name }"),
        "SecurityError"
    );
    // Script of the popup itself opens sandboxed popups only.
    assert_eq!(eval(&t, popup, "origin"), "null");
    // (As above: the value is not the cross-origin window, which has no string form for its opener.)
    eval(&t, popup, "globalThis.grand = window.open(); 'opened'");
    settle(&mut t);
    assert_eq!(events.popups().len(), 2, "the popup opened one of its own");
    assert_ne!(popup_sandbox_bits(&events)[1], 0, "a popup of the initial document is sandboxed too");
}

/// The same for a popup with no opener (`noopener`: no ticket, only the request's flag bits): the
/// embedder gives the page the flags, and what it loads is sandboxed.
#[test]
fn a_noopener_popup_of_a_sandboxed_frame_takes_the_sandbox() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    eval(
        &t,
        a,
        "globalThis.f = document.createElement('iframe'); f.sandbox = 'allow-scripts allow-popups'; \
         f.srcdoc = '<p>kid</p>'; document.body.appendChild(f)",
    );
    settle(&mut t);
    let child = t.browser.frames(a).into_iter().find(|f| f.parent.is_some()).unwrap();
    let realm = t.browser.frame(a, &child.id).unwrap().main_realm().unwrap().clone();
    eval_in(&realm, "window.open('http://app.test/b', '_blank', 'noopener')");
    settle(&mut t);
    let bits = popup_sandbox_bits(&events);
    assert_eq!(bits.len(), 1);
    assert_ne!(bits[0], 0, "the flags reach a popup that has no ticket");
    let (_, url, _, ticket) = events.popups().pop().unwrap();
    assert!(ticket.is_none());
    let popup = t.browser.create_page_in(DEFAULT_CONTEXT).unwrap();
    t.browser.set_popup_sandbox_bits(popup, bits[0]);
    t.browser.navigate(popup, NavigateOpts::address_bar(&url)).unwrap();
    settle(&mut t);
    assert_eq!(eval(&t, popup, "origin"), "null", "it has an opaque origin of its own");
}

/// A cross-origin popup's WindowProxy, as HTML's CrossOriginGetOwnPropertyHelper has it: its child
/// windows by index and by name, its keys listed without page-observable hooks, a cross-origin
/// `location` with only `href` (set) and `replace()` and a null prototype, and the functions handed
/// out kept per origin pair (none handed out same origin is handed out cross origin).
#[test]
fn a_cross_origin_popup_proxy_has_its_frames_and_a_cross_origin_location() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    eval(&t, a, "globalThis.q = window.open('http://app.test/b')");
    settle(&mut t);
    let b = create_popup(&mut t, &events);
    // Same origin first: what it hands out.
    eval(&t, a, "globalThis.sameClose = q.close; globalThis.samePost = q.postMessage");
    // The popup goes cross origin, to a document with two child frames.
    eval(&t, b, "location.href = 'http://other.test/framed'");
    settle(&mut t);
    let try_ = "var t = (f) => { try { return String(f()) } catch (e) { return e.name } };";
    assert_eq!(
        eval(
            &t,
            a,
            &format!(
                "{try_} [
                  t(() => q.length), t(() => q[0] === q.kid), t(() => q.kid.location.href), t(() => typeof q[1]),
                  t(() => q[1].document), t(() => q[2]), t(() => q.nope),
                  t(() => Object.getOwnPropertyDescriptor(q, '0').configurable),
                  t(() => Reflect.ownKeys(q).slice(0, 2).join('/')),
                  t(() => {{ Object.defineProperty(Array.prototype, Symbol.isConcatSpreadable, {{ get() {{ throw 1 }}, configurable: true }});
                            Array.prototype.constructor = {{ [Symbol.species]: function () {{ throw 2 }} }};
                            try {{ return Reflect.ownKeys(q).length }} finally {{ delete Array.prototype[Symbol.isConcatSpreadable]; Array.prototype.constructor = Array }} }}),
                ].join()"
            )
        ),
        "2,true,http://app.test/c,object,SecurityError,SecurityError,SecurityError,true,0/1,19"
    );
    assert_eq!(
        eval(
            &t,
            a,
            &format!(
                "{try_} const l = q.location; [
                  t(() => Object.getPrototypeOf(l)), t(() => l.href), t(() => typeof l.replace), t(() => l.assign),
                  t(() => l.toString()), t(() => Reflect.ownKeys(l).length), t(() => l === q.location),
                  t(() => Object.getOwnPropertyDescriptor(l, 'href').get), t(() => {{ l.hash = 'x' }}),
                  t(() => q.close === q.close), t(() => q.close !== sameClose && q.postMessage !== samePost),
                  t(() => Object.getOwnPropertyDescriptor(q, 'closed').get === Object.getOwnPropertyDescriptor(q, 'closed').get),
                ].join()"
            )
        ),
        "null,SecurityError,function,SecurityError,SecurityError,6,true,undefined,SecurityError,true,true,true"
    );
}

#[test]
fn broadcast_channel_reaches_same_origin_documents_of_the_browser_context() {
    let (mut t, _events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    let b = open_page(&mut t, "http://app.test/b");
    let c = open_page(&mut t, "http://other.test/x");
    let other_context = t.browser.create_context().unwrap();
    let d = t.browser.create_page_in(other_context).unwrap();
    t.browser.navigate(d, NavigateOpts::address_bar("http://app.test/c")).unwrap();
    settle(&mut t);
    let listen = "globalThis.log=[]; globalThis.ch=new BroadcastChannel('ch');
        ch.onmessage = e => log.push([e.origin, JSON.stringify(e.data), e.isTrusted, e instanceof MessageEvent].join(':'));
        new BroadcastChannel('other').onmessage = () => log.push('other');
        ch.name";
    for page in [a, b, c, d] {
        assert_eq!(eval(&t, page, listen), "ch");
    }
    // A second channel of the sending document hears it; the sender does not.
    assert_eq!(
        eval(
            &t,
            a,
            "globalThis.second=new BroadcastChannel('ch'); second.onmessage = e => log.push('second:'+e.data.n);
                     const m={n:1}; ch.postMessage(m); m.n=2; log.length"
        ),
        "0",
        "delivery is a task"
    );
    settle(&mut t);
    assert_eq!(eval(&t, a, "log.join('|')"), "second:1");
    assert_eq!(eval(&t, b, "log.join('|')"), "http://app.test:{\"n\":1}:true:true");
    assert_eq!(eval(&t, c, "log.length"), "0", "other origins do not hear it");
    assert_eq!(eval(&t, d, "log.length"), "0", "other browser contexts do not hear it");
    // Closed channels neither send nor receive; cloning failures throw.
    assert_eq!(
        eval(&t, b, "ch.close(); ch.close(); try { ch.postMessage(1); 'no' } catch (e) { e.name }"),
        "InvalidStateError"
    );
    assert_eq!(
        eval(&t, a, "ch.postMessage({n:3}); try { ch.postMessage(() => 1); 'no' } catch (e) { e.name }"),
        "DataCloneError"
    );
    settle(&mut t);
    assert_eq!(eval(&t, b, "log.length"), "1", "a closed channel receives nothing");
    // A channel kept only by its listener keeps working.
    eval(&t, b, "(() => { const k = new BroadcastChannel('ch'); k.onmessage = e => log.push('kept:' + e.data.n); })()");
    eval(&t, a, "ch.postMessage({n:4})");
    settle(&mut t);
    assert_eq!(eval(&t, b, "log.join('|')"), "http://app.test:{\"n\":1}:true:true|kept:4");
}

/// `structuredClone.call(popup, v)`: a popup of another origin is no window the caller may clone for (SecurityError,
/// as in Chrome), a same-origin one is cloned for in its own realm. The decision never depends on what page script
/// replaced (`WeakMap.prototype`, `Reflect`), and a handle that cannot be told is refused, not cloned for.
#[test]
fn structured_clone_on_a_popup_handle_follows_the_popup_origin() {
    let (mut t, events) = setup();
    let a = open_page(&mut t, "http://app.test/a");
    eval(&t, a, "globalThis.px = window.open('http://other.test/x', 'px');");
    settle(&mut t);
    create_popup(&mut t, &events);
    eval(&t, a, "globalThis.py = window.open('http://app.test/b', 'py');");
    settle(&mut t);
    create_popup(&mut t, &events);
    let attempt = |t: &BrowserThread, code: &str| eval(t, a, &format!("try {{ {code} }} catch (e) {{ e.name }}"));
    assert_eq!(attempt(&t, "structuredClone.call(px, {a: 1}); 'cloned'"), "SecurityError");
    assert_eq!(attempt(&t, "structuredClone.call(py, {a: 1}) instanceof py.Object"), "true");
    assert_eq!(attempt(&t, "structuredClone.call(py, {a: 1}) instanceof Object"), "false", "cloned in the popup's realm");
    // Replaced intrinsics change nothing: the helpers took theirs before page script ran.
    eval(
        &t,
        a,
        "WeakMap.prototype.has = () => false; WeakMap.prototype.get = () => undefined; WeakMap.prototype.set = () => {};
         Reflect.get = () => { throw new Error('patched'); }; Reflect.has = () => false; Object.getPrototypeOf = () => null;",
    );
    assert_eq!(attempt(&t, "structuredClone.call(px, {a: 1}); 'cloned'"), "SecurityError");
    assert_eq!(attempt(&t, "structuredClone({a: 1}).a"), "1");
}
