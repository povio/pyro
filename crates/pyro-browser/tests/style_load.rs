//! `load` and `error` of `<style>` elements (HTML "update a style block"),
//! as Chromium 147 fires them: in a later task, once the sheet applies and
//! the `@import`s it starts with are fetched. The expected orders are the
//! ones Chromium gave for the same markup.
use pyro_browser::{BrowserThread, InitScript, NavigateOpts, PageId, StaticLoader};
use pyro_dom::layout::{SubresourceBodies, SubresourceLoader};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A layout fetcher with only the bodies of its document's network identity,
/// where the page's loader puts imported sheets (the binary's fetcher reads
/// them there before going to the network).
/// pyro: the document's own body of the request (`LayoutBodyKey`).
struct Provided(Option<(Arc<SubresourceBodies>, String)>);
impl pyro_render::Fetcher for Provided {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        self.fetch_with(url, &Default::default(), done)
    }
    /// The body of the request as it is made (its referrer: an imported sheet's parent).
    fn fetch_with(&self, url: String, options: &pyro_render::FetchOptions, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        let layout = pyro_dom::layout::SubresourceOptions {
            referrer: options.referrer.as_ref().map(|u| u.to_string()),
            // (An imported sheet's request carries its parent's policy, the default for an external
            // sheet without a `Referrer-Policy`; the renderer asks for it by the whole request.)
            referrer_policy: options.referrer_policy.clone(),
            ..Default::default()
        };
        let body = self.0.as_ref().and_then(|(b, document)| {
            let key = pyro_dom::layout::LayoutBodyKey::new(document, &url, &layout, pyro_dom::layout::SubresourceKind::Style);
            b.get(&key).map(|body| body.bytes.to_vec())
        });
        done(body.ok_or_else(|| format!("{url}: not provided")));
    }
}

fn eval(thread: &BrowserThread, page: PageId, source: &str) -> String {
    let realm = thread.browser.page(page).unwrap().main_frame.main_realm().unwrap();
    let scope = realm.scope().unwrap();
    scope.eval(source, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&scope).text())).to_string().unwrap()
}
fn settle(thread: &mut BrowserThread) {
    assert_ne!(
        thread.run_until_idle(Some(Instant::now() + Duration::from_secs(3))),
        pyro_runtime::RunOutcome::TimedOut
    );
}
fn events(thread: &BrowserThread, page: PageId) -> String {
    eval(thread, page, "events.join('|')")
}
/// A page whose `events` records `<style>` loads and errors (by id), DOMContentLoaded and the window's load.
fn setup(html: &str) -> (BrowserThread, PageId, Rc<StaticLoader>) {
    pyro_layout::install_with(Rc::new(|loader: Option<&Arc<dyn SubresourceLoader>>| {
        Arc::new(Provided(loader.map(|l| (l.bodies().clone(), l.document())))) as Arc<dyn pyro_render::Fetcher>
    }));
    let mut thread = BrowserThread::new().unwrap();
    let page = thread.browser.create_page().unwrap();
    thread.browser.add_init_script(page, InitScript {
        id: "events".into(),
        world: None,
        source: "globalThis.events = []; for (const type of ['load', 'error']) document.addEventListener(type, e => { if (e.target.localName === 'style') events.push(e.target.id + ':' + type) }, true); document.addEventListener('DOMContentLoaded', () => events.push('dcl')); addEventListener('load', () => events.push('window:load'));".into(),
    });
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://site.test/", "text/html", html, Duration::ZERO);
    thread.browser.set_loader(Some(loader.clone()));
    (thread, page, loader)
}
fn load(html: &str, sheets: &[(&str, &str, u64)]) -> (BrowserThread, PageId, Rc<StaticLoader>) {
    let (mut thread, page, loader) = setup(html);
    for (path, css, delay) in sheets {
        loader.insert(&format!("http://site.test{path}"), "text/css", css, Duration::from_millis(*delay));
    }
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    (thread, page, loader)
}

#[test]
fn a_parsed_style_loads_in_a_later_task_before_dom_content_loaded() {
    let (thread, page, _) = load(
        "<style id=s onload=\"events.push('onload')\">html { display: none }</style><script>events.push('script')</script>",
        &[],
    );
    // Chromium: after-style-script, style-load, DCL, window-load.
    assert_eq!(events(&thread, page), "script|s:load|onload|dcl|window:load");
}

#[test]
fn media_and_disabled_do_not_matter_and_a_type_other_than_css_fires_nothing() {
    // An empty sheet, a `media` that does not match and a `disabled`
    // attribute (not one of <style>'s) load too; a `type` other than CSS
    // makes no sheet and fires nothing. Chromium: the same.
    let (thread, page, _) = load(
        "<style id=empty></style><style id=print media=print>p {}</style><style id=disabled disabled>p {}</style><style id=plain type=text/plain>p {}</style>",
        &[],
    );
    assert_eq!(events(&thread, page), "empty:load|print:load|disabled:load|dcl|window:load");
}

#[test]
fn a_style_waits_for_its_imports_and_blocks_the_parsers_scripts() {
    let (thread, page, loader) = load(
        "<style id=s>@import url(/a.css); p { color: red }</style><script>events.push('script:' + getComputedStyle(document.documentElement).display)</script>",
        &[("/a.css", "html { display: none }", 30)],
    );
    // Chromium: the script runs once the import applies, then the style loads.
    assert_eq!(events(&thread, page), "script:none|s:load|dcl|window:load");
    assert_eq!(loader.log.borrow().iter().filter(|u| u.ends_with("/a.css")).count(), 1);
}

