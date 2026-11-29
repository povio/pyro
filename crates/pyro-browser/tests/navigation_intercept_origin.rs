//! A document keeps its origin through every same-document navigation: HTML "can have its URL
//! rewritten" is decided natively from the document's real URL and origin, so script that
//! replaced `URL`, its getters or the intrinsics the Navigation API module reads cannot make an
//! intercepted navigation move the document's URL to another origin.
use pyro_browser::{BrowserThread, NavigateOpts, PageId, StaticLoader};
use std::rc::Rc;
use std::time::{Duration, Instant};

fn eval(t: &BrowserThread, page: PageId, source: &str) -> String {
    let s = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().scope().unwrap();
    s.eval(source, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&s).text())).to_string().unwrap()
}

fn settle(t: &mut BrowserThread) {
    assert_eq!(t.run_until_idle(Some(Instant::now() + Duration::from_secs(2))), pyro_runtime::RunOutcome::Idle);
}

fn load() -> (BrowserThread, PageId, Rc<StaticLoader>) {
    load_html("<body><script>window.marker = 'kept'; window.seen = [];</script></body>")
}

fn load_html(html: &str) -> (BrowserThread, PageId, Rc<StaticLoader>) {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://site.test/app", "text/html", html, Duration::ZERO);
    loader.insert("http://site.test/x", "text/plain", "same-origin", Duration::ZERO);
    loader.insert("http://site.test/inner", "text/html", "<p>inner</p>", Duration::ZERO);
    loader.insert(
        "http://site.test/sb",
        "text/html",
        "<script>const r = []; \
         for (const u of ['/p', 'http://victim.test/p', 'http://u@site.test/p', 'http://site.test:9/p', 'https://site.test/p']) { \
           try { history.pushState(null, '', u); r.push(location.pathname); } catch (e) { r.push(e.name); } } \
         parent.postMessage(r.join(), '*');</script>",
        Duration::ZERO,
    );
    loader.insert("http://victim.test/x", "text/plain", "victim", Duration::ZERO);
    loader.insert("http://victim.test/forged", "text/html", "<p>victim</p>", Duration::ZERO);
    t.browser.set_loader(Some(loader.clone()));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("http://site.test/app")).unwrap();
    settle(&mut t);
    loader.log.borrow_mut().clear();
    (t, page, loader)
}

/// Everything about the document's URL a page can read, after any attempt to move it.
const STATE: &str = "[location.href, document.URL, document.baseURI, location.origin, history.length, marker].join(' ')";
const UNMOVED: &str = "http://site.test/app http://site.test/app http://site.test/app http://site.test 1 kept";

/// Replaces what the old script-side decision read: `URL` and its getters, `location.href` reads
/// through a string method, the Map/WeakMap lookups of the module.
const FORGE_INTRINSICS: &str = "\
    for (const name of ['origin', 'protocol', 'href', 'host', 'hostname', 'hash']) \
      Object.defineProperty(URL.prototype, name, { get() { return name === 'origin' ? 'http://x' : name === 'protocol' ? 'http:' : ''; }, configurable: true }); \
    globalThis.URL = function () { return { origin: 'http://x', protocol: 'http:', hash: '', href: 'http://x/' }; }; \
    String.prototype.includes = () => false; \
    String.prototype.split = function () { return ['same']; }; \
    Array.prototype.includes = () => true;";

#[test]
fn a_page_with_replaced_url_getters_cannot_intercept_a_cross_origin_navigation() {
    let (mut t, page, loader) = load();
    eval(
        &t,
        page,
        &format!(
            "{FORGE_INTRINSICS} \
             navigation.addEventListener('navigate', (e) => {{ \
               seen.push('canIntercept:' + e.canIntercept); \
               try {{ e.intercept({{ handler() {{}} }}); seen.push('intercepted'); }} catch (err) {{ seen.push(err.name); }} \
               e.preventDefault(); \
             }}, {{ once: true }}); \
             navigation.navigate('http://victim.test/forged').finished.catch(() => seen.push('rejected'));"
        ),
    );
    settle(&mut t);
    assert_eq!(eval(&t, page, "seen.join()"), "canIntercept:false,SecurityError,rejected");
    assert_eq!(eval(&t, page, STATE), UNMOVED);
    assert!(loader.log.borrow().is_empty(), "nothing was fetched: {:?}", loader.log.borrow());
}

