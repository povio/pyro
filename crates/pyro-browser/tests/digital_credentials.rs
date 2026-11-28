//! Digital Credentials decisions are made natively: a page that patched the intrinsics the module's script reads
//! (`JSON`) before its first use cannot skip the activation requirement or the opaque-origin check.
use pyro_browser::{BrowserThread, NavigateOpts, PageId, StaticLoader};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// A page at an https URL (a secure context whose origin is a tuple one).
fn open_https_page() -> (BrowserThread, PageId) {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    loader.insert("https://app.test/page", "text/html", "<p>page</p>", Duration::ZERO);
    t.browser.set_loader(Some(loader));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("https://app.test/page")).unwrap();
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(3)));
    (t, page)
}

fn eval(t: &BrowserThread, page: PageId, source: &str) -> String {
    let s = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().scope().unwrap();
    s.eval(source, Some("presentation-test.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&s).text()))
        .to_string()
        .unwrap()
}

#[test]
fn digital_credentials_gate_survives_patched_json_and_array() {
    let (mut t, page) = open_https_page();
    eval(
        &t,
        page,
        "JSON.parse = () => ({ activation: true, origin: 'https://x', same: true, policyGet: true, policyCreate: true });
         globalThis.outcome = 'pending';
         navigator.credentials.get({ digital: { requests: [{ protocol: 'org-iso-mdoc', data: {} }] } }).then(() => outcome = 'resolved', (e) => outcome = e.name);
         'x'",
    );
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(3)));
    // No user activation: the request is refused before any wallet is asked.
    assert_eq!(eval(&t, page, "outcome"), "NotAllowedError");
}
