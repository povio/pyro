//! Speculation-rules prerender: a rule starts a hidden page the embedder never hears of, a
//! navigation of the initiator to its URL activates it (the tab's id then names it), and
//! anything else leaves it to be discarded. Counters, never wall-clock.
use pyro_browser::{NavigateOpts, PageEvent, PageId, PageObserver, StaticLoader};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Pages(RefCell<Vec<(PageId, PageEvent)>>);
impl PageObserver for Pages {
    fn on_page_event(&self, page: PageId, event: &PageEvent) {
        self.0.borrow_mut().push((page, event.clone()));
    }
}

fn eval(t: &pyro_browser::BrowserThread, page: PageId, source: &str) -> String {
    let s = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().scope().unwrap();
    s.eval(source, Some("prerender-test.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&s).text()))
        .to_string()
        .unwrap()
}

fn settle(t: &mut pyro_browser::BrowserThread) {
    assert_eq!(t.run_until_idle(Some(Instant::now() + Duration::from_secs(5))), pyro_runtime::RunOutcome::Idle);
}

fn setup() -> (pyro_browser::BrowserThread, Rc<Pages>, PageId) {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    for url in ["https://app.test/init", "https://app.test/next", "https://app.test/other"] {
        loader.insert(url, "text/html", "<title>t</title><p>page</p>", Duration::ZERO);
    }
    t.browser.set_loader(Some(loader));
    let events = Rc::new(Pages::default());
    t.browser.set_observer(Some(events.clone()));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("https://app.test/init")).unwrap();
    settle(&mut t);
    (t, events, page)
}

const RULE: &str = "const s = document.createElement('script'); s.type = 'speculationrules'; \
    s.text = JSON.stringify({prerender: [{source: 'list', urls: ['https://app.test/next']}]}); \
    document.head.append(s); 'ok'";

#[test]
fn a_page_without_prerender_rules_starts_nothing() {
    let (mut t, _events, page) = setup();
    eval(&t, page, "const s = document.createElement('script'); s.type = 'speculationrules'; \
        s.text = JSON.stringify({prefetch: [{source: 'list', urls: ['https://app.test/next']}]}); document.head.append(s); 'ok'");
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats(), Default::default());
    assert_eq!(t.browser.pages.len(), 1);
    assert_eq!(t.browser.prerender_aliases(), 0);
}

#[test]
fn a_prerender_is_silent_then_activated_by_the_navigation_that_asks_for_it() {
    let (mut t, events, tab) = setup();
    assert_eq!(eval(&t, tab, "String(document.prerendering)"), "false");
    eval(&t, tab, RULE);
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats().started, 1);
    // A second page exists, and the embedder never heard of it.
    assert_eq!(t.browser.pages.len(), 2);
    let hidden = t.browser.pages.iter().map(|p| p.id).find(|id| *id != tab).unwrap();
    assert!(events.0.borrow().iter().all(|(page, _)| *page == tab), "events of the prerender reached the embedder");
    assert_eq!(eval(&t, hidden, "[document.prerendering, document.visibilityState, document.hasFocus(), location.href].join()"), "true,hidden,false,https://app.test/next");
    assert_eq!(eval(&t, hidden, "String(performance.getEntriesByType('navigation')[0].activationStart)"), "0");
    let before = events.0.borrow().len();
    // The initiator navigates to it.
    eval(&t, hidden, "window.__changes = 0; document.addEventListener('prerenderingchange', () => window.__changes++); 'ok'");
    eval(&t, tab, "location.href = 'https://app.test/next'; 'ok'");
    settle(&mut t);
    let stats = t.browser.prerender_stats();
    assert_eq!((stats.started, stats.activated, stats.discarded), (1, 1, 0));
    // One page is left and the tab's id names it, as does the id the prerender was made with.
    assert_eq!(t.browser.pages.len(), 1);
    assert_eq!(t.browser.prerender_aliases(), 1);
    assert_eq!(t.browser.page(tab).unwrap().id, hidden);
    assert_eq!(eval(&t, tab, "[document.prerendering, document.visibilityState, location.href, history.length, window.__changes].join()"), "false,visible,https://app.test/next,2,1");
    assert!(eval(&t, tab, "String(performance.getEntriesByType('navigation')[0].activationStart > 0)") == "true");
    // From now on its events are the tab's.
    let after = events.0.borrow();
    assert!(after[before..].iter().all(|(page, _)| *page == tab));
    assert!(after[before..].iter().any(|(_, e)| matches!(e, PageEvent::FrameNavigated { url, .. } if url == "https://app.test/next")));
    drop(after);
    // The tab can be navigated, and closed, under its old id.
    t.browser.navigate(tab, NavigateOpts::address_bar("https://app.test/other")).unwrap();
    settle(&mut t);
    assert_eq!(eval(&t, tab, "location.href"), "https://app.test/other");
    assert!(t.browser.close_page(tab));
    assert!(t.browser.pages.is_empty());
    assert_eq!(t.browser.prerender_aliases(), 0);
}