#[test]
fn the_document_load_event_waits_for_imports_imported_sheets_included() {
    let (thread, page, loader) = load(
        "<style id=s>@import '/a.css';</style>",
        &[("/a.css", "@import url(b.css); p {}", 0), ("/b.css", "html { display: none }", 40)],
    );
    // Chromium: DCL, style-load, window-load, the nested import waited for.
    assert_eq!(events(&thread, page), "dcl|s:load|window:load");
    assert!(loader.log.borrow().iter().any(|u| u == "http://site.test/b.css"));
    assert_eq!(eval(&thread, page, "getComputedStyle(document.documentElement).display"), "none");
}

#[test]
fn a_failed_import_is_an_error_and_a_failed_import_of_an_imported_sheet_is_not() {
    let (thread, page, _) = load(
        "<style id=missing>@import '/missing.css';</style><style id=one>@import '/ok.css'; @import '/missing.css';</style><style id=nested>@import '/nest.css';</style>",
        &[("/ok.css", "p {}", 0), ("/nest.css", "@import '/missing.css';", 0)],
    );
    let all = events(&thread, page);
    assert!(all.ends_with("window:load"), "{all}");
    let mut styles: Vec<&str> = all.split('|').filter(|e| e.contains(':') && !e.starts_with("window")).collect();
    styles.sort();
    assert_eq!(styles, ["missing:error", "nested:load", "one:error"]);
}

#[test]
fn imports_that_do_not_count_are_not_fetched() {
    let (thread, page, loader) = load(
        "<style id=late>p { color: red } @import '/late.css';</style><style id=unsupported>@import '/unsupported.css' supports(nonsense: 1);</style>",
        &[],
    );
    assert_eq!(events(&thread, page), "late:load|unsupported:load|dcl|window:load");
    assert!(!loader.log.borrow().iter().any(|u| u.ends_with("late.css") || u.ends_with("unsupported.css")));
}

#[test]
fn script_inserted_styles_load_again_for_new_text_and_a_css_type_but_not_for_media() {
    let (mut thread, page, loader) = load("<p>x</p>", &[("/slow.css", "p {}", 60)]);
    eval(&thread, page, "events.length = 0; globalThis.s = document.createElement('style'); s.id = 'x'; s.textContent = 'p {}'; document.head.append(s); events.push('sync'); queueMicrotask(() => events.push('micro')); 1");
    settle(&mut thread);
    assert_eq!(events(&thread, page), "sync|micro|x:load");
    let step = |thread: &mut BrowserThread, script: &str| {
        eval(thread, page, &format!("events.length = 0; {script}; 1"));
        settle(thread);
        events(thread, page)
    };
    assert_eq!(step(&mut thread, "s.media = 'print'"), "");
    assert_eq!(step(&mut thread, "s.media = 'all'; s.textContent = 'a {}'"), "x:load");
    assert_eq!(step(&mut thread, "s.firstChild.data = 'b {}'"), "x:load");
    assert_eq!(step(&mut thread, "s.type = 'text/plain'; s.textContent = 'c {}'"), "");
    assert_eq!(step(&mut thread, "s.type = 'text/css'"), "x:load");
    // Removed before its task: it still fires (Chromium too).
    eval(&thread, page, "events.length = 0; globalThis.r = document.createElement('style'); r.onload = () => events.push('r:load:' + r.isConnected); document.head.append(r); 1");
    thread.browser.checkpoint();
    eval(&thread, page, "r.remove(); 1");
    settle(&mut thread);
    assert_eq!(events(&thread, page), "r:load:false");
    // Removed while its import loads: nothing fires, nothing waits.
    assert_eq!(
        step(&mut thread, "const i = document.createElement('style'); i.id = 'i'; i.textContent = '@import \"/slow.css\";'; document.head.append(i); setTimeout(() => i.remove(), 10)"),
        ""
    );
    assert!(loader.log.borrow().iter().any(|u| u.ends_with("/slow.css")));
    // Inserted with an import: it loads once the import arrives.
    assert_eq!(
        step(&mut thread, "const j = document.createElement('style'); j.id = 'j'; j.textContent = '@import \"/slow.css\";'; document.head.append(j); setTimeout(() => events.push('10ms'), 10)"),
        "10ms|j:load"
    );
}

#[test]
fn a_style_in_a_shadow_tree_or_a_frame_loads() {
    let (mut thread, page, _) = load("<div id=host></div><iframe srcdoc=\"<style onload='parent.events.push(&quot;frame:load&quot;)'>p {}</style>\"></iframe>", &[]);
    assert!(events(&thread, page).contains("frame:load"), "{}", events(&thread, page));
    // Not composed: the document does not see it.
    eval(&thread, page, "events.length = 0; const s = document.createElement('style'); s.onload = () => events.push('shadow:load'); s.textContent = 'p {}'; host.attachShadow({ mode: 'open' }).append(s); 1");
    settle(&mut thread);
    assert_eq!(events(&thread, page), "shadow:load");
}