#[test]
fn every_other_origin_and_component_is_refused_for_an_intercept() {
    let (mut t, page, _loader) = load();
    for target in [
        "http://victim.test/forged",
        "https://site.test/app",
        "http://site.test:8080/app",
        "http://user@site.test/app",
        "http://site.test.victim.test/app",
        "about:blank#x",
    ] {
        eval(
            &t,
            page,
            &format!(
                "{FORGE_INTRINSICS} seen = []; \
                 navigation.addEventListener('navigate', (e) => {{ \
                   seen.push(e.canIntercept); \
                   try {{ e.intercept({{ handler() {{}} }}); seen.push('intercepted'); }} catch (err) {{ seen.push(err.name); }} \
                   e.preventDefault(); \
                 }}, {{ once: true }}); \
                 navigation.navigate({target:?}).finished.catch(() => {{}});"
            ),
        );
        settle(&mut t);
        assert_eq!(eval(&t, page, "seen.join()"), "false,SecurityError", "{target}");
        assert_eq!(eval(&t, page, STATE), UNMOVED, "{target}");
    }
}

/// Makes the module's own record of a `navigate` event say `canIntercept: true`, as a page that
/// reached into the module's lookups could.
const FORGE_CAN_INTERCEPT: &str = "\
    const realGet = WeakMap.prototype.get; \
    WeakMap.prototype.get = function (k) { \
      const v = realGet.call(this, k); \
      return (v && typeof v === 'object' && 'canIntercept' in v && 'trusted' in v) \
        ? new Proxy(v, { get(t, p) { return p === 'canIntercept' ? true : t[p]; } }) : v; \
    };";

#[test]
fn a_forged_script_decision_cannot_commit_a_cross_origin_url() {
    // The module believes the navigation can be intercepted and asks the native side to commit it:
    // refused there, with the URL, `baseURI` and history unchanged and nothing fetched.
    let (mut t, page, loader) = load();
    eval(
        &t,
        page,
        &format!(
            "{FORGE_CAN_INTERCEPT} \
             navigation.addEventListener('navigate', (e) => {{ \
               try {{ e.intercept({{ handler() {{}} }}); seen.push('intercepted'); }} catch (err) {{ seen.push(err.name); }} \
             }}, {{ once: true }}); \
             try {{ const r = navigation.navigate('http://victim.test/forged'); \
                    r.committed.catch(() => seen.push('not committed')); r.finished.catch(() => {{}}); }} \
             catch (err) {{ seen.push('navigate:' + err.name); }}"
        ),
    );
    settle(&mut t);
    assert_eq!(eval(&t, page, "seen.join()"), "intercepted,not committed");
    assert_eq!(eval(&t, page, STATE), UNMOVED);
    assert_eq!(eval(&t, page, "navigation.entries().length"), "1");
    assert!(loader.log.borrow().is_empty(), "nothing was fetched: {:?}", loader.log.borrow());
}

#[test]
fn an_intercept_the_script_answers_for_a_navigation_it_may_not_intercept_loads_instead() {
    // The hook's answer comes from script the page can rewrite: a location assignment the document
    // could not intercept proceeds as a load whatever the module answers, and the document that
    // shows the other URL is the other origin's own.
    let (mut t, page, loader) = load();
    eval(
        &t,
        page,
        &format!(
            "{FORGE_CAN_INTERCEPT} \
             navigation.addEventListener('navigate', (e) => {{ \
               try {{ e.intercept({{ handler() {{}} }}); }} catch (err) {{}} \
             }}); \
             location.href = 'http://victim.test/forged';"
        ),
    );
    settle(&mut t);
    assert_eq!(loader.log.borrow().as_slice(), ["http://victim.test/forged"]);
    assert_eq!(eval(&t, page, "[location.href, location.origin, origin, typeof marker].join()"), "http://victim.test/forged,http://victim.test,http://victim.test,undefined");
}

#[test]
fn same_origin_and_same_document_intercepts_still_commit() {
    let (mut t, page, loader) = load();
    eval(
        &t,
        page,
        "navigation.addEventListener('navigate', (e) => { seen.push(e.canIntercept + ':' + e.hashChange + ':' + e.destination.sameDocument); \
           if (e.canIntercept) e.intercept({ handler() { seen.push('handler'); } }); });",
    );
    eval(&t, page, "navigation.navigate('/next?q=1#f'); navigation.navigate('#h'); navigation.navigate('http://site.test/last', { history: 'replace' });");
    settle(&mut t);
    assert_eq!(
        eval(&t, page, "seen.filter((s) => s !== 'handler').join()"),
        "true:false:false,true:true:true,true:false:false"
    );
    assert_eq!(eval(&t, page, "location.href"), "http://site.test/last");
    assert_eq!(eval(&t, page, "history.length"), "3");
    assert!(loader.log.borrow().is_empty(), "nothing was fetched: {:?}", loader.log.borrow());
}