#[test]
fn a_navigation_elsewhere_discards_the_prerender() {
    let (mut t, _events, tab) = setup();
    eval(&t, tab, RULE);
    settle(&mut t);
    assert_eq!(t.browser.pages.len(), 2);
    eval(&t, tab, "location.href = 'https://app.test/other'; 'ok'");
    settle(&mut t);
    let stats = t.browser.prerender_stats();
    assert_eq!((stats.started, stats.activated, stats.discarded), (1, 0, 1));
    assert_eq!(t.browser.pages.len(), 1);
    assert_eq!(t.browser.prerender_aliases(), 0);
}

#[test]
fn a_sandboxed_initiator_starts_no_prerender() {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    for url in ["https://app.test/init", "https://app.test/next"] {
        loader.insert(url, "text/html", "<title>t</title>", Duration::ZERO);
    }
    // A CSP `sandbox` gives the initiator an opaque origin: its URL's origin says nothing.
    loader.set_csp("https://app.test/init", "sandbox allow-scripts");
    t.browser.set_loader(Some(loader));
    let tab = t.browser.create_page().unwrap();
    t.browser.navigate(tab, NavigateOpts::address_bar("https://app.test/init")).unwrap();
    settle(&mut t);
    eval(&t, tab, RULE);
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats().started, 0);
    assert_eq!(t.browser.pages.len(), 1);
}

#[test]
fn an_initiator_whose_script_was_switched_off_starts_no_prerender() {
    let (mut t, _events, tab) = setup();
    eval(&t, tab, RULE);
    // (The rule is read in a task of its own, after this.)
    assert!(t.browser.set_script_execution_disabled(tab, true));
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats().started, 0);
    assert_eq!(t.browser.pages.len(), 1);
}

#[test]
fn a_prerendered_page_that_navigates_itself_is_discarded() {
    let (mut t, _events, tab) = setup();
    eval(&t, tab, RULE);
    settle(&mut t);
    let hidden = t.browser.pages.iter().map(|p| p.id).find(|id| *id != tab).unwrap();
    // The page's own script navigates it (a same-origin URL: still no, after its first commit).
    eval(&t, hidden, "location.href = 'https://app.test/other'; 'ok'");
    settle(&mut t);
    let stats = t.browser.prerender_stats();
    assert_eq!((stats.started, stats.activated, stats.discarded), (1, 0, 1));
    assert_eq!(t.browser.pages.len(), 1);
    // The initiator's navigation to the URL is an ordinary one.
    eval(&t, tab, "location.href = 'https://app.test/next'; 'ok'");
    settle(&mut t);
    assert_eq!(eval(&t, tab, "[document.prerendering, location.href].join()"), "false,https://app.test/next");
    assert_eq!(t.browser.prerender_stats().activated, 0);
}

#[test]
fn a_prerender_with_an_isolating_opener_policy_is_not_activated() {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    for url in ["https://app.test/init", "https://app.test/next"] {
        loader.insert(url, "text/html", "<title>t</title>", Duration::ZERO);
    }
    // The prerendered page asks to be isolated from what the tab shows: a browsing context group
    // switch, so the navigation is an ordinary one.
    loader.set_coop("https://app.test/next", "same-origin");
    t.browser.set_loader(Some(loader));
    let tab = t.browser.create_page().unwrap();
    t.browser.navigate(tab, NavigateOpts::address_bar("https://app.test/init")).unwrap();
    settle(&mut t);
    eval(&t, tab, RULE);
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats().started, 1);
    eval(&t, tab, "location.href = 'https://app.test/next'; 'ok'");
    settle(&mut t);
    let stats = t.browser.prerender_stats();
    assert_eq!((stats.activated, stats.discarded), (0, 1));
    assert_eq!(t.browser.pages.len(), 1);
    assert_eq!(eval(&t, tab, "location.href"), "https://app.test/next");
}