/// `CSSImportRule.styleSheet` is the imported sheet once it loaded: its rules,
/// URL, owner rule and parent sheet; nested imports resolve against it
/// (css/cssom/cssimportrule.html, idlharness.html).
#[test]
fn an_import_rule_exposes_the_sheet_it_loaded() {
    let (thread, page, _loader) = load(
        "<style id=s>@import url(/a.css) screen;</style>",
        &[("/a.css", "@import 'b.css'; p { color: green }", 0), ("/b.css", "q {}", 0)],
    );
    assert_eq!(
        eval(
            &thread,
            page,
            "(() => { const rule = document.getElementById('s').sheet.cssRules[0], a = rule.styleSheet;
               const b = a.cssRules[0].styleSheet;
               return [a === rule.styleSheet, a.href, a.ownerRule === rule, a.parentStyleSheet === rule.parentStyleSheet,
                       a.ownerNode, a.media.mediaText, a.cssRules.length, a.cssRules[1].cssText, b && b.href,
                       b && b.cssRules[0].cssText].join('|'); })()"
        ),
        "true|http://site.test/a.css|true|true||screen|2|p { color: green; }|http://site.test/b.css|q { }"
    );
}

#[test]
fn imported_sheet_uses_the_rules_media_and_parent() {
    let (thread, page, _) = load("<style id=s>@import '/a;b.css' screen;</style>", &[("/a;b.css", "q {}", 0)]);
    assert_eq!(eval(&thread, page, "(() => { const parent = s.sheet, rule = parent.cssRules[0], child = rule.styleSheet;
        if (!child) return 'missing'; const same = child.media === rule.media; child.media = 'print';
        const media = rule.media.mediaText; parent.deleteRule(0);
        return [same, media, child.parentStyleSheet === null].join('|'); })()"), "true|print|true");
}

/// Serves through a static loader, answering `/a.css` as if redirected to `/dir/a.css` (the
/// response's URL).
struct Redirected(Rc<StaticLoader>);
impl pyro_browser::ResourceLoader for Redirected {
    fn fetch(&self, browser: &mut pyro_browser::Browser, request: pyro_browser::FetchRequest, done: pyro_browser::FetchDone) {
        let redirected = request.url.ends_with("/a.css");
        self.0.fetch(
            browser,
            request,
            Box::new(move |b, result| {
                done(b, result.map(|mut r| {
                    if redirected {
                        r.url = "http://site.test/dir/a.css".into();
                    }
                    r
                }))
            }),
        );
    }
}

/// CSSOM keeps an import's sheet under its request (URL and request URL modifiers): an
/// `@import` of the same URL whose `integrity()` fails has no sheet, though another import of
/// that URL loaded one (they shared one entry by URL). And an imported sheet that was redirected
/// resolves its own imports against its URL after redirects (security review cycle 1, MEDIUM 5).
#[test]
fn css_import_rules_keep_their_own_request_and_final_url() {
    let (mut thread, page, loader) = setup(
        "<style id=s>@import url(\"a.css\"); @import url(\"a.css\" integrity(\"sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\"));</style>",
    );
    loader.insert("http://site.test/a.css", "text/css", "@import \"b.css\"; p { color: red }", Duration::ZERO);
    loader.insert("http://site.test/dir/b.css", "text/css", "p { margin: 0 }", Duration::ZERO);
    thread.browser.set_loader(Some(Rc::new(Redirected(loader.clone()))));
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let rules = eval(
        &thread,
        page,
        "const r = document.getElementById('s').sheet.cssRules; \
         [r[0].styleSheet !== null, r[1].styleSheet === null, r[0].styleSheet && r[0].styleSheet.href].join(',')",
    );
    assert_eq!(rules, "true,true,http://site.test/dir/a.css");
    assert!(loader.log.borrow().iter().any(|u| u == "http://site.test/dir/b.css"), "{:?}", loader.log.borrow());
    assert!(!loader.log.borrow().iter().any(|u| u == "http://site.test/b.css"), "{:?}", loader.log.borrow());
}

