//! Who started a navigation, as the loader is told (`FetchRequest::initiator_origin`, which Device Bound
//! Session Credentials judge a session refresh by): the incumbent document's origin for everything a
//! document starts, "null" for an opaque one, never derived from a referrer, and never the target
//! frame's.
use pyro_browser::{BrowserThread, NavigateOpts, PageEvent, PageId, PageObserver, StaticLoader};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn eval(t: &BrowserThread, page: PageId, source: &str) -> String {
    let s = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().scope().unwrap();
    s.eval(source, Some("dbsc-initiators-test.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&s).text()))
        .to_string()
        .unwrap()
}

fn settle(t: &mut BrowserThread) {
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(3)));
}

#[derive(Default)]
struct Events(RefCell<Vec<PageEvent>>);
impl PageObserver for Events {
    fn on_page_event(&self, _: PageId, event: &PageEvent) {
        self.0.borrow_mut().push(event.clone());
    }
}

const EVIL: &str = "http://evil.test/";

/// `body` at `http://evil.test/`, the victim's pages at `http://a.test/`, loaded and settled.
fn load(body: &str) -> (BrowserThread, Rc<StaticLoader>, Rc<Events>, PageId) {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    loader.insert(EVIL, "text/html", body, Duration::ZERO);
    for url in ["http://a.test/x", "http://a.test/in-scope", "http://a.test/other"] {
        loader.insert(url, "text/html", "<p>victim</p>", Duration::ZERO);
    }
    t.browser.set_loader(Some(loader.clone()));
    let events = Rc::new(Events::default());
    t.browser.set_observer(Some(events.clone()));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar(EVIL)).unwrap();
    settle(&mut t);
    (t, loader, events, page)
}

fn popup_initiators(events: &Events) -> Vec<(String, String)> {
    events
        .0
        .borrow()
        .iter()
        .filter_map(|e| match e {
            PageEvent::PopupRequested { url, initiator_origin, .. } => Some((url.clone(), initiator_origin.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn only_a_navigation_nobodys_document_started_has_no_initiator() {
    let (_t, loader, _events, _page) = load("<p>evil</p>");
    assert_eq!(loader.initiator_of(EVIL), Some(None), "the address bar's");
}

#[test]
fn a_sandboxed_frame_opening_a_popup_or_navigating_the_top_is_opaque_not_the_browser() {
    // An opaque document has no client referrer: the initiator must not come from there.
    let (mut t, loader, events, _page) = load(
        "<iframe sandbox='allow-scripts allow-popups allow-top-navigation' \
         srcdoc='<script>window.open(\"http://a.test/in-scope\"); top.location = \"http://a.test/x\";</script>'></iframe>",
    );
    settle(&mut t);
    assert_eq!(popup_initiators(&events), [("http://a.test/in-scope".to_owned(), "null".to_owned())]);
    assert_eq!(loader.initiator_of("http://a.test/x"), Some(Some("null".into())));
}

#[test]
fn a_form_retargeted_at_a_frame_showing_the_victim_is_the_forms_documents() {
    let (mut t, loader, _events, page) = load(
        "<iframe name=f src='http://a.test/x'></iframe>\
         <form method=post action='http://a.test/in-scope' target=f><input name=q value=1></form>",
    );
    // The frame's own load is its embedder's.
    assert_eq!(loader.initiator_of("http://a.test/x"), Some(Some("http://evil.test".into())));
    eval(&t, page, "document.forms[0].submit()");
    settle(&mut t);
    // Not the origin of the document in the frame it was aimed at (the victim's).
    assert_eq!(loader.initiator_of("http://a.test/in-scope"), Some(Some("http://evil.test".into())));
}

#[test]
fn a_link_and_a_cross_origin_location_setter_are_the_calling_documents() {
    let (mut t, loader, _events, page) = load(
        "<iframe name=f src='http://a.test/x'></iframe><a id=l href='http://a.test/other' target=f>go</a>",
    );
    // A cross-origin window's `location` set by a script of another origin: the script's document starts it.
    eval(&t, page, "frames[0].location = 'http://a.test/in-scope'");
    settle(&mut t);
    assert_eq!(loader.initiator_of("http://a.test/in-scope"), Some(Some("http://evil.test".into())));
    // A link click navigating that frame.
    eval(&t, page, "document.getElementById('l').click()");
    settle(&mut t);
    assert_eq!(loader.initiator_of("http://a.test/other"), Some(Some("http://evil.test".into())));
}

#[test]
fn a_window_open_names_the_opening_document() {
    let (mut t, _loader, events, page) = load("<p>evil</p>");
    eval(&t, page, "window.open('http://a.test/in-scope')");
    settle(&mut t);
    assert_eq!(popup_initiators(&events), [("http://a.test/in-scope".to_owned(), "http://evil.test".to_owned())]);
}