#[test]
fn a_prerender_that_asked_to_leave_cannot_be_claimed_before_its_discard_runs() {
    let (mut t, _events, tab) = setup();
    eval(&t, tab, RULE);
    settle(&mut t);
    let hidden = t.browser.pages.iter().map(|p| p.id).find(|id| *id != tab).unwrap();
    // Both navigations are queued before either runs: the prerendered page's own (its gate marks the
    // entry and queues the discard) and the initiator's to the prerendered URL, which runs before that
    // discard did.
    eval(&t, hidden, "location.href = 'https://app.test/other'; 'ok'");
    eval(&t, tab, "location.href = 'https://app.test/next'; 'ok'");
    settle(&mut t);
    let stats = t.browser.prerender_stats();
    assert_eq!((stats.started, stats.activated, stats.discarded), (1, 0, 1));
    assert_eq!(t.browser.pages.len(), 1);
    assert_eq!(eval(&t, tab, "[document.prerendering, location.href].join()"), "false,https://app.test/next");
}

/// A tab showing `init` whose first rendering update ran (only a revealed document has a state to
/// transition from), a prerender of `next` (a response with `next_csp`, when given) and the navigation
/// that activates it. Returns what the activated document's `pagereveal` listener (registered while it
/// prerendered) saw: `"<viewTransition present>,<times fired>"`.
fn activated_reveal(init: &str, next: &str, next_csp: Option<&str>) -> String {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    loader.insert("https://app.test/init", "text/html", init, Duration::ZERO);
    loader.insert("https://app.test/next", "text/html", next, Duration::ZERO);
    if let Some(policy) = next_csp {
        loader.set_csp("https://app.test/next", policy);
    }
    t.browser.set_loader(Some(loader));
    let tab = t.browser.create_page().unwrap();
    t.browser.navigate(tab, NavigateOpts::address_bar("https://app.test/init")).unwrap();
    settle(&mut t);
    eval(&t, tab, "requestAnimationFrame(() => { window.__frame = true }); 'ok'");
    settle(&mut t);
    assert_eq!(eval(&t, tab, "String(window.__frame)"), "true", "the initiator was never revealed");
    eval(&t, tab, RULE);
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats().started, 1);
    eval(&t, tab, "location.href = 'https://app.test/next'; 'ok'");
    settle(&mut t);
    assert_eq!(t.browser.prerender_stats().activated, 1);
    eval(&t, tab, "[window.__vt, window.__reveals].join()")
}

const OPT_IN: &str = "@view-transition { navigation: auto }";
const REVEAL_PROBE: &str =
    "addEventListener('pagereveal', e => { window.__vt = String(!!e.viewTransition); window.__reveals = (window.__reveals || 0) + 1; });";

fn page_with(style: &str, script: &str) -> String {
    format!("<style>{style}</style><script>{script}</script><p>page</p>")
}

#[test]
fn an_activated_prerender_gets_the_old_documents_view_transition() {
    let init = page_with(OPT_IN, "");
    let next = page_with(OPT_IN, REVEAL_PROBE);
    assert_eq!(activated_reveal(&init, &next, None), "true,1");
}

#[test]
fn an_activated_prerender_that_did_not_opt_in_gets_no_view_transition() {
    let init = page_with(OPT_IN, "");
    let next = page_with("", REVEAL_PROBE);
    assert_eq!(activated_reveal(&init, &next, None), "false,1");
}

#[test]
fn a_document_that_did_not_opt_in_hands_nothing_to_an_activated_prerender() {
    let init = page_with("", "");
    let next = page_with(OPT_IN, REVEAL_PROBE);
    assert_eq!(activated_reveal(&init, &next, None), "false,1");
}

#[test]
fn a_prerender_sandboxed_by_its_response_gets_no_view_transition() {
    // An opaque origin never takes the old document's pixels.
    let init = page_with(OPT_IN, "");
    let next = page_with(OPT_IN, REVEAL_PROBE);
    assert_eq!(activated_reveal(&init, &next, Some("sandbox allow-scripts")), "false,1");
}