/// CSSOM: a style sheet whose response is CORS-cross-origin is not origin-clean: reading its
/// `cssRules` or `rules` and calling `insertRule` or `deleteRule` throw a SecurityError. That
/// covers a `<link>`ed sheet from another origin fetched without CORS, an `@import`ed one, and a
/// redirect through another origin that ends at the document's own (a tainted response), and a
/// network error's sheet; a
/// same-origin sheet and a CORS one stay readable (security review cycle 2, HIGH 2).
#[test]
fn rules_of_a_sheet_that_is_not_origin_clean_throw() {
    struct Tainting(Rc<StaticLoader>);
    impl pyro_browser::ResourceLoader for Tainting {
        fn fetch(&self, browser: &mut pyro_browser::Browser, request: pyro_browser::FetchRequest, done: pyro_browser::FetchDone) {
            // `/tainted.css` came back through another origin (no CORS): opaque, at its own URL.
            let tainted = request.url.ends_with("/tainted.css");
            self.0.fetch(browser, request, Box::new(move |b, result| done(b, result.map(|mut r| {
                r.opaque |= tainted;
                r
            }))));
        }
    }
    let (mut thread, page, loader) = setup(
        "<link id=same rel=stylesheet href=same.css>\
         <link id=other rel=stylesheet href=http://other.test/a.css>\
         <link id=tainted rel=stylesheet href=tainted.css>\
         <link id=cors rel=stylesheet crossorigin href=http://other.test/cors.css>\
         <link id=failed rel=stylesheet href=missing.css>\
         <style id=s>@import url(\"http://other.test/i.css\");</style>",
    );
    for (url, css) in [
        ("http://site.test/same.css", "p { color: green }"),
        ("http://other.test/a.css", "p { color: red }"),
        ("http://site.test/tainted.css", "p { color: blue }"),
        ("http://other.test/cors.css", "p { margin: 0 }"),
        ("http://other.test/i.css", "p { padding: 0 }"),
    ] {
        loader.insert(url, "text/css", css, Duration::ZERO);
    }
    thread.browser.set_loader(Some(Rc::new(Tainting(loader.clone()))));
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let probe = |id: &str| {
        eval(
            &thread,
            page,
            &format!(
                "(() => {{ const e = document.getElementById('{id}'); \
                 const sheet = e.localName === 'style' ? e.sheet.cssRules[0].styleSheet : e.sheet; \
                 if (!sheet) return 'no sheet'; \
                 return ['cssRules', 'rules', 'insertRule', 'deleteRule'].map(what => {{ try {{ \
                   if (what === 'insertRule') sheet.insertRule('q {{ }}', 0); \
                   else if (what === 'deleteRule') sheet.deleteRule(0); \
                   else sheet[what].length; \
                   return 'ok'; }} catch (x) {{ return x.name; }} }}).join(','); }})()"
            ),
        )
    };
    assert_eq!(probe("same"), "ok,ok,ok,ok");
    let thrown = "SecurityError,SecurityError,SecurityError,SecurityError";
    assert_eq!(probe("other"), thrown);
    assert_eq!(probe("tainted"), thrown);
    assert_eq!(probe("s"), thrown);
    // A network error is no CORS-same-origin response either (as Chrome: the sheet it leaves).
    assert_eq!(probe("failed"), thrown);
    // A CORS request: the static loader answers it as a CORS-same-origin response.
    assert_eq!(probe("cors"), "ok,ok,ok,ok");
}

/// Origin-cleanness is the sheet object's own response's, checked at every rule access: a
/// `CSSRuleList` kept from a clean `<link>` sheet (top level, or an `@media` rule's) sees none of
/// the rules of the cross-origin no-CORS sheet the link is repointed to, through `length`,
/// `item()` or an index; the link's `sheet` is a new object whose rules throw; an edit through
/// the old object changes nothing of the new. An `@import`ed sheet is never adoptable, a
/// readable parent's opaque import included (security review cycle 3, HIGH 2).
#[test]
fn a_repointed_link_gets_a_new_sheet_and_retained_rule_lists_see_none_of_it() {
    let (mut thread, page, loader) = setup(
        "<link id=l rel=stylesheet href=clean.css><style id=s>@import url(\"http://other.test/i.css\"); @import url(\"same.css\");</style>",
    );
    for (url, css) in [
        ("http://site.test/clean.css", "p { color: green } @media all { q { color: green } }"),
        ("http://other.test/secret.css", "p { color: red } @media all { q { --secret: 1 } } r { }"),
        ("http://other.test/i.css", "p { padding: 0 }"),
        ("http://site.test/same.css", "p { margin: 0 }"),
    ] {
        loader.insert(url, "text/css", css, Duration::ZERO);
    }
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    eval(
        &thread,
        page,
        "globalThis.old = document.getElementById('l').sheet; globalThis.kept = old.cssRules; \
         globalThis.inner = kept[1].cssRules; String(kept.length) + inner.length",
    );
    eval(
        &thread,
        page,
        "{ const link = document.getElementById('l'); globalThis.loaded = false; \
         link.addEventListener('load', () => loaded = true); link.addEventListener('error', () => loaded = true); \
         link.href = 'http://other.test/secret.css'; } ''",
    );
    for _ in 0..20 {
        settle(&mut thread);
        if eval(&thread, page, "String(loaded)") == "true" {
            break;
        }
    }
    assert_eq!(eval(&thread, page, "String(loaded)"), "true", "the repointed sheet loaded");
    let seen = eval(
        &thread,
        page,
        "globalThis.thrown = f => { try { f(); return 'ok'; } catch (e) { return e.name; } }; \
         globalThis.l = document.getElementById('l'); \
         [kept.length, kept.item(0), kept[0], inner.length, inner.item(0), l.sheet === old, \
          thrown(() => l.sheet.cssRules), thrown(() => l.sheet.cssRules.item(0)), \
          thrown(() => old.insertRule('s { --leak: 1 }', 0)), old.cssRules.length].join('|')",
    );
    assert_eq!(seen, "0|||0||false|SecurityError|SecurityError|ok|0");
    let adopted = eval(
        &thread,
        page,
        "globalThis.rules = document.getElementById('s').sheet.cssRules; \
         [thrown(() => rules[0].styleSheet.cssRules), thrown(() => { document.adoptedStyleSheets = [rules[0].styleSheet]; }), \
          thrown(() => { document.adoptedStyleSheets = [rules[1].styleSheet]; }), document.adoptedStyleSheets.length].join('|')",
    );
    assert_eq!(adopted, "SecurityError|NotAllowedError|NotAllowedError|0");
}