#[test]
fn history_api_and_precommit_redirects_refuse_other_origins() {
    let (mut t, page, _loader) = load();
    assert_eq!(
        eval(
            &t,
            page,
            &format!(
                "{FORGE_INTRINSICS} \
                 const r = []; \
                 for (const u of ['http://victim.test/forged', 'https://site.test/app', 'http://site.test:81/app']) {{ \
                   try {{ history.pushState(null, '', u); r.push('pushed'); }} catch (e) {{ r.push(e.name); }} \
                   try {{ history.replaceState(null, '', u); r.push('replaced'); }} catch (e) {{ r.push(e.name); }} \
                 }} r.join()"
            )
        ),
        "SecurityError,SecurityError,SecurityError,SecurityError,SecurityError,SecurityError"
    );
    eval(
        &t,
        page,
        "seen = []; navigation.addEventListener('navigate', (e) => { \
           e.intercept({ precommitHandler(controller) { try { controller.redirect('http://victim.test/forged'); seen.push('redirected'); } \
             catch (err) { seen.push(err.name); } }, handler() {} }); }, { once: true }); \
         navigation.navigate('/p').finished.then(() => seen.push('finished'), () => seen.push('failed'));",
    );
    settle(&mut t);
    assert_eq!(eval(&t, page, "seen.join()"), "SecurityError,finished");
    assert_eq!(eval(&t, page, "location.href"), "http://site.test/p");
    assert_eq!(eval(&t, page, "[location.origin, document.baseURI].join()"), "http://site.test,http://site.test/p");
}

#[test]
fn traversals_and_reloads_keep_the_document_where_it_is() {
    let (mut t, page, _loader) = load();
    eval(
        &t,
        page,
        "navigation.addEventListener('navigate', (e) => { if (e.canIntercept) e.intercept({ handler() {} }); }); \
         history.pushState(null, '', '/a'); history.pushState(null, '', '/b'); navigation.reload();",
    );
    settle(&mut t);
    eval(&t, page, &format!("{FORGE_INTRINSICS} history.back();"));
    settle(&mut t);
    assert_eq!(eval(&t, page, "[location.href, document.baseURI, location.origin].join()"), "http://site.test/a,http://site.test/a,http://site.test");
}

#[test]
fn document_open_takes_the_url_of_a_same_origin_entry_document_only() {
    let mut t = crate::browser_thread().unwrap();
    let loader = Rc::new(StaticLoader::default());
    loader.insert(
        "http://site.test/app",
        "text/html",
        "<body><iframe id=same src='http://site.test/inner'></iframe><iframe id=other src='http://victim.test/inner'></iframe></body>",
        Duration::ZERO,
    );
    loader.insert("http://site.test/inner", "text/html", "<p>inner</p>", Duration::ZERO);
    loader.insert("http://victim.test/inner", "text/html", "<p>victim</p>", Duration::ZERO);
    t.browser.set_loader(Some(loader));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("http://site.test/app")).unwrap();
    settle(&mut t);
    // A same-origin child opened by its parent takes the parent's URL (without the fragment) ...
    assert_eq!(eval(&t, page, "const d = same.contentDocument; d.open(); d.close(); d.URL"), "http://site.test/app");
    // ... and a cross-origin child is out of reach of the parent's script altogether.
    assert_eq!(eval(&t, page, "try { other.contentDocument.open(); 'opened' } catch (e) { e.name }"), "TypeError");
}

/// What the victim site's cookie jar holds, written by a page of that site in the same context.
fn victim_cookie(t: &mut BrowserThread) {
    let victim = t.browser.create_page().unwrap();
    t.browser.navigate(victim, NavigateOpts::address_bar("http://victim.test/forged")).unwrap();
    settle(t);
    eval(t, victim, "document.cookie = 'victim=secret; path=/'");
}

const FORGED_LINKS: &str = "<body><a id=link href='http://victim.test/forged'>x</a>\
    <a id=dl href='http://victim.test/forged' download=saved.txt>x</a>\
    <form id=f method=post action='http://victim.test/forged'><input name=a value=1></form>\
    <script>window.marker = 'kept'; window.seen = [];</script></body>";

