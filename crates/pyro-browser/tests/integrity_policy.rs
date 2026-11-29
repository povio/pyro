//! `Integrity-Policy: blocked-destinations=(script)` on a document (SRI "Integrity Policy"): a script
//! request with no valid hash is a network error even when the document's module map already holds the
//! module (a modulepreload that carried a hash, or one the policy blocked), and a local-scheme child
//! document keeps the policy of its creator.
//!
//! (A `blob:` child is covered by the WPT page run in the lane notes: the StaticLoader harness does not load one.)
//!
//! One engine per thread: a test drops its control page before it loads the page under the policy. Each test also runs the same page without a policy, so a
//! block is the policy's and not a broken fixture.

use pyro_browser::*;
use pyro_js::Realm;
use std::rc::Rc;
use std::time::{Duration, Instant};

const MODULE: &str = "globalThis.modRan = (globalThis.modRan || 0) + 1; export const x = 1;";
const CLASSIC: &str = "self.ran = (self.ran || 0) + 1;";
const POLICY: &str = "blocked-destinations=(script)";
/// Collects the `integrity-violation` reports of the page into `reports` (their `blockedURL`s).
const OBSERVE: &str = "<script>globalThis.reports = []; new ReportingObserver((rs) => { for (const r of rs) reports.push(r.body.blockedURL); }, \
                       {types: ['integrity-violation']}).observe();</script>";

fn eval(realm: &Realm, source: &str) -> String {
    let scope = realm.scope().unwrap();
    scope
        .eval(source, Some("integrity-policy-test.js"), 1)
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

fn hash_of(source: &str) -> String {
    pyro_webapi::sri::sha256_expression(source.as_bytes())
}

/// `http://site.test/` with `body`, under the policy header when `policy`, loaded and settled.
fn load(policy: bool, body: &str) -> (BrowserThread, PageId) {
    load_with(policy.then_some(POLICY), None, body)
}

/// [`load`] with the `Integrity-Policy` and `Integrity-Policy-Report-Only` headers given.
fn load_with(enforce: Option<&str>, report_only: Option<&str>, body: &str) -> (BrowserThread, PageId) {
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://site.test/mod.js", "text/javascript", MODULE, Duration::ZERO);
    loader.insert("http://site.test/ran.js", "text/javascript", CLASSIC, Duration::ZERO);
    loader.insert("http://site.test/data.json", "application/json", "{\"a\": 1}", Duration::ZERO);
    loader.insert("http://site.test/sheet.css", "text/css", "p { color: green }", Duration::ZERO);
    loader.insert("http://site.test/", "text/html", &format!("{OBSERVE}{body}"), Duration::ZERO);
    if let Some(value) = enforce {
        loader.set_integrity_policy("http://site.test/", value);
    }
    if let Some(value) = report_only {
        loader.set_integrity_policy_report_only("http://site.test/", value);
    }
    let mut t = crate::browser_thread().unwrap();
    t.browser.set_loader(Some(loader));
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut t);
    (t, page)
}

/// `import('/mod.js')` from the page: how it settled.
fn import_module(t: &mut BrowserThread, page: PageId) -> String {
    let realm = main_realm(t, page);
    eval(&realm, "globalThis.imported = 'pending'; import('/mod.js').then(() => imported = 'resolved', () => imported = 'rejected'); 'started'");
    settle(t);
    eval(&realm, "imported")
}

#[test]
fn an_import_after_a_hashed_modulepreload_is_blocked_with_one_report() {
    let link = format!("<link rel=modulepreload crossorigin href=/mod.js integrity=\"{}\">", hash_of(MODULE));
    // Control: no policy, the preload and the import both work.
    {
        let (mut t, page) = load(false, &link);
        assert_eq!(import_module(&mut t, page), "resolved");
        assert_eq!(eval(&main_realm(&t, page), "String(globalThis.modRan)"), "1");
    }

    // The preload carries a valid hash, so the policy lets it fill the module map; the importer has
    // none, so its own request is blocked, and it is the only violation.
    let (mut t, page) = load(true, &link);
    assert_eq!(import_module(&mut t, page), "rejected");
    let realm = main_realm(&t, page);
    assert_eq!(eval(&realm, "String(globalThis.modRan)"), "undefined", "the module did not run");
    assert_eq!(eval(&realm, "reports.join()"), "http://site.test/mod.js");
}