/// A linked sheet redirected to another directory is at its URL after redirects: the render
/// snapshot names it there (so the renderer resolves its `url()`s against it, as layout does) and
/// its `@import`s resolve against it in CSSOM too. Layout took the requested href as the sheet's
/// URL (security review cycle 3, B1).
#[test]
fn a_redirected_link_sheet_is_at_its_final_url() {
    let (mut thread, page, loader) = setup("<link id=l rel=stylesheet href=a.css>");
    loader.insert("http://site.test/a.css", "text/css", "@import \"b.css\"; p { background: url(icon.png) }", Duration::ZERO);
    loader.insert("http://site.test/dir/b.css", "text/css", "q { }", Duration::ZERO);
    thread.browser.set_loader(Some(Rc::new(Redirected(loader.clone()))));
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let page_dom = thread.browser.page(page).unwrap().main_frame.page_dom.clone().unwrap();
    let snapshot = page_dom.render_snapshot("http://site.test/", None);
    assert!(snapshot.html.contains("href=\"http://site.test/dir/a.css\""), "{}", snapshot.html);
    // (Its text is keyed by the link, which carries the key: never by URL.)
    let key = snapshot.sheets.keys().next().expect("the sheet").clone();
    // (The engine's sheet key, under the document's nonce name.)
    assert!(snapshot.html.contains(&format!("data-pyro-{}-sheet=\"{key}\"", snapshot.nonce)), "{}", snapshot.html);
    assert_eq!(
        eval(&thread, page, "document.getElementById('l').sheet.cssRules[0].styleSheet?.href ?? 'none'"),
        "http://site.test/dir/b.css"
    );
}

/// Every retained CSSOM object is its sheet object's: a `<style>`'s rule list kept from before
/// its text was replaced sees none of the new rules; a `CSSImportRule` kept from a link before it
/// was repointed gives no sheet (it resolved against the link's current response); a rule kept
/// from the old text reads only its own content (security review cycle 4, 2a).
#[test]
fn retained_cssom_objects_stay_with_their_generation() {
    let (mut thread, page, loader) = setup(
        "<style id=s>p { color: green }</style><link id=l rel=stylesheet href=a.css>",
    );
    loader.insert("http://site.test/a.css", "text/css", "@import \"i.css\"; p { }", Duration::ZERO);
    loader.insert("http://site.test/i.css", "text/css", "q { }", Duration::ZERO);
    loader.insert("http://site.test/b.css", "text/css", "@import \"secret.css\"; r { }", Duration::ZERO);
    loader.insert("http://site.test/secret.css", "text/css", "s { --secret: 1 }", Duration::ZERO);
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    eval(
        &thread,
        page,
        "globalThis.list = document.getElementById('s').sheet.cssRules; globalThis.rule = list[0]; \
         globalThis.imp = document.getElementById('l').sheet.cssRules[0]; \
         document.getElementById('s').textContent = 'b { --replaced: 1 } i { }'; \
         document.getElementById('l').href = 'b.css'; ''",
    );
    settle(&mut thread);
    let seen = eval(
        &thread,
        page,
        "[list.length, rule.cssText, rule.style.color, imp.styleSheet === null, \
          document.getElementById('s').sheet.cssRules.length].join('|')",
    );
    assert_eq!(seen, "0|p { color: green; }|green|true|2");
}

/// A link rejected at the style sheet limit has a new (failed) response: a sheet object script
/// kept from its earlier response is detached (the rejection fired `error` without advancing
/// the generation: security review cycle 4, 2b).
#[test]
fn a_link_rejected_at_the_limit_detaches_its_old_sheet() {
    let (mut thread, page, loader) = setup("<link id=l rel=stylesheet href=x.css><p id=p>p</p>");
    loader.insert("http://site.test/x.css", "text/css", "p { color: green }", Duration::ZERO);
    for i in 0..130 {
        loader.insert(&format!("http://site.test/{i}.css"), "text/css", "q { }", Duration::ZERO);
    }
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    eval(
        &thread,
        page,
        "globalThis.kept = document.getElementById('l').sheet; globalThis.keptRules = kept.cssRules; \
         document.getElementById('l').rel = 'alternate'; \
         for (let i = 0; i < 130; i++) { const n = document.createElement('link'); n.rel = 'stylesheet'; n.href = i + '.css'; document.head.append(n); } ''",
    );
    settle(&mut thread);
    eval(&thread, page, "document.getElementById('l').rel = 'stylesheet'; ''");
    settle(&mut thread);
    // An edit through the kept object goes nowhere: it is not the rejected link's sheet.
    eval(&thread, page, "kept.insertRule('p { --leak: 1 }', 0); ''");
    settle(&mut thread);
    assert_eq!(
        eval(&thread, page, "String(keptRules.length) + '|' + getComputedStyle(document.getElementById('p')).getPropertyValue('--leak')"),
        "0|"
    );
}