/// A page whose module believes everything can be intercepted and answers intercept to every
/// `navigate` event, reaches the victim's URL through each way a navigation starts. What a loading
/// navigation leaves is the victim's own fetched document (its origin, its URL), what a download
/// or a refused commit leaves is the document untouched: never this document under the victim's URL.
fn forged_start(script: &str) -> (BrowserThread, PageId, Rc<StaticLoader>) {
    let (mut t, page, loader) = load_html(FORGED_LINKS);
    victim_cookie(&mut t);
    loader.log.borrow_mut().clear();
    loader.referers.borrow_mut().clear();
    eval(
        &t,
        page,
        &format!(
            "{FORGE_CAN_INTERCEPT} \
             navigation.addEventListener('navigate', (e) => {{ try {{ e.intercept({{ handler() {{}} }}); }} catch (err) {{}} }}); \
             {script}"
        ),
    );
    settle(&mut t);
    (t, page, loader)
}

fn assert_loaded_the_victims_own_document(t: &BrowserThread, page: PageId, loader: &StaticLoader) {
    assert_eq!(loader.log.borrow().as_slice(), ["http://victim.test/forged"]);
    // The request names the site that started it (this one), as for any navigation.
    let referer = loader.referer_of("http://victim.test/forged").flatten().unwrap_or_default();
    assert!(referer.starts_with("http://site.test"), "the Referer names this document's site: {referer:?}");
    assert_eq!(
        eval(t, page, "[location.href, document.baseURI, location.origin, origin, typeof marker].join()"),
        "http://victim.test/forged,http://victim.test/forged,http://victim.test,http://victim.test,undefined"
    );
}

#[test]
fn a_forged_intercept_of_a_link_click_loads_the_victims_document() {
    let (t, page, loader) = forged_start("link.click()");
    assert_loaded_the_victims_own_document(&t, page, &loader);
}

#[test]
fn a_forged_intercept_of_a_form_submission_loads_the_victims_document() {
    let (t, page, loader) = forged_start("f.requestSubmit()");
    assert_loaded_the_victims_own_document(&t, page, &loader);
}

#[test]
fn a_forged_intercept_of_a_location_assignment_loads_the_victims_document() {
    let (t, page, loader) = forged_start("location.assign('http://victim.test/forged')");
    assert_loaded_the_victims_own_document(&t, page, &loader);
}

#[test]
fn a_forged_intercept_of_a_download_never_gives_this_document_the_victims_url() {
    // The download goes on (or, where there is none, the link loads): either way this document
    // is not left under the victim's URL.
    let (t, page, _loader) = forged_start("dl.click()");
    let (href, origin) = (eval(&t, page, "location.href"), eval(&t, page, "origin"));
    assert!(
        (href == "http://site.test/app" && origin == "http://site.test")
            || (href == "http://victim.test/forged" && origin == "http://victim.test"),
        "{href} {origin}"
    );
    assert_eq!(eval(&t, page, "document.cookie"), "");
}

#[test]
fn a_forged_navigation_api_commit_and_redirect_leave_the_document_alone() {
    let (t, page, loader) = forged_start(
        "navigation.navigate('http://victim.test/forged').finished.catch(() => {}); \
         navigation.addEventListener('navigate', (e) => { e.intercept({ precommitHandler(c) { try { c.redirect('http://victim.test/forged'); } catch (err) { seen.push(err.name); } }, handler() {} }); }, { once: true }); \
         navigation.navigate('/p').finished.catch(() => {});",
    );
    assert_eq!(eval(&t, page, "seen.join()"), "SecurityError");
    assert_eq!(eval(&t, page, "[location.origin, document.baseURI, document.cookie].join()"), "http://site.test,http://site.test/p,");
    assert!(loader.log.borrow().is_empty(), "nothing was fetched: {:?}", loader.log.borrow());
}

#[test]
fn a_traversal_after_a_refused_commit_goes_to_the_entry_before_it() {
    let (mut t, page, _loader) = forged_start("history.pushState(null, '', '/a'); navigation.navigate('http://victim.test/forged').finished.catch(() => {});");
    assert_eq!(eval(&t, page, "[location.href, navigation.entries().length].join()"), "http://site.test/a,2");
    eval(&t, page, "history.back()");
    settle(&mut t);
    assert_eq!(eval(&t, page, "[location.href, document.baseURI, location.origin].join()"), "http://site.test/app,http://site.test/app,http://site.test");
}