#[test]
fn a_module_script_and_a_static_import_after_a_hashed_modulepreload_do_not_run() {
    let link = format!("<link rel=modulepreload crossorigin href=/mod.js integrity=\"{}\">", hash_of(MODULE));
    for (name, body) in [
        ("script src", format!("{link}<script type=module src=/mod.js></script>")),
        ("static import", format!("{link}<script type=module>import '/mod.js';</script>")),
    ] {
        {
            let (t, page) = load(false, &body);
            assert_eq!(eval(&main_realm(&t, page), "String(globalThis.modRan)"), "1", "{name}: control");
        }
        let (t, page) = load(true, &body);
        let realm = main_realm(&t, page);
        assert_eq!(eval(&realm, "String(globalThis.modRan)"), "undefined", "{name}: the module did not run");
        assert_eq!(eval(&realm, "reports.join()"), "http://site.test/mod.js", "{name}: one report");
    }
}

#[test]
fn an_unhashed_modulepreload_fails_its_link_and_the_import_after_it_is_blocked() {
    let link = "<link rel=modulepreload href=/mod.js onload=\"globalThis.preload='load'\" onerror=\"globalThis.preload='error'\">";
    {
        let (mut t, page) = load(false, link);
        assert_eq!(eval(&main_realm(&t, page), "globalThis.preload"), "load");
        assert_eq!(import_module(&mut t, page), "resolved");
    }

    let (mut t, page) = load(true, link);
    assert_eq!(eval(&main_realm(&t, page), "globalThis.preload"), "error");
    assert_eq!(import_module(&mut t, page), "rejected");
    let realm = main_realm(&t, page);
    assert_eq!(eval(&realm, "String(globalThis.modRan)"), "undefined");
    // The preload's request and the import's request are two violations.
    assert_eq!(eval(&realm, "reports.length + ''"), "2");
}

fn child_ran(t: &BrowserThread, page: PageId) -> Vec<String> {
    t.browser
        .frames(page)
        .into_iter()
        .filter(|f| f.parent.is_some())
        .map(|f| eval(&t.browser.frame(page, &f.id).unwrap().main_realm().unwrap().clone(), "String(self.ran)"))
        .collect()
}

#[test]
fn local_scheme_children_keep_the_policy_of_their_creator() {
    let script = "<script src=http://site.test/ran.js></script>";
    let written = "<iframe id=w></iframe><script>setTimeout(() => { const d = document.getElementById('w').contentDocument; \
                   const s = d.createElement('script'); s.src = 'http://site.test/ran.js'; d.body.append(s); }, 0);</script>"
        .to_owned();
    for (name, body) in [
        ("srcdoc", format!("<iframe srcdoc=\"{script}\"></iframe>")),
        ("about:blank with a script the parent added", written),
    ] {
        {
            let (t, page) = load(false, &body);
            assert_eq!(child_ran(&t, page), vec!["1".to_owned()], "{name}: control runs the script");
        }
        let (t, page) = load(true, &body);
        assert_eq!(child_ran(&t, page), vec!["undefined".to_owned()], "{name}: the child blocks an unhashed script");
    }
}

#[test]
fn json_and_css_modules_are_not_script_destinations() {
    // Their destinations are `json` and `style`: an enforced `blocked-destinations=(script)` leaves them
    // alone and reports nothing, as Chrome; the same page's JavaScript module is blocked.
    let (mut t, page) = load(true, "");
    let realm = main_realm(&t, page);
    eval(
        &realm,
        "globalThis.out = []; const note = (name) => (v) => out.push(name + ':' + (typeof v === 'string' ? v : 'ok')); \
         import('/data.json', {with: {type: 'json'}}).then(note('json'), (e) => out.push('json:' + e.name)); \
         import('/sheet.css', {with: {type: 'css'}}).then(note('css'), (e) => out.push('css:' + e.name)); \
         import('/mod.js').then(note('js'), (e) => out.push('js:' + e.name)); 'started'",
    );
    settle(&mut t);
    let mut out: Vec<String> = eval(&realm, "out.join()").split(',').map(str::to_owned).collect();
    out.sort();
    assert_eq!(out, vec!["css:ok", "js:TypeError", "json:ok"]);
    assert_eq!(eval(&realm, "reports.join()"), "http://site.test/mod.js", "only the JavaScript module is reported");
}

#[test]
fn report_only_reports_a_preloaded_module_once_and_blocks_nothing() {
    let link = "<link rel=modulepreload href=/mod.js>";
    let (mut t, page) = load_with(None, Some(POLICY), link);
    // The preload is the request that violates; the import is answered from the module map.
    assert_eq!(import_module(&mut t, page), "resolved");
    let realm = main_realm(&t, page);
    assert_eq!(eval(&realm, "String(globalThis.modRan)"), "1");
    assert_eq!(eval(&realm, "reports.join()"), "http://site.test/mod.js");
}