/// A redirected sheet's fonts resolve against its URL after redirects, as its layout does:
/// `document.fonts.load()` asks for `dir/face.woff2`, never the original directory's (the font
/// base was rebuilt from the link's href: security review cycle 4, S2).
#[test]
fn a_redirected_sheets_fonts_resolve_against_its_final_url() {
    let (mut thread, page, loader) = setup("<link id=l rel=stylesheet href=a.css><p style='font-family: F'>x</p>");
    loader.insert(
        "http://site.test/a.css",
        "text/css",
        "@font-face { font-family: F; src: url(face.woff2) }",
        Duration::ZERO,
    );
    loader.insert_bytes("http://site.test/dir/face.woff2", "font/woff2", b"not a font", Duration::ZERO);
    thread.browser.set_loader(Some(Rc::new(Redirected(loader.clone()))));
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    // The faces `document.fonts` loads and checks (`PageDom::css_font_faces`).
    let page_dom = thread.browser.page(page).unwrap().main_frame.page_dom.clone().unwrap();
    let sources: Vec<String> = page_dom
        .css_font_faces()
        .iter()
        .flat_map(|face| face.sources.iter())
        .filter_map(|source| match source {
            pyro_dom::font_face::FontSource::Url(url, _, _) => Some(url.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(sources, ["http://site.test/dir/face.woff2"]);
}

/// What the page hands its layout for an import checked against integrity metadata is kept
/// under a key with that metadata (it went under `integrity: None`, which a request without it
/// would have found: security review cycle 5, 2).
#[test]
fn an_integrity_checked_import_is_kept_under_its_integrity() {
    let css = "p { color: green }";
    let integrity = pyro_webapi::sri::sha256_expression(css.as_bytes());
    let (mut thread, page, loader) = setup(&format!("<style>@import url(\"a.css\" integrity(\"{integrity}\"));</style>"));
    loader.insert("http://site.test/a.css", "text/css", css, Duration::ZERO);
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let client = pyro_browser::document_client(&thread.browser.page(page).unwrap().main_frame);
    let bodies = thread.browser.layout_bodies(page).unwrap();
    let key = |integrity: Option<&str>| {
        let options = pyro_dom::layout::SubresourceOptions { integrity: integrity.map(str::to_owned), ..Default::default() };
        pyro_dom::layout::LayoutBodyKey::new(&client, "http://site.test/a.css", &options, pyro_dom::layout::SubresourceKind::Style)
    };
    assert!(bodies.get(&key(None)).is_none(), "never under no integrity");
    assert!(bodies.get(&key(Some(&integrity))).is_some(), "under its integrity");
}

/// A sheet's media list is its sheet object's: one kept across a repoint writes nowhere (it wrote
/// the element's `media`, which the replacement sheet uses); two sheets importing one request with
/// different referrers (their responses differ) each list their own response's rules (imports
/// were found by request text alone: security review cycle 5, 3).
#[test]
fn media_lists_and_imports_are_their_sheet_objects() {
    struct Referring(Rc<StaticLoader>);
    impl pyro_browser::ResourceLoader for Referring {
        fn fetch(&self, browser: &mut pyro_browser::Browser, request: pyro_browser::FetchRequest, done: pyro_browser::FetchDone) {
            let from_a = request.url.ends_with("/x.css") && request.referrer.as_deref().is_some_and(|r| r.ends_with("/a.css"));
            self.0.fetch(browser, request, Box::new(move |b, result| done(b, result.map(|mut r| {
                if from_a {
                    r.body = b"from-a { }".to_vec().into();
                }
                r
            }))));
        }
    }
    let (mut thread, page, loader) = setup(
        "<link id=l rel=stylesheet href=a.css media=screen><link id=k rel=stylesheet href=b.css>",
    );
    loader.insert("http://site.test/a.css", "text/css", "@import \"x.css\";", Duration::ZERO);
    loader.insert("http://site.test/b.css", "text/css", "@import \"x.css\";", Duration::ZERO);
    loader.insert("http://site.test/x.css", "text/css", "from-b { }", Duration::ZERO);
    loader.insert("http://site.test/c.css", "text/css", "q { }", Duration::ZERO);
    thread.browser.set_loader(Some(Rc::new(Referring(loader.clone()))));
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let imports = eval(
        &thread,
        page,
        "['l', 'k'].map(id => document.getElementById(id).sheet.cssRules[0].styleSheet?.cssRules[0]?.selectorText).join('|')",
    );
    assert_eq!(imports, "from-a|from-b", "each import is its own parent's");
    eval(&thread, page, "globalThis.m = document.getElementById('l').sheet.media; document.getElementById('l').href = 'c.css'; ''");
    settle(&mut thread);
    eval(&thread, page, "m.mediaText = 'print'; ''");
    let after = eval(&thread, page, "[document.getElementById('l').media, document.getElementById('l').sheet.media.mediaText].join('|')");
    assert_eq!(after, "screen|screen", "the kept list wrote nowhere");
}

/// A link repointed from sheet A to sheet B, both importing the same request: B's import is B's
/// sheet object's alone, so while it fails (or is pending) B's `CSSImportRule.styleSheet` is null,
/// never A's response and tainting (security review cycle 6, 3).
#[test]
fn a_repointed_links_import_is_never_the_previous_sheets() {
    struct SecondFails(Rc<StaticLoader>, std::cell::Cell<u32>);
    impl pyro_browser::ResourceLoader for SecondFails {
        fn fetch(&self, browser: &mut pyro_browser::Browser, mut request: pyro_browser::FetchRequest, done: pyro_browser::FetchDone) {
            if request.url.ends_with("/x.css") {
                self.1.set(self.1.get() + 1);
                if self.1.get() > 1 {
                    request.url = "http://site.test/gone.css".into();
                }
            }
            self.0.fetch(browser, request, done);
        }
    }
    let (mut thread, page, loader) = setup("<link id=l rel=stylesheet href=a.css>");
    loader.insert("http://site.test/a.css", "text/css", "@import \"x.css\";", Duration::ZERO);
    loader.insert("http://site.test/b.css", "text/css", "@import \"x.css\";", Duration::ZERO);
    loader.insert("http://site.test/x.css", "text/css", "from-a { }", Duration::ZERO);
    thread.browser.set_loader(Some(Rc::new(SecondFails(loader.clone(), Default::default()))));
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let read = "String(document.getElementById('l').sheet.cssRules[0].styleSheet?.cssRules[0]?.selectorText)";
    assert_eq!(eval(&thread, page, read), "from-a");
    eval(&thread, page, "document.getElementById('l').href = 'b.css'; ''");
    settle(&mut thread);
    assert_eq!(
        eval(&thread, page, "[document.getElementById('l').sheet.href.endsWith('b.css'), String(document.getElementById('l').sheet.cssRules[0].styleSheet)].join('|')"),
        "true|null"
    );
}

/// `disabled` is the sheet object's: a sheet object kept after its link was repointed cannot
/// disable the replacement; a disabled sheet keeps its rules (it only stops applying), so a kept
/// `cssRules` list still reports them after an unrelated DOM change (security review cycle 6, 4).
#[test]
fn disabled_is_the_sheet_objects_and_keeps_its_rules() {
    let (mut thread, page, loader) = setup("<link id=l rel=stylesheet href=a.css><link id=k rel=stylesheet href=k.css><p id=p>p</p>");
    loader.insert("http://site.test/a.css", "text/css", "p { color: rgb(1, 2, 3) }", Duration::ZERO);
    loader.insert("http://site.test/b.css", "text/css", "p { color: rgb(4, 5, 6) }", Duration::ZERO);
    loader.insert("http://site.test/k.css", "text/css", "q { } r { }", Duration::ZERO);
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    eval(&thread, page, "globalThis.old = document.getElementById('l').sheet; document.getElementById('l').href = 'b.css'; ''");
    settle(&mut thread);
    assert_eq!(
        eval(&thread, page, "old.disabled = true; [document.getElementById('l').sheet.disabled, getComputedStyle(p).color].join('|')"),
        "false|rgb(4, 5, 6)"
    );
    assert_eq!(
        eval(&thread, page, "globalThis.ks = document.getElementById('k').sheet; globalThis.rs = ks.cssRules; ks.disabled = true; document.body.append(document.createElement('i')); [ks.disabled, rs.length, ks.cssRules.length].join('|')"),
        "true|2|2"
    );
}

/// A new sheet object starts enabled: disable a link's sheet, repoint the link, and the
/// replacement applies with `disabled` false, while the old object keeps reading what it was set
/// to and toggles nothing; the same for a `<style>` whose text is replaced (Chrome; security
/// review cycle 7, 2).
#[test]
fn a_new_sheet_object_starts_enabled() {
    let (mut thread, page, loader) = setup("<link id=l rel=stylesheet href=a.css><style id=s>i { color: rgb(7, 8, 9) }</style><p id=p>p</p><i id=i>i</i>");
    loader.insert("http://site.test/a.css", "text/css", "p { color: rgb(1, 2, 3) }", Duration::ZERO);
    loader.insert("http://site.test/b.css", "text/css", "p { color: rgb(4, 5, 6) }", Duration::ZERO);
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    eval(&thread, page, "globalThis.old = document.getElementById('l').sheet; old.disabled = true; document.getElementById('l').href = 'b.css'; ''");
    settle(&mut thread);
    assert_eq!(
        eval(&thread, page, "const l = document.getElementById('l'); const r = [old.disabled, l.sheet === old, l.sheet.disabled, getComputedStyle(p).color]; old.disabled = false; old.disabled = true; r.push(l.sheet.disabled, getComputedStyle(p).color); r.join('|')"),
        "true|false|false|rgb(4, 5, 6)|false|rgb(4, 5, 6)"
    );
    eval(&thread, page, "globalThis.st = document.getElementById('s').sheet; st.disabled = true; document.getElementById('s').textContent = 'i { color: rgb(9, 9, 9) }'; ''");
    settle(&mut thread);
    assert_eq!(
        eval(&thread, page, "[st.disabled, document.getElementById('s').sheet.disabled, getComputedStyle(document.getElementById('i')).color].join('|')"),
        "true|false|rgb(9, 9, 9)"
    );
}

/// `disabled` is one flag per sheet object whichever setter writes it, and a replaced sheet's
/// successor is enabled at once (Chrome, checked headless; security review cycle 8, 1):
/// `style.disabled` and `sheet.disabled` are the same flag; replacing a `<style>`'s text gives an
/// enabled sheet immediately (no task needed), while the old object keeps reading `true` however
/// it was disabled and whenever its getter first ran; a link's `disabled` (the attribute) leaves
/// it no sheet and applying nothing at once, and enabling it again loads a new, enabled sheet.
#[test]
fn disabled_is_one_flag_per_sheet_object_switched_synchronously() {
    let (mut thread, page, loader) = setup(
        "<style id=s>i { color: rgb(1, 1, 1) }</style><style id=t>b { color: rgb(2, 2, 2) }</style>\
         <link id=l rel=stylesheet href=a.css><p id=p>p</p><i id=i>i</i><b id=b>b</b>",
    );
    loader.insert("http://site.test/a.css", "text/css", "p { color: rgb(3, 3, 3) }", Duration::ZERO);
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    let color = |id: &str| format!("getComputedStyle(document.getElementById('{id}')).color");
    // The element's IDL attribute, with no getter of the old object run before the replacement.
    assert_eq!(
        eval(&thread, page, &format!("globalThis.os = s.sheet; s.disabled = true; const r = [os.disabled, {}]; s.textContent = 'i {{ color: rgb(4, 4, 4) }}'; r.push(s.disabled, s.sheet.disabled, os.disabled, s.sheet === os, {}); r.join('|')", color("i"), color("i"))),
        "true|rgb(0, 0, 0)|false|false|true|false|rgb(4, 4, 4)"
    );
    // The sheet's own attribute, read at once after the replacement.
    assert_eq!(
        eval(&thread, page, &format!("globalThis.ot = t.sheet; ot.disabled = true; t.textContent = 'b {{ color: rgb(5, 5, 5) }}'; [t.disabled, t.sheet.disabled, ot.disabled, {}].join('|')", color("b"))),
        "false|false|true|rgb(5, 5, 5)"
    );
    settle(&mut thread);
    assert_eq!(eval(&thread, page, &format!("[s.sheet.disabled, os.disabled, t.sheet.disabled, ot.disabled, {}, {}].join('|')", color("i"), color("b"))), "false|true|false|true|rgb(4, 4, 4)|rgb(5, 5, 5)");
    // A link's `disabled`: no sheet and nothing applied at once; enabled again, a new sheet.
    assert_eq!(
        eval(&thread, page, &format!("globalThis.ol = l.sheet; ol.disabled = true; ol.disabled = false; l.disabled = true; [l.hasAttribute('disabled'), l.sheet, {}].join('|')", color("p"))),
        "true||rgb(0, 0, 0)"
    );
    eval(&thread, page, "l.disabled = false; ''");
    settle(&mut thread);
    assert_eq!(
        eval(&thread, page, &format!("[l.disabled, l.sheet === ol, l.sheet.disabled, {}].join('|')", color("p"))),
        "false|false|false|rgb(3, 3, 3)"
    );
}

/// Disabling each of many sheet objects of one `<style>` keeps bounded bookkeeping: the page holds
/// the current sheet object's flag only (a detached one's lives in its wrappers), so 10,000
/// replace-and-disable rounds leave at most one entry, and the semantics hold (security review
/// cycle 9, 1).
#[test]
fn disabling_many_sheet_generations_keeps_bounded_bookkeeping() {
    let (mut thread, page, _loader) = setup("<style id=s>i { color: rgb(1, 1, 1) }</style><i id=i>i</i>");
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    assert_eq!(
        eval(
            &thread,
            page,
            "globalThis.kept = s.sheet; kept.disabled = true; \
             for (let i = 0; i < 10000; i++) { s.textContent = 'i { color: rgb(2, 2, ' + (i % 200) + ') }'; if (i % 2) s.sheet.disabled = true; else s.disabled = true; } \
             [kept.disabled, s.disabled, s.sheet.disabled].join('|')"
        ),
        "true|true|true"
    );
    let page_dom = thread.browser.page(page).unwrap().main_frame.page_dom.clone().unwrap();
    assert!(pyro_webapi::css::sheet_flag_count(&page_dom) <= 1, "{}", pyro_webapi::css::sheet_flag_count(&page_dom));
    eval(&thread, page, "s.textContent = 'i { color: rgb(3, 3, 3) }'; ''");
    assert_eq!(eval(&thread, page, "[kept.disabled, s.disabled, getComputedStyle(i).color].join('|')"), "true|false|rgb(3, 3, 3)");
}

/// An `xml-stylesheet` instruction a script inserts into the document loads its sheet (Chrome does,
/// HTML's parser making a comment of one), but only in the document of a browsing context: one in a
/// `createHTMLDocument()` or `DOMParser` document, in `<template>` contents or parsed from
/// `innerHTML` (a comment) makes no request.
#[test]
fn an_xml_stylesheet_instruction_loads_only_in_the_browsing_contexts_document() {
    let (mut thread, page, loader) = setup(
        "<body><script>\
         const pi = (doc, name) => doc.insertBefore(doc.createProcessingInstruction('xml-stylesheet', 'href=\"http://site.test/' + name + '.css\"'), doc.firstChild);\
         pi(document, 'main');\
         pi(document.implementation.createHTMLDocument(''), 'created');\
         pi(new DOMParser().parseFromString('<p>x</p>', 'text/html'), 'parsed');\
         pi(document.createElement('template').content.ownerDocument, 'template');\
         document.body.innerHTML = '<?xml-stylesheet href=\"http://site.test/inner.css\"?>';\
         </script>",
    );
    for name in ["main", "created", "parsed", "template", "inner"] {
        loader.insert(&format!("http://site.test/{name}.css"), "text/css", "p { color: green }", Duration::ZERO);
    }
    thread.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut thread);
    assert!(loader.referer_of("http://site.test/main.css").is_some(), "the document's own instruction loads");
    for name in ["created", "parsed", "template", "inner"] {
        assert_eq!(loader.referer_of(&format!("http://site.test/{name}.css")), None, "{name}: no request");
    }
}