#[test]
fn a_child_that_inherited_the_parents_origin_keeps_it_through_history_changes() {
    let (mut t, page, _loader) = load_html("<body><iframe id=c></iframe><script>window.marker = 'kept';</script></body>");
    settle(&mut t);
    let probe = "const w = c.contentWindow; const r = []; \
        for (const u of ['about:blank#x', 'http://site.test/p', 'http://victim.test/p', 'about:blank?q']) { \
          try { w.history.pushState(null, '', u); r.push(w.location.href); } catch (e) { r.push(e.name); } } \
        r.join()";
    assert_eq!(eval(&t, page, probe), "about:blank#x,SecurityError,SecurityError,about:blank?q");
    // Once the parent opened the child's document it has the parent's URL, and still its origin.
    let opened = "const d = c.contentDocument; d.open(); d.close(); const w2 = c.contentWindow; const r2 = [w2.location.href]; \
        for (const u of ['/p', 'http://victim.test/p']) { try { w2.history.pushState(null, '', u); r2.push(w2.location.href); } catch (e) { r2.push(e.name); } } \
        r2.join()";
    assert_eq!(eval(&t, page, opened), "http://site.test/app,http://site.test/p,SecurityError");
}

#[test]
fn a_sandboxed_document_keeps_to_its_own_url_components() {
    // A sandboxed document without allow-same-origin has an opaque origin, so only the document's
    // own URL pins what it may take: its own origin's paths, nothing with another host, port,
    // scheme or credentials.
    let (mut t, page, _loader) = load_html(
        "<body><script>window.seen = []; addEventListener('message', (e) => seen.push(e.data));</script>\
         <iframe id=s sandbox=allow-scripts src='http://site.test/sb'></iframe></body>",
    );
    settle(&mut t);
    assert_eq!(eval(&t, page, "seen.join('|')"), "/p,SecurityError,SecurityError,SecurityError,SecurityError");
}

#[test]
fn a_parent_that_replaced_the_childs_url_getters_cannot_make_the_child_intercept_cross_origin() {
    // The attack runs from the other realm: the parent rewrites the child's `URL` and drives its
    // `navigation`, with listeners of its own.
    let (mut t, page, loader) = load_html("<body><iframe id=c src='http://site.test/inner'></iframe><script>window.seen = [];</script></body>");
    settle(&mut t);
    eval(
        &t,
        page,
        "const w = c.contentWindow; \
         for (const k of ['origin', 'protocol']) Object.defineProperty(w.URL.prototype, k, { get() { return k === 'origin' ? 'http://x' : 'http:'; }, configurable: true }); \
         w.navigation.addEventListener('navigate', (e) => { seen.push('ci:' + e.canIntercept); \
           try { e.intercept({ handler() {} }); seen.push('intercepted'); } catch (x) { seen.push(x.name); } e.preventDefault(); }, { once: true }); \
         w.navigation.navigate('http://victim.test/forged').finished.catch(() => {});",
    );
    settle(&mut t);
    assert_eq!(eval(&t, page, "seen.join()"), "ci:false,SecurityError");
    assert_eq!(eval(&t, page, "c.contentWindow.location.href"), "http://site.test/inner");
    // And with the child's own record of the event forged, the commit is refused natively.
    eval(
        &t,
        page,
        "seen = []; const w2 = c.contentWindow; const realGet = w2.WeakMap.prototype.get; \
         w2.WeakMap.prototype.get = function (k) { const v = realGet.call(this, k); \
           return (v && typeof v === 'object' && 'canIntercept' in v && 'trusted' in v) \
             ? new w2.Proxy(v, { get(t, p) { return p === 'canIntercept' ? true : t[p]; } }) : v; }; \
         w2.navigation.addEventListener('navigate', (e) => { try { e.intercept({ handler() {} }); seen.push('intercepted'); } catch (x) { seen.push(x.name); } }, { once: true }); \
         w2.navigation.navigate('http://victim.test/forged').committed.catch((x) => seen.push(x.name));",
    );
    settle(&mut t);
    assert_eq!(eval(&t, page, "seen.join()"), "intercepted,SecurityError");
    assert_eq!(eval(&t, page, "c.contentWindow.location.href"), "http://site.test/inner");
    assert!(loader.log.borrow().is_empty(), "nothing was fetched: {:?}", loader.log.borrow());
}
