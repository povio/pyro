//! Presentation API decisions are made natively: a page that patched the intrinsics the module's script reads
//! (`URL`, `Array`) before its first use cannot change them.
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
fn presentation_request_verdicts_survive_patched_intrinsics() {
    let (t, page) = open_https_page();
    // Everything the module's script could have used for a decision is broken before its first use.
    eval(
        &t,
        page,
        "globalThis.RealURL = URL; URL = class { constructor() { throw new Error('patched'); } };
         Array.prototype.some = () => false; Array.prototype.filter = () => [1]; Array.prototype.includes = () => true;
         Array.from = () => [];
         globalThis.verdict = (u) => { try { new PresentationRequest(u); return 'ok'; } catch (e) { return e.name; } }; 'x'",
    );
    assert_eq!(eval(&t, page, "verdict('https://example.org/p')"), "ok");
    assert_eq!(eval(&t, page, "verdict('http://example.org/p')"), "SecurityError");
    assert_eq!(eval(&t, page, "verdict(['https://example.org/', 'http://example.org/'])"), "SecurityError");
    assert_eq!(eval(&t, page, "verdict('ftp://example.org/')"), "NotSupportedError");
    assert_eq!(eval(&t, page, "verdict('https://@')"), "SyntaxError");
    assert_eq!(eval(&t, page, "verdict([])"), "NotSupportedError");
    // More than a thousand URLs are refused rather than all parsed.
    assert_eq!(eval(&t, page, "verdict(new Array(1001).fill('https://a/'))"), "NotSupportedError");
}