/// An import map's `integrity` section gives a module the metadata its importer lacks (HTML "resolve a module
/// integrity metadata"), so under an enforced policy an import with a matching entry loads and one with a wrong
/// or no entry does not.
fn map(entries: &[(&str, String)]) -> String {
    let body: Vec<String> = entries.iter().map(|(url, hash)| format!("\"{url}\": \"{hash}\"")).collect();
    format!("<script type=importmap>{{\"integrity\": {{{}}}}}</script>", body.join(","))
}

#[test]
fn an_import_with_a_matching_import_map_integrity_passes_the_enforced_policy() {
    let good = map(&[("http://site.test/mod.js", hash_of(MODULE))]);
    // Control: the same page without a policy.
    {
        let (mut t, page) = load(false, &good);
        assert_eq!(import_module(&mut t, page), "resolved");
    }
    let (mut t, page) = load(true, &good);
    assert_eq!(import_module(&mut t, page), "resolved", "the map's hash is the importer's metadata");
    let realm = main_realm(&t, page);
    assert_eq!(eval(&realm, "String(globalThis.modRan)"), "1");
    assert_eq!(eval(&realm, "reports.length + ''"), "0");
}

#[test]
fn an_import_with_a_wrong_or_missing_import_map_integrity_does_not_run() {
    let wrong = map(&[("http://site.test/mod.js", hash_of("export const other = 1;"))]);
    let unrelated = map(&[("http://site.test/ran.js", hash_of(CLASSIC))]);
    for (name, body, policy) in [
        // The hash fails SRI whether or not there is a policy.
        ("wrong hash, no policy", &wrong, false),
        ("wrong hash, policy", &wrong, true),
        // No entry for the URL: no metadata, which the policy blocks (and the page without one allows).
        ("no entry, policy", &unrelated, true),
    ] {
        let (mut t, page) = load(policy, body);
        assert_eq!(import_module(&mut t, page), "rejected", "{name}");
        assert_eq!(eval(&main_realm(&t, page), "String(globalThis.modRan)"), "undefined", "{name}: the module did not run");
    }
    let (mut t, page) = load(false, &unrelated);
    assert_eq!(import_module(&mut t, page), "resolved", "no entry, no policy: loads");
}

#[test]
fn a_module_script_and_a_static_import_take_the_import_map_integrity_unless_they_have_their_own() {
    let good = map(&[("http://site.test/mod.js", hash_of(MODULE))]);
    let wrong = map(&[("http://site.test/mod.js", hash_of("export const other = 1;"))]);
    // How often `/mod.js` ran in a page of `body`; the page is dropped before the next (one engine per thread).
    let ran = |policy: bool, body: &str| {
        let (t, page) = load(policy, body);
        eval(&main_realm(&t, page), "String(globalThis.modRan)")
    };
    for (name, tail) in [
        ("script src", "<script type=module src=/mod.js onerror=\"globalThis.err = 'error'\"></script>"),
        ("static import", "<script type=module>import '/mod.js';</script>"),
    ] {
        for policy in [false, true] {
            assert_eq!(ran(policy, &format!("{good}{tail}")), "1", "{name}, policy {policy}: matching map integrity");
            assert_eq!(ran(policy, &format!("{wrong}{tail}")), "undefined", "{name}, policy {policy}: wrong map integrity");
        }
    }
    // The element's own `integrity` attribute decides, even an empty one (HTML "prepare the script element").
    let own = format!("{wrong}<script type=module src=/mod.js integrity=\"{}\"></script>", hash_of(MODULE));
    assert_eq!(ran(false, &own), "1", "the attribute's valid hash wins over the map's wrong one");
    let empty = format!("{wrong}<script type=module src=/mod.js integrity=\"\"></script>");
    assert_eq!(ran(false, &empty), "1", "an empty attribute is no metadata and the map is not consulted");
    // A classic script is not a module script: the map's entry for its URL is not read.
    let classic = format!("{}<script src=/ran.js></script>", map(&[("http://site.test/ran.js", hash_of("self.ran = 99;"))]));
    let (t, page) = load(false, &classic);
    assert_eq!(eval(&main_realm(&t, page), "String(globalThis.ran)"), "1", "classic script ignores the map");
}
