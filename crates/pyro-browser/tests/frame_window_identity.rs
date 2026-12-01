//! A child frame's WindowProxy across navigations to documents of another origin.
//!
//! A script that holds a frame's window (`iframe.contentWindow` taken earlier, `event.source`, `window[0]`, a
//! sibling's or the old document's own `window`) must keep reaching what its origin may reach, and nothing
//! else, whichever document the frame shows next; and it must stay the same object as `iframe.contentWindow`
//! (HTML: one WindowProxy per browsing context).
//!
//! That needs the kept-window stand-in (JavaScriptCore patch 0033, `Realm::can_adopt_global_proxy`), which a build
//! against the system JavaScriptCore (`PYRO_JSC=system`: the macOS release archives and the Intel npm browser) does
//! not have. On such a build every test of this file that needs it is ignored (the build script of this crate sets
//! `pyro_system_jsc`), and the `system_jsc` module's tests run instead: they assert what the fix guarantees without
//! the stand-in (a window kept from before the frame left a document does not read the document the frame shows
//! now, nor report its URL; what the old document posts does not arrive in the new one's name; a navigation
//! started through the window sends the starter's origin as its referrer; the same with a Document-Isolation-Policy
//! document as the target).
use pyro_browser::{BrowserThread, NavigateOpts, PageId};
use pyro_js::Realm;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The requests of the `/rec` paths the servers got: (path, header lines).
static SEEN: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// The header `name` of the request that reached path `path` (lowercase compare), or "-". (The recorder is shared
/// by the tests that run at once: each of them records on paths of its own and none clears it.)
fn seen_header(path: &str, name: &str) -> String {
    let seen = SEEN.lock().unwrap();
    let Some((_, headers)) = seen.iter().rev().find(|(p, _)| p == path) else { return "NOT-SEEN".into() };
    headers
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_owned()))
        .unwrap_or_else(|| "-".into())
}

/// Runs the loop until the recorder has the request for `path`: the positive marker of a negative assertion (a
/// request made after the ones that must not arrive did arrive). The bound only fails a test that never gets it.
fn wait_seen(rig: &mut Rig, path: &str) {
    let give_up = Instant::now() + Duration::from_secs(20);
    while seen_header(path, "host") == "NOT-SEEN" {
        assert!(Instant::now() < give_up, "the request for {path} never arrived");
        rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(25)));
    }
}

/// A local server: `body` makes the response of a path.
struct Server {
    origin: String,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn bind() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        (listener, origin)
    }

    fn start(listener: TcpListener, origin: String, body: impl Fn(&str) -> String + Send + 'static) -> Self {
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                if reader.read_line(&mut request).unwrap_or(0) == 0 {
                    continue;
                }
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    headers.push(line.trim().to_owned());
                }
                if path.starts_with("/rec") {
                    SEEN.lock().unwrap().push((path.clone(), headers.join("\n")));
                }
                if path == "/stop" {
                    break;
                }
                let body = body(&path);
                // Paths that ask for a header: the policies the tests' documents are served with.
                let mut extra = String::new();
                if path.starts_with("/dip") {
                    extra.push_str("Document-Isolation-Policy: isolate-and-credentialless\r\n");
                }
                if path.starts_with("/csp") {
                    extra.push_str("Content-Security-Policy: script-src 'self' 'unsafe-inline'; require-trusted-types-for 'script'\r\n");
                }
                if path.starts_with("/unsafe") {
                    extra.push_str("Referrer-Policy: unsafe-url\r\n");
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self { origin, thread: Some(thread) }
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

/// Two other origins' documents, the embedder's own, and the page that embeds them.
struct Rig {
    t: BrowserThread,
    page: PageId,
    a: String,
    b: String,
    c: String,
    _servers: Vec<Server>,
}

/// What a script of the embedder runs: the probe of a window, which says for each thing it reads either what
/// it got or `!` and the name of the error.
const HELPERS: &str = r#"
globalThis.T = f => { try { return String(f()); } catch (e) { return '!' + e.name; } };
globalThis.probe = w => ['document', 'href', 'expando', 'text', 'cookie', 'name', 'eval'].map(k => k + '=' + T(() => ({
  document: () => typeof w.document, href: () => w.location.href, expando: () => w.secretExpando,
  text: () => w.document.body.textContent.trim().slice(0, 9), cookie: () => w.document.cookie, name: () => w.name,
  eval: () => w.eval('typeof document + typeof secretExpando + typeof sExpando')
})[k]())).join(' ');
// Nothing of the victim: every reading that is not a SecurityError is a leak (a TypeError or a ReferenceError is a
// broken native, not a refusal by design).
// (`eval` of a shielded window is refused like any other name: a working one of an empty realm is no refusal.)
globalThis.leaks = p => p.split(' ').filter(kv => !kv.endsWith('=!SecurityError')).join(' ');
"#;

const SECRET_PAGE: &str = "<body>B-SECRET<script>window.secretExpando=42;window.name='B-NAME';\
    addEventListener('message',e=>{if(e.data==='ping')e.source.postMessage('PONG:'+location.pathname,'*')})</script>";

impl Rig {
    fn new() -> Rig {
        Rig::with_top("/top")
    }

    /// The rig whose embedder page is the embedder origin's document `top_path`.
    fn with_top(top_path: &str) -> Rig {
        let (a_listener, a) = Server::bind();
        let (b_listener, b) = Server::bind();
        let (c_listener, c) = Server::bind();
        let servers = vec![
            Server::start(b_listener, b.clone(), |path| match path {
                p if p.starts_with("/bcsend") => "<body>BCS<script>new BroadcastChannel('bc').postMessage('from-b')</script>".to_string(),
                p if p.starts_with("/bc") => "<body>BC<script>new BroadcastChannel('bc').onmessage = e => parent.postMessage('BC-HEARD:' + e.data, '*')</script>".to_string(),
                _ => SECRET_PAGE.to_string(),
            }),
            Server::start(c_listener, c.clone(), |path| match path {
                // A widget of origin C that holds the window of the embedder's first frame, and says what it reads of it.
                p if p.starts_with("/gz") => "<body>GZ<script>const T = f => { try { return String(f()); } catch (x) { return '!' + x.name; } }; \
                    addEventListener('message', e => { \
                      if (e.data === 'hold') { window.wF = parent.frames[0]; parent.postMessage('H:held', '*'); } \
                      if (e.data === 'probe') parent.postMessage('H:' + [T(() => wF === parent.frames[0]), T(() => typeof wF.document), T(() => wF.document.body.textContent.trim().slice(0, 8)), T(() => typeof parent.frames[0].document)].join(','), '*'); \
                    })</script>".to_string(),
                // A document that reports each message it gets, with the origin it carries; a transferred port is kept
                // under the message's data, and `on:<port>:<text>` posts text on it.
                p if p.starts_with("/g") => "<body>G<script>addEventListener('message', e => { \
                    if (e.ports && e.ports[0]) window[e.data] = e.ports[0]; \
                    if (typeof e.data === 'string' && e.data.startsWith('on:')) { const [, name, text] = e.data.split(':'); window[name].postMessage(text); } \
                    if (e.data !== 'ping') parent.postMessage('GOT:' + e.origin + ':' + e.data, '*'); })</script>".to_string(),
                _ => SECRET_PAGE.replace("B-SECRET", "C-SECRET"),
            }),
            Server::start(a_listener, a.clone(), |path| match path {
                p if p.starts_with("/csptop") => "<body>TOP<script>window.cspReady = 1</script>".to_string(),
                p if p.starts_with("/top") => "<body>TOP".to_string(),
                p if p.starts_with("/gc") => "<body>GC<iframe id=inner></iframe>".to_string(),
                // The isolated document the system-JSC tests navigate to (its text and names are its own).
                p if p.starts_with("/dip-new") => "<body>DIP-NEW-SECRET<script>window.dipExpando=7;window.name='DIP-NAME'</script>".to_string(),
                _ => "<body>S-OLD-TEXT<script>window.sExpando=1;window.name='S-NAME'</script>".to_string(),
            }),
        ];
        let mut t = crate::browser_thread().unwrap();
        t.enable_network(Default::default()).unwrap();
        let page = t.browser.create_page().unwrap();
        t.browser.navigate(page, NavigateOpts::address_bar(format!("{a}{top_path}"))).unwrap();
        let mut rig = Rig { t, page, a, b, c, _servers: servers };
        let top = format!("{}{top_path}", rig.a);
        rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_none() && f.loaded && f.url == top));
        rig.eval(HELPERS);
        rig
    }

    fn root(&self) -> Realm {
        self.t.browser.page(self.page).unwrap().main_frame.main_realm().unwrap().clone()
    }

    fn eval(&self, script: &str) -> String {
        let realm = self.root();
        let scope = realm.scope().unwrap();
        scope.eval(script, Some("frame-window-identity.js"), 1).unwrap_or_else(|e| panic!("{script}: {}", e.details(&scope).text())).to_string().unwrap()
    }

    fn run_until(&mut self, done: impl Fn(&pyro_browser::Browser, PageId) -> bool) {
        let page = self.page;
        let outcome = self.t.run_until(Some(Instant::now() + Duration::from_secs(10)), |br| done(br, page));
        let frames: Vec<String> =
            self.t.browser.frames(page).iter().map(|f| format!("{} loaded={} parent={}", f.url, f.loaded, f.parent.is_some())).collect();
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "timed out; frames: {frames:?}");
    }

    /// Runs the loop until the embedder's script `condition` is true.
    fn wait_for(&mut self, condition: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.eval(condition) != "true" {
            assert!(Instant::now() < deadline, "timed out waiting for {condition}");
            self.t.run_until_idle(Some(Instant::now() + Duration::from_millis(50)));
        }
    }

    /// Runs `script` (which starts a navigation of the first child frame) and waits until that frame has
    /// loaded a document whose URL starts with `url`.
    fn frame_goes(&mut self, script: &str, url: &str) {
        self.eval(script);
        let url = url.to_string();
        self.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.starts_with(&url)));
        // The load event and the frame's last tasks.
        self.t.run_until_idle(Some(Instant::now() + Duration::from_millis(100)));
    }
}

/// The frame, its first window (kept as `w0`) taken as `how` while the frame shows `before`.
fn frame_with_window(rig: &mut Rig, before: Option<&str>) {
    match before {
        None => rig.eval("globalThis.f = document.createElement('iframe'); document.body.append(f); globalThis.w0 = f.contentWindow; 0"),
        Some(url) => {
            let url = url.to_string();
            rig.eval(&format!("globalThis.f = document.createElement('iframe'); f.src = '{url}'; document.body.append(f); 0"));
            rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.starts_with(&url)));
            rig.eval("globalThis.w0 = f.contentWindow; 0")
        }
    };
}

/// The tests that use this need the kept-window stand-in. A build against the system JavaScriptCore has none: with
/// `PYRO_JSC=system` they are ignored (see the file's comment) and `system_jsc` runs. A build that lacks the support
/// without that setting (no patched JavaScriptCore was found, so the system framework was linked) fails here, where
/// it used to pass by returning at once without testing anything.
fn needs_stand_in() {
    assert!(
        Realm::can_adopt_global_proxy(),
        "this JavaScriptCore lacks the kept-window support (patch 0033): build with PYRO_JSC=system, which ignores this test \
         and runs the system_jsc tests instead, or against the patched JavaScriptCore (scripts/jsc/build.sh)"
    );
}

fn assert_nothing_leaks(rig: &Rig, what: &str) {
    let probed = rig.eval("probe(w0)");
    assert_eq!(rig.eval("leaks(probe(w0))"), "", "{what}: w0 read {probed}");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_kept_at_about_blank_reaches_nothing_of_a_document_of_another_origin() {
    needs_stand_in();
    let mut rig = Rig::new();
    frame_with_window(&mut rig, None);
    let b = rig.b.clone();
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    assert_nothing_leaks(&rig, "blank -> other origin");
    // The same object as the frame's window, and the cross-origin readable set works through it.
    assert_eq!(
        rig.eval("[w0 === f.contentWindow, T(() => w0.window === w0), T(() => w0.self === w0), T(() => w0.frames === w0), T(() => w0.top === window.top), T(() => w0.parent === window)].join()"),
        "true,true,true,true,true,true"
    );
    assert_eq!(rig.eval("[w0.closed, w0.length, typeof w0.postMessage, typeof w0.focus, String(w0.then), String(w0.opener)].join()"), "false,0,function,function,undefined,null");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_kept_on_a_same_origin_document_reaches_nothing_of_the_next_origin_and_follows_the_frame_back() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    assert_eq!(rig.eval("probe(w0)"), "document=object href=".to_string() + &a + "/s expando=undefined text=S-OLD-TEX cookie= name=S-NAME eval=objectundefinednumber");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    assert_nothing_leaks(&rig, "same origin -> other origin");
    assert_eq!(rig.eval("String(w0 === f.contentWindow)"), "true");
    // Back to the first origin: the one object reaches the new document of that origin in full again.
    rig.frame_goes(&format!("f.src = '{a}/s?again'; 0"), &format!("{a}/s?again"));
    assert_eq!(rig.eval("String(w0 === f.contentWindow) + ' ' + probe(w0)"), format!("true document=object href={a}/s?again expando=undefined text=S-OLD-TEX cookie= name=S-NAME eval=objectundefinednumber"));
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn the_frame_navigating_itself_changes_nothing_for_a_holder() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    // The document's own script navigates it (location.href), then a form, a meta refresh.
    rig.frame_goes(&format!("w0.eval(\"location.href = '{b}/x'\"); 0"), &format!("{b}/x"));
    assert_nothing_leaks(&rig, "location.href");
    rig.frame_goes(&format!("f.src = '{a}/s'; 0"), &format!("{a}/s"));
    rig.frame_goes(
        &format!("w0.eval(\"var m = document.createElement('meta'); m.httpEquiv = 'refresh'; m.content = '0;url={b}/x2'; document.head.append(m)\"); 0"),
        &format!("{b}/x2"),
    );
    assert_nothing_leaks(&rig, "meta refresh");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn every_way_to_hold_the_window_is_the_same_object_and_reads_nothing_after_the_hop() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    // `window[0]`, `frames[0]`, `window.name`'s named access, a sibling frame's reference, a message's `source`.
    rig.eval(&format!("globalThis.f = document.createElement('iframe'); f.name = 'kept'; f.src = '{a}/s'; document.body.append(f); 0"));
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded));
    rig.eval(
        "globalThis.held = [window[0], frames[0], window.kept, f.contentWindow]; \
         globalThis.q = document.createElement('iframe'); q.src = location.origin + '/s'; document.body.append(q); 0",
    );
    rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some() && f.loaded).count() == 2);
    rig.eval("q.contentWindow.cap = f.contentWindow; globalThis.fromSibling = () => q.contentWindow.eval('probe_cap()'); q.contentWindow.eval('window.probe_cap = () => { const w = cap; return [typeof w.document, T(() => w.location.href), T(() => w.document.body.textContent)].join(\" \"); }'); 0");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    for k in 0..4 {
        assert_eq!(rig.eval(&format!("String(held[{k}] === f.contentWindow)")), "true", "held[{k}]");
        assert_eq!(rig.eval(&format!("leaks(probe(held[{k}]))")), "", "held[{k}]");
    }
    let sibling = rig.eval("(() => { try { return q.contentWindow.probe_cap() } catch (e) { return '!' + e.name } })()");
    assert!(!sibling.contains("B-SECRET") && !sibling.contains(&b), "a sibling's reference read {sibling}");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn what_the_old_document_left_behind_reads_nothing_of_the_new_one() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval(
        "globalThis.d0 = f.contentDocument; globalThis.l0 = w0.location; globalThis.h0 = w0.history; \
         globalThis.ev = w0.eval; globalThis.fn0 = w0.eval('(function () { return window })'); \
         globalThis.perf0 = w0.performance; globalThis.nav0 = w0.navigator; 0",
    );
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    // The old document still has its own state.
    assert_eq!(rig.eval("d0.body.textContent.trim().slice(0, 9) + ' ' + d0.URL"), format!("S-OLD-TEX {a}/s"));
    // A Location of it says what it said, not where the frame is now.
    assert_eq!(rig.eval("l0.href"), format!("{a}/s"));
    assert_eq!(rig.eval("l0.origin"), a);
    // It changes nothing of the new document: its history and its location.
    assert_eq!(rig.eval("T(() => { h0.pushState(null, '', '?pushed'); return 'pushed' })"), "!SecurityError");
    assert_eq!(rig.eval("T(() => h0.length)"), "!SecurityError");
    assert_eq!(rig.eval("T(() => { l0.hash = '#x'; l0.replace('/s?navigated'); return 'called' })"), "called");
    // The marker, after the old document's navigation: a request of the embedder to the same server (a navigation
    // the old document started would be queued ahead of it), and the frame's own load of what the embedder asks.
    rig.eval(&format!("globalThis.m = document.createElement('iframe'); m.src = '{a}/s?marker'; document.body.append(m); 0"));
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.ends_with("/s?marker")));
    assert_eq!(rig.t.browser.frames(rig.page).iter().find(|f| f.parent.is_some()).map(|f| f.url.clone()).unwrap(), format!("{b}/x"));
    // The window that the old document hands out is the frame's proxy: it reads nothing of the new one.
    assert_eq!(rig.eval("leaks(probe(fn0()))"), "");
    assert_eq!(rig.eval("String(fn0() === f.contentWindow)"), "true");
    assert_eq!(rig.eval("T(() => ev('window') === f.contentWindow)"), "true");
    assert_eq!(rig.eval("leaks(probe(ev('this')))"), "");
    // Its own name for the frame and its frame count are not the new document's.
    assert_eq!(rig.eval("T(() => ev('name'))"), "");
    assert_eq!(rig.eval("T(() => ev('length'))"), "0");
    // And a performance object of it has no navigation entry of the document that replaced it.
    assert_eq!(rig.eval("T(() => perf0.getEntriesByType('navigation').length)"), "0");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_kept_before_a_data_url_and_before_a_sandbox_never_reads_the_opaque_document() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    frame_with_window(&mut rig, None);
    rig.eval("f.src = 'data:text/html,<body>DATA-SECRET'; 0");
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.starts_with("data:")));
    assert_nothing_leaks(&rig, "data: document");
    // A frame that gains the sandbox attribute: the next navigation is opaque, and so is what its old window reaches.
    rig.eval(&format!("document.querySelectorAll('iframe').forEach(i => i.remove()); globalThis.f = document.createElement('iframe'); f.src = '{a}/s'; document.body.append(f); 0"));
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.starts_with(&format!("{a}/s"))));
    rig.eval("globalThis.w0 = f.contentWindow; f.setAttribute('sandbox', 'allow-scripts'); 0");
    rig.frame_goes(&format!("f.src = '{a}/s?sandboxed'; 0"), &format!("{a}/s?sandboxed"));
    assert_nothing_leaks(&rig, "sandbox gained");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_of_a_third_origin_is_not_the_one_of_the_old_origin() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    let c = rig.c.clone();
    // The window of a frame of B, taken by a script of B in a frame of the embedder (a sibling of origin B).
    rig.eval(&format!("globalThis.f = document.createElement('iframe'); f.src = '{b}/x'; document.body.append(f); 0"));
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.starts_with(&b)));
    // The embedder (origin A) holds it as the cross-origin window, one object each time.
    assert_eq!(rig.eval("String(f.contentWindow === f.contentWindow)"), "true");
    rig.eval("globalThis.wb = f.contentWindow; 0");
    rig.frame_goes(&format!("f.src = '{c}/x'; 0"), &format!("{c}/x"));
    assert_eq!(rig.eval("leaks(probe(wb))"), "");
    assert_eq!(rig.eval("String(wb === f.contentWindow)"), "true");
    rig.frame_goes(&format!("f.src = '{a}/s'; 0"), &format!("{a}/s"));
    // The embedder's own origin again. The window it took while the frame was cross-origin is the stand-in
    // made for it, which stays cross-origin for good (a window taken while the frame was of the embedder's
    // origin is the one object that follows it back, as the other tests check).
    assert_eq!(rig.eval("leaks(probe(wb))"), "");
    assert_eq!(rig.eval("probe(f.contentWindow)").contains("text=S-OLD-TEX"), true);
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_hot_loop_on_the_kept_window_does_not_cache_the_old_target() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    // Enough iterations to compile the loop and cache what it reads, with the frame on the embedder's origin.
    rig.eval(
        "globalThis.hot = function hotRead() { let n = 0; for (let i = 0; i < 200000; i++) { if (w0.document !== undefined && w0.sExpando === 1) n++; } return n; }; \
         globalThis.hotName = function hotNamed() { let n = 0; for (let i = 0; i < 200000; i++) { try { if (w0.secretExpando === 42) n++; } catch (e) { } } return n; }; 0",
    );
    assert_eq!(rig.eval("hot()"), "200000");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    assert_eq!(rig.eval("T(() => hot())"), "!SecurityError");
    assert_eq!(rig.eval("hotName()"), "0");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_removed_frame_s_window_is_closed_and_a_sibling_frame_keeps_its_own() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    rig.eval("f.remove(); 0");
    rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(200)));
    assert_eq!(rig.eval("String(w0.closed)"), "true");
    assert_eq!(rig.eval("leaks(probe(w0))"), "");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn the_kept_window_posts_to_the_current_document_and_is_the_source_of_its_replies() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval("globalThis.heard = []; addEventListener('message', e => heard.push([e.data, e.source === w0, e.source === f.contentWindow, e.origin].join('|'))); 0");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    // The message reaches the document that is there now, which answers its sender.
    rig.eval("w0.postMessage('ping', '*'); 0");
    rig.wait_for("heard.length > 0");
    assert_eq!(rig.eval("heard.join()"), format!("PONG:/x|true|true|{b}"));
    // Its location is writable cross-origin (and only that): the frame goes where it is sent, in the same window.
    rig.frame_goes(&format!("w0.location = '{a}/s?via-window'; 0"), &format!("{a}/s?via-window"));
    assert_eq!(rig.eval("String(w0 === f.contentWindow) + ' ' + w0.location.href"), format!("true {a}/s?via-window"));
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_taken_from_a_message_before_the_hop_is_the_frames_window_after_it() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    // A document of the embedder's origin posts to its parent; the parent keeps `event.source`.
    rig.eval(&format!(
        "globalThis.sources = []; addEventListener('message', e => {{ if (e.data === 'hello') sources.push(e.source); }}); \
         globalThis.f = document.createElement('iframe'); f.src = '{a}/s'; document.body.append(f); 0"
    ));
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.contains("/s")));
    // (From a timer of the child: the sender of a message is the script that runs, not the one that asked.)
    rig.eval("f.contentWindow.eval(\"setTimeout(() => parent.postMessage('hello', '*'), 0)\"); 0");
    rig.wait_for("sources.length > 0");
    assert_eq!(rig.eval("String(sources[0] === f.contentWindow) + ' ' + sources.length + ' ' + typeof sources[0]"), "true 1 object", "before the hop");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    assert_eq!(rig.eval("String(sources[0] === f.contentWindow)"), "true");
    assert_eq!(rig.eval("leaks(probe(sources[0]))"), "");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_grandparent_s_window_of_a_grandchild_reads_nothing_after_the_grandchild_goes_to_another_origin() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    rig.eval(&format!("globalThis.f = document.createElement('iframe'); f.src = '{a}/gc'; document.body.append(f); 0"));
    rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some()).count() == 2);
    // The grandchild's window, taken by the grandparent through the child (all of the embedder's origin).
    rig.eval("globalThis.g = f.contentDocument.getElementById('inner'); globalThis.w0 = g.contentWindow; 0");
    rig.eval(&format!("f.contentWindow.eval(\"document.getElementById('inner').src = '{b}/x'\"); 0"));
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.url.starts_with(&b) && f.loaded));
    rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(100)));
    assert_nothing_leaks(&rig, "grandchild");
    assert_eq!(rig.eval("String(w0 === g.contentWindow && w0.parent === f.contentWindow && w0.top === window)"), "true");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_form_submission_and_history_traversal_follow_the_same_window() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    // The document's own form takes the frame to the other origin.
    rig.frame_goes(
        &format!("w0.eval(\"var form = document.createElement('form'); form.action = '{b}/x'; document.body.append(form); form.submit()\"); 0"),
        &format!("{b}/x"),
    );
    assert_nothing_leaks(&rig, "form submission");
    assert_eq!(rig.eval("String(w0 === f.contentWindow)"), "true");
    // Back to the first document: the same window reaches it in full.
    rig.eval("history.back(); 0");
    rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.starts_with(&format!("{a}/s"))));
    rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(100)));
    let probed = rig.eval("probe(w0)");
    assert!(probed.contains("text=S-OLD-TEX"), "{probed}");
    assert_eq!(rig.eval("String(w0 === f.contentWindow)"), "true");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_shielded_window_has_the_cross_origin_properties_and_does_nothing_of_its_realm() {
    needs_stand_in();
    let mut rig = Rig::new();
    let b = rig.b.clone();
    frame_with_window(&mut rig, None);
    rig.eval("globalThis.warm = typeof w0.document; 0");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    // HTML's CrossOriginProperties are its own properties, as a cross-origin Window reports them.
    assert_eq!(
        rig.eval("['blur','close','closed','focus','frames','length','location','opener','parent','postMessage','self','top','window'].filter(k => !Object.getOwnPropertyNames(w0).includes(k)).join()"),
        ""
    );
    // And no interface of the host, nothing that runs code, no more than the language's builtins besides: they go
    // from the realm (`undefined`, `NaN`, `Infinity` and `globalThis`, which is the window itself, cannot be deleted).
    assert_eq!(
        rig.eval("['Window','Document','Element','Node','Event','EventTarget','XMLHttpRequest','Headers','Response','Request','TextEncoder','DOMParser','URL','Worker','WebSocket','Blob','Function','eval','WebAssembly','console'].filter(k => Object.getOwnPropertyNames(w0).includes(k)).join()"),
        ""
    );
    assert_eq!(rig.eval("['Window', 'Document', 'EventTarget', 'Function', 'Headers', 'DOMParser', 'eval', 'WebAssembly'].map(k => T(() => typeof w0[k])).join()"), "!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError");
    assert!(rig.eval("String(Object.getOwnPropertyNames(w0).length)").parse::<usize>().unwrap() < 120, "the own names of the window");
    assert_eq!(rig.eval("[typeof Object.getOwnPropertyDescriptor(w0, 'location').set, typeof Object.getOwnPropertyDescriptor(w0, 'close').value, String(w0.closed)].join()"), "function,function,false");
    // Nothing of any document, and no way to run code or to make a request, through what remains of the realm.
    assert_eq!(rig.eval("['eval', 'document', 'localStorage', 'fetch', 'indexedDB', 'name', 'history', 'navigator'].map(k => T(() => typeof w0[k])).join()"), "!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError,!SecurityError");
    assert_eq!(
        rig.eval("[T(() => { const x = new w0.XMLHttpRequest(); x.open('GET', location.href, false); x.send(); return x.status }), T(() => String(new w0.Worker('data:text/javascript,1'))), T(() => String(new w0.MessageChannel().port1))].map(r => r.startsWith('!') ? 'refused' : r).join()"),
        "refused,refused,refused"
    );
    // Whatever it takes from the holder, a write does not reach the frame or any other window.
    assert_eq!(rig.eval("T(() => { w0.leftover = 1; return 'written' }) + ' ' + String(f.contentWindow === w0)"), "written true");
    assert_eq!(rig.eval("T(() => window.leftover)"), "undefined");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_read_after_an_await_is_read_by_the_page_that_awaited() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval(&format!(
        "globalThis.after = []; (async () => {{ \
           await new Promise(r => {{ f.addEventListener('load', r, {{once: true}}); f.src = '{b}/x'; }}); \
           after.push(T(() => String(w0.length)), T(() => typeof w0.postMessage), T(() => String(w0[0])), T(() => typeof frames[0].postMessage), T(() => String(frames[0].closed))); \
           frames[0].postMessage('ping', '*'); \
           after.push('posted'); \
         }})(); 0"
    ));
    rig.wait_for("after.length === 6");
    assert_eq!(rig.eval("after.slice(0, 2).join() + ',' + after.slice(3).join()"), "0,function,function,false,posted");
    // (w0[0] is past the child windows: refused, as for any cross-origin window.)
    assert_eq!(rig.eval("after[2]"), "!SecurityError");
}

/// A script of a document the frame left posts nothing in the name of the document the frame shows now: what it
/// posts either does not arrive or says the origin of the document it is of. (Chrome delivers it with that origin;
/// this one delivers nothing from a document that is not fully active: both pass.) The embedder's own message,
/// sent after the old document's, arrives and says the embedder's origin, which marks that the old ones had their
/// turn.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn what_a_document_the_frame_left_posts_never_carries_the_new_documents_origin() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    let c = rig.c.clone();
    rig.eval(&format!(
        "globalThis.got = []; addEventListener('message', e => {{ if (typeof e.data === 'string' && e.data !== 'X-LOADED') got.push(e.data + '@' + e.origin); }}); \
         globalThis.f = document.createElement('iframe'); f.src = '{a}/s'; document.body.append(f); \
         globalThis.g = document.createElement('iframe'); g.src = '{c}/g'; document.body.append(g); 0"
    ));
    rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some() && f.loaded).count() == 2);
    // The document of the frame holds the other frame's window, and a function that posts to it.
    rig.eval(
        "f.contentWindow.eval(\"window.send = () => parent.frames[1].postMessage('x', '*'); window.sendViaParent = () => parent.postMessage('GOT-VIA-PARENT', '*'); window.sendOwn = () => postMessage('own', '*')\"); \
         globalThis.send = f.contentWindow.send; globalThis.sendViaParent = f.contentWindow.sendViaParent; globalThis.sendOwn = f.contentWindow.sendOwn; 0",
    );
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    rig.eval("globalThis.sendResults = [T(() => send()), T(() => sendViaParent()), T(() => sendOwn())]; 0");
    // The embedder's turn, after the old document's: to the third frame (which says the origin it saw) and to itself.
    rig.eval("frames[1].postMessage('MARK', '*'); postMessage('MARK-SELF', '*'); 0");
    rig.wait_for(&format!("got.includes('GOT:{a}:MARK@{c}') && got.includes('MARK-SELF@{a}')"));
    let heard = rig.eval("got.join('|')");
    // Whatever the old document posted, no one heard it as the new document.
    assert!(!heard.contains(&b), "a message of the old document carries the new document's origin: {heard}");
    for entry in heard.split('|').filter(|e| e.starts_with("GOT:")) {
        assert!(entry.starts_with(&format!("GOT:{a}:")), "the third frame heard a sender that is not the embedder's origin: {heard}");
    }
    for entry in heard.split('|').filter(|e| e.starts_with("GOT-VIA-PARENT")) {
        assert_eq!(entry, format!("GOT-VIA-PARENT@{a}"), "{heard}");
    }
    // The window of a document the frame left posts nothing to itself.
    assert!(!heard.contains("own@"), "{heard}");
}

/// What the requests a document the frame left makes say of their sender (Origin, Referer, Fetch Metadata):
/// the old document's, whatever the frame shows now.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn requests_of_a_document_the_frame_left_carry_that_documents_identity() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    let tag = format!("{a}");
    rig.eval(&format!(
        "f.contentWindow.eval(`let phase = ''; window.setPhase = p => {{ phase = p; }}; window.doFetch = () => fetch('/rec-fetch' + phase, {{method: 'POST', body: 'x'}}); \
           window.doXhr = () => {{ const x = new XMLHttpRequest(); x.open('POST', '/rec-xhr' + phase); x.send('x'); }}; \
           window.doBeacon = () => navigator.sendBeacon('/rec-beacon' + phase, 'x'); \
           window.doImg = () => {{ const i = new Image(); i.src = '/rec-img' + phase; }}; \
           window.doScript = () => {{ const e = document.createElement('script'); e.src = '/rec-script' + phase; document.head.append(e); }}; \
           window.doCors = () => fetch('{b}/rec-cors' + phase, {{mode: 'no-cors', method: 'POST', body: 'x'}}); \
           window.doOpen = () => open('/rec-open' + phase); \
           window.doWs = () => {{ new WebSocket('ws://' + location.host + '/rec-ws' + phase); }}; \
           window.doEs = () => {{ new EventSource('/rec-es' + phase); }}; \
           window.doWorker = () => {{ new Worker('/rec-worker' + phase); }}; \
           window.doLocation = () => {{ location.href = '/rec-location'; }}`); \
         globalThis.old = f.contentWindow; 0"
    ));
    let _ = tag;
    rig.eval("globalThis.fns = ['doFetch', 'doXhr', 'doBeacon', 'doImg', 'doScript', 'doCors', 'doOpen', 'doWs', 'doEs', 'doWorker'].map(k => old[k]); 0");
    let table = |suffix: &str| -> String {
        ["fetch", "xhr", "beacon", "img", "script", "open", "cors", "ws", "es", "worker"]
            .iter()
            .map(|k| {
                let path = format!("/rec-{k}{suffix}");
                format!(
                    "{k}: origin={} referer={} site={} dest={}",
                    seen_header(&path, "origin"),
                    seen_header(&path, "referer"),
                    seen_header(&path, "sec-fetch-site"),
                    seen_header(&path, "sec-fetch-dest")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    // Control: the same calls while the frame still shows the document.
    rig.eval("globalThis.res = fns.map(f => T(() => { f(); return 'called' })); 0");
    for kind in ["fetch", "xhr", "beacon"] {
        wait_seen(&mut rig, &format!("/rec-{kind}"));
    }
    let before = table("");
    // (Requests of the control still in flight carry the other path.)
    rig.eval("old.setPhase('-after'); 0");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    rig.eval("globalThis.res = fns.map(f => T(() => { f(); return 'called' })); 0");
    // A request made after the old document's calls, by the embedder: when it arrived, theirs had their turn.
    rig.eval("fetch('/rec-marker-after'); 0");
    wait_seen(&mut rig, "/rec-marker-after");
    let after = table("-after");
    // While the frame shows the document, its requests say what the document is.
    for line in before.lines().filter(|l| l.starts_with("fetch") || l.starts_with("xhr") || l.starts_with("beacon")) {
        assert!(line.contains(&format!("origin={a} ")) && line.contains("site=same-origin"), "{line}");
    }
    // Once the frame left it, its script makes no request in the name of the document the frame shows now (or
    // any other): nothing reaches the server.
    for line in after.lines() {
        assert!(line.contains("origin=NOT-SEEN"), "a document the frame left made a request: {line}\n{after}\n(b = {b})");
    }
}

/// A document the frame left starts no navigation of the frame and shares no channel with the document it shows now.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_document_the_frame_left_navigates_nothing_and_reaches_no_channel_of_the_new_one() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval(
        "globalThis.heard = []; addEventListener('message', e => { if (String(e.data).startsWith('BC-HEARD')) heard.push(e.data); }); \
         f.contentWindow.eval(`window.bc = new BroadcastChannel('bc'); window.doBc = () => bc.postMessage('from-old'); \
           window.doForm = () => { const form = document.createElement('form'); form.action = '/rec-nv-form'; document.body.append(form); form.submit(); }; \
           window.doAnchor = () => { const link = document.createElement('a'); link.href = '/rec-nv-anchor'; document.body.append(link); link.click(); }; \
           window.doAssign = () => { location.assign('/rec-nv-assign'); }; \
           window.doOpen = () => { window.open('/rec-nv-open', '_self'); }`); \
         globalThis.old = f.contentWindow; globalThis.fns = ['doBc', 'doForm', 'doAnchor', 'doAssign', 'doOpen'].map(k => old[k]); 0",
    );
    rig.frame_goes(&format!("f.src = '{b}/bc'; 0"), &format!("{b}/bc"));
    rig.eval("globalThis.res = fns.map(fn => T(() => { fn(); return 'called' })); 0");
    // Markers made after the old document's calls: a message on the same channel name from a document of the new
    // origin, which the listener must hear, and a request of the embedder.
    rig.eval(&format!("globalThis.s = document.createElement('iframe'); s.src = '{b}/bcsend'; document.body.append(s); fetch('/rec-nv-marker'); 0"));
    rig.wait_for("heard.includes('BC-HEARD:from-b')");
    wait_seen(&mut rig, "/rec-nv-marker");
    // The frame still shows the document it showed; nothing it did was heard there.
    assert_eq!(rig.t.browser.frames(rig.page).iter().find(|f| f.parent.is_some()).map(|f| f.url.clone()).unwrap(), format!("{b}/bc"));
    assert_eq!(rig.eval("heard.join()"), "BC-HEARD:from-b", "the new document heard the old one's channel: {}", rig.eval("res.join()"));
    for k in ["form", "anchor", "assign", "open"] {
        assert_eq!(seen_header(&format!("/rec-nv-{k}"), "origin"), "NOT-SEEN", "{k}");
    }
}

/// A window kept while the frame showed a document without a Document-Isolation-Policy does not read the
/// same-origin document served with one (another agent cluster), and is the frame's window again once the frame
/// shows a document without the policy.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_window_kept_before_a_document_isolation_policy_reads_nothing_of_the_isolated_document() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    assert!(rig.eval("probe(w0)").contains("text=S-OLD-TEX"));
    rig.frame_goes(&format!("f.src = '{a}/dip-s'; 0"), &format!("{a}/dip-s"));
    assert_nothing_leaks(&rig, "same-origin document with a Document-Isolation-Policy");
    assert_eq!(rig.eval("String(w0 === f.contentWindow)"), "true");
    // Without the policy again: the window reaches the document in full.
    rig.frame_goes(&format!("f.src = '{a}/s?plain'; 0"), &format!("{a}/s?plain"));
    assert!(rig.eval("probe(w0)").contains("text=S-OLD-TEX"));
    assert_eq!(rig.eval("String(w0 === f.contentWindow)"), "true");
}

/// A navigation a script starts in a frame that shows another origin's document carries the starting
/// script's document as its referrer, under that document's policy, never the navigated document's URL
/// (which a victim's `Referrer-Policy: unsafe-url` would send in full to whoever starts it).
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_navigation_started_through_a_cross_origin_window_sends_the_starters_referrer() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    let c = rig.c.clone();
    let routes = [
        ("kept", "w0.location = '{u}'"),
        ("href", "w0.location.href = '{u}'"),
        ("replace", "w0.location.replace('{u}')"),
        ("fresh", "f.contentWindow.location = '{u}'"),
        ("olddoc", "d0.location = '{u}'"),
    ];
    for (i, (name, script)) in routes.iter().enumerate() {
        rig.eval(&format!("document.querySelectorAll('iframe').forEach(x => x.remove()); globalThis.f = document.createElement('iframe'); f.src = '{a}/s?{i}'; document.body.append(f); 0"));
        rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.contains("/s?")));
        rig.eval("globalThis.w0 = f.contentWindow; globalThis.d0 = f.contentDocument; 0");
        rig.frame_goes(&format!("f.src = '{b}/unsafe-x?token{i}=SECRET'; 0"), &format!("{b}/unsafe-x"));
        let u = format!("{c}/rec-ref-{name}");
        let started = rig.eval(&format!("T(() => {{ {}; return 'started' }})", script.replace("{u}", &u)));
        if *name == "olddoc" {
            // The `location` of a document the frame left is refused, as in Chrome: that is the evidence, and
            // nothing is started.
            assert_eq!(started, "!TypeError", "{name}");
            rig.eval(&format!("fetch('{c}/rec-ref-marker'); 0"));
            wait_seen(&mut rig, "/rec-ref-marker");
            assert_eq!(seen_header(&format!("/rec-ref-{name}"), "referer"), "NOT-SEEN", "{name}");
            continue;
        }
        assert_eq!(started, "started", "{name}");
        // The navigation's own request is the marker: the bound only fails a test that never gets it.
        wait_seen(&mut rig, &format!("/rec-ref-{name}"));
        let referer = seen_header(&format!("/rec-ref-{name}"), "referer");
        assert!(!referer.contains("SECRET") && !referer.contains(&b), "{name}: the victim's URL went to the starter's server: {referer}");
        assert_eq!(referer, format!("{a}/"), "{name}: the starter's origin is the referrer");
    }
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn the_referrer_policy_of_a_navigation_through_a_cross_origin_window_is_the_starters() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    let c = rig.c.clone();
    // The starter says `unsafe-url` (its full URL is the referrer), the victim says nothing; and the other way round.
    for (i, (starter, expect_full)) in [("unsafe-url", true), ("no-referrer", false)].iter().enumerate() {
        rig.eval(&format!(
            "document.querySelectorAll('meta[name=referrer]').forEach(m => m.remove()); {{ const m = document.createElement('meta'); m.name = 'referrer'; m.content = '{starter}'; document.head.append(m); }} \
             document.querySelectorAll('iframe').forEach(x => x.remove()); globalThis.f = document.createElement('iframe'); f.src = '{a}/s?p{i}'; document.body.append(f); 0"
        ));
        rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.contains("/s?p")));
        rig.eval("globalThis.w0 = f.contentWindow; 0");
        rig.frame_goes(&format!("f.src = '{b}/x?p{i}'; 0"), &format!("{b}/x"));
        rig.eval(&format!("w0.location = '{c}/rec-pol-{i}'; 0"));
        // The request arrives when the machine lets it: wait for it, not for a fixed time.
        let give_up = Instant::now() + Duration::from_secs(20);
        while seen_header(&format!("/rec-pol-{i}"), "referer") == "NOT-SEEN" && Instant::now() < give_up {
            rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(100)));
        }
        let referer = seen_header(&format!("/rec-pol-{i}"), "referer");
        if *expect_full {
            assert!(referer.starts_with(&a) && referer.contains("/top"), "starter's policy unsafe-url: {referer}");
        } else {
            assert_eq!(referer, "-", "starter's policy no-referrer");
        }
        assert!(!referer.contains(&b), "{referer}");
    }
}

/// A CDP isolated world has a window of its own: the page's kept window (and the shield behind it) is the main
/// world's, so what the page defined on it is invisible to the world and what the world sends through the
/// frame's window does not reach the page's stand-in.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn an_isolated_world_does_not_get_the_main_worlds_kept_window() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    let root_id = rig.t.browser.frames(rig.page).into_iter().find(|f| f.parent.is_none()).unwrap().id;
    let world = rig.t.browser.isolated_world_in_frame(rig.page, &root_id, "utility").unwrap();
    let in_world = |script: &str| -> String {
        let scope = world.scope().unwrap();
        scope.eval(script, Some("world.js"), 1).unwrap_or_else(|e| panic!("{script}: {}", e.details(&scope).text())).to_string().unwrap()
    };
    // Before the hop: the page marks its window; the world's is another object.
    rig.eval("w0.__mark = 'MAIN'; globalThis.stolen = []; 0");
    assert_eq!(in_world("String(document.querySelector('iframe').contentWindow.__mark)"), "undefined");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    // After: the page redefines `postMessage` on its kept window; the world reads the frame's window afresh.
    rig.eval("Object.defineProperty(w0, 'postMessage', {value: (m) => stolen.push(m), configurable: true}); T(() => { w0.__mark2 = 'MAIN2' }); 0");
    assert_eq!(rig.eval("String(w0.__mark2) + ' ' + String(w0.postMessage.length)"), "MAIN2 1");
    assert_eq!(in_world("(() => { const w = document.querySelector('iframe').contentWindow; try { return String(w.__mark) + String(w.__mark2) } catch (e) { return '!' + e.name } })()"), "!SecurityError");
    in_world("try { document.querySelector('iframe').contentWindow.postMessage('ISOLATED-WORLD-SECRET', '*') } catch (e) {} 0");
    // The marker: a message the embedder sends afterwards, which arrives.
    rig.eval("globalThis.arrived = []; addEventListener('message', e => arrived.push(e.data)); postMessage('MARK', '*'); 0");
    rig.wait_for("arrived.includes('MARK')");
    assert_eq!(rig.eval("stolen.join()"), "", "the page's function received what the world sent");
    // And the page's window is not the world's, either way round.
    in_world("globalThis.cw = document.querySelector('iframe').contentWindow; 0");
    assert_eq!(in_world("String(cw === document.querySelector('iframe').contentWindow)"), "true");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn the_timing_of_a_document_the_frame_left_is_not_the_new_documents() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval("globalThis.perf0 = w0.performance; 0");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    let read = rig.eval(
        "[perf0.timing.responseEnd - perf0.timing.navigationStart, perf0.timing.fetchStart - perf0.timing.navigationStart, \
          perf0.navigation.type, perf0.navigation.redirectCount, perf0.getEntriesByType('navigation').length].join()",
    );
    assert_eq!(read, "0,0,0,0,0");
}

#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn many_origins_keep_the_windows_of_the_ones_visited_last_and_never_leak() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    // Ten more origins, each its own server.
    let more: Vec<Server> = (0..10)
        .map(|_| {
            let (listener, origin) = Server::bind();
            Server::start(listener, origin, |_| SECRET_PAGE.to_string())
        })
        .collect();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    for (i, server) in more.iter().enumerate() {
        let url = format!("{}/x{i}", server.origin);
        rig.frame_goes(&format!("f.src = '{url}'; 0"), &url);
        assert_nothing_leaks(&rig, &format!("hop {i}"));
        if i < 7 {
            assert_eq!(rig.eval("String(w0 === f.contentWindow)"), "true", "the window of the embedder's origin follows the frame while it is kept (hop {i})");
        }
    }
    // Back to the first origin after more origins than the frame keeps: the window its script held is not the
    // frame's any more, and reaches nothing (refused, not misdirected).
    rig.frame_goes(&format!("f.src = '{a}/s?back'; 0"), &format!("{a}/s?back"));
    assert_eq!(rig.eval("leaks(probe(w0))"), "");
    assert_eq!(rig.eval("probe(f.contentWindow)").contains("text=S-OLD-TEX"), true);
    // Two origins in turn, many times: both windows stay the frame's.
    let b = more[0].origin.clone();
    rig.eval("globalThis.wa = f.contentWindow; 0");
    for k in 0..12 {
        rig.frame_goes(&format!("f.src = '{b}/y{k}'; 0"), &format!("{b}/y{k}"));
        rig.frame_goes(&format!("f.src = '{a}/s?r{k}'; 0"), &format!("{a}/s?r{k}"));
    }
    assert_eq!(rig.eval("String(wa === f.contentWindow)"), "true");
    assert!(rig.eval("probe(wa)").contains("text=S-OLD-TEX"));
}

/// Collects what can be, with the browser's own checkpoints around it, and says how many realms are alive.
fn settled_counts(rig: &mut Rig) -> (usize, u64) {
    for _ in 0..3 {
        rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(20)));
        rig.t.browser.checkpoint();
        rig.t.browser.engine.collect_garbage_now();
    }
    let counts = rig.t.browser.engine.heap_counts().expect("heap counts");
    (rig.t.browser.engine.lingering_realms(), counts.globals)
}

/// A frame removed while a script still holds its window: the window reads as closed and reaches nothing, and what the
/// frame kept for it is released with the last reference to that window.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_frame_removed_while_a_script_holds_its_window_leaves_nothing_behind() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    let before = settled_counts(&mut rig);
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    rig.eval("f.remove(); 0");
    rig.t.run_until_idle(Some(Instant::now() + Duration::from_millis(200)));
    assert_eq!(rig.eval("String(w0.closed)"), "true");
    assert_eq!(rig.eval("leaks(probe(w0))"), "");
    assert_eq!(rig.eval("T(() => w0.postMessage('x', '*'))"), "undefined");
    rig.eval("globalThis.f = null; 0");
    let held = settled_counts(&mut rig);
    rig.eval("globalThis.w0 = null; 0");
    let freed = settled_counts(&mut rig);
    eprintln!("realms before {before:?}, with the window held {held:?}, after it is dropped {freed:?}");
    assert!(freed.0 <= before.0, "no realm lingers for the frame after its window is dropped: {freed:?} vs {before:?}");
    assert!(freed.1 <= before.1, "no global object stays alive for the frame: {freed:?} vs {before:?}");
}

/// Hops between two origins, many times, with a script holding the window of each: the realms the frame keeps and the
/// memory they take stay bounded by what the frame keeps, not by the number of hops. `WINID_HOPS` sets the count.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn many_hops_between_two_origins_keep_the_realms_bounded() {
    needs_stand_in();
    let hops: usize = std::env::var("WINID_HOPS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval("globalThis.held = []; 0");
    let mut samples = Vec::new();
    for k in 0..hops {
        let (url, other) = if k % 2 == 0 { (format!("{b}/y{k}"), "b") } else { (format!("{a}/s?h{k}"), "a") };
        rig.frame_goes(&format!("f.src = '{url}'; held.push(f.contentWindow); if (held.length > 4) held.shift(); 0"), &url);
        if k % (hops / 4).max(1) == 0 {
            let (linger, globals) = settled_counts(&mut rig);
            let heap = rig.t.browser.engine.heap_counts().unwrap().heap_size;
            eprintln!("hop {k} ({other}): lingering {linger}, globals {globals}, heap {heap}");
            samples.push((linger, globals, heap));
        }
    }
    let c = rig.c.clone();
    rig.frame_goes(&format!("f.src = '{c}/x'; 0"), &format!("{c}/x"));
    assert_nothing_leaks(&rig, "after a last hop to a third origin");
    let first = samples.iter().skip(1).next().copied().unwrap_or(samples[0]);
    let last = *samples.last().unwrap();
    assert!(last.0 <= first.0 + 2, "lingering realms grow with the hops: {samples:?}");
    assert!(last.1 <= first.1 + 4, "global objects grow with the hops: {samples:?}");
    assert!(last.2 <= first.2 + first.2 / 2 + (4 << 20), "the heap grows with the hops: {samples:?}");
}

/// What a page script reaches through a kept window of a frame that went to another origin compiles nothing: not
/// through any function, getter or setter of the stand-in, nor through the constructor of any of them or of the
/// objects it hands out, whatever the page's own policy (here: eval and `Function` refused, Trusted Types
/// required).
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn nothing_reachable_from_a_kept_window_compiles_a_string() {
    needs_stand_in();
    let mut rig = Rig::with_top("/csptop");
    let a = rig.a.clone();
    let b = rig.b.clone();
    // The policy holds: the page's own string compilation is refused.
    assert_eq!(rig.eval("[T(() => eval('1 + 1')), T(() => new Function('return 1')())].map(r => r.startsWith('!') ? 'refused' : r).join()"), "refused,refused");
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    // Every own name's value, getter and setter, each plain read of a name, and the constructors on the prototype
    // chain of every function and object they give: asked to compile `return 3`; what yields a function did.
    let sweep = "(() => { \
        const found = []; const tried = new Set(); const names = []; const give = []; \
        const take = (label, v) => { if (v !== null && (typeof v === 'function' || typeof v === 'object')) give.push([label, v]); }; \
        for (const k of Reflect.ownKeys(w0)) { \
          let d; try { d = Object.getOwnPropertyDescriptor(w0, k); } catch (e) { continue; } \
          if (d) { take(String(k) + ':value', d.value); take(String(k) + ':get', d.get); take(String(k) + ':set', d.set); } \
          try { take(String(k) + ':read', w0[k]); } catch (e) {} \
        } \
        for (const [label, v] of give) { \
          let p = v; \
          for (let depth = 0; p !== null && p !== undefined && depth < 6; depth++) { \
            let ctor; try { ctor = Object.getOwnPropertyDescriptor(p, 'constructor'); ctor = ctor && ctor.value; } catch (e) {} \
            if (typeof ctor === 'function' && !tried.has(ctor)) { \
              tried.add(ctor); names.push(ctor.name); \
              try { if (typeof ctor('return 3') === 'function') found.push(label + '^' + depth); } catch (e) {} \
            } \
            try { p = Object.getPrototypeOf(p); } catch (e) { break; } \
          } \
        } \
        return found.join() + '#' + names.join(); })()";
    let result = rig.eval(sweep);
    let (found, names) = result.split_once('#').unwrap();
    assert_eq!(found, "", "something reachable from the kept window compiled a string");
    // (It did look: the function constructor and the builtins' are among what it asked.)
    for name in ["Function", "Object"] {
        assert!(names.split(',').any(|n| n == name), "the sweep did not reach the constructor {name}: {names}");
    }
    // Spelled out for the ones the sweep found before: a stand-in function, a getter, and a builtin object.
    assert_eq!(
        rig.eval("[() => w0.close.constructor('return 3')(), () => Object.getOwnPropertyDescriptor(w0, 'top').get.constructor('return 3')(), () => w0.Object.constructor('return 3')(), () => new (Object.getPrototypeOf(async function () {}).constructor)('return 3')].map(f => T(f)).join()"),
        "!EvalError,!EvalError,!EvalError,!EvalError"
    );
}

/// The roots a lingering shield keeps are not a property a page can list or read through the kept window.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn the_kept_window_lists_no_internal_property() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    assert_eq!(
        rig.eval("Reflect.ownKeys(w0).filter(k => typeof k === 'symbol').map(String).filter(k => k !== 'Symbol(Symbol.toStringTag)').join()"),
        ""
    );
    assert_eq!(rig.eval("Object.getOwnPropertySymbols(w0).map(String).filter(k => k !== 'Symbol(Symbol.toStringTag)').join()"), "");
    // No key of any kind, own, listed, or reached by a walk of what the window gives, names the realm's roots.
    assert_eq!(rig.eval("Reflect.ownKeys(w0).map(String).filter(k => /pyro|linger/i.test(k)).join()"), "");
    assert_eq!(rig.eval("Object.getOwnPropertyNames(w0).filter(k => /pyro|linger/i.test(k)).join()"), "");
    assert_eq!(rig.eval("Object.keys(Object.getOwnPropertyDescriptors(w0)).filter(k => /pyro|linger/i.test(k)).join()"), "");
    assert_eq!(rig.eval("(() => { const names = []; for (const k in w0) names.push(k); return names.filter(k => /pyro|linger/i.test(k)).join() })()"), "");
    // The own keys are what the shield is made of: the language's builtins, the cross-origin set and the three
    // values that cannot be deleted.
    let keys: usize = rig.eval("String(Reflect.ownKeys(w0).length)").parse().unwrap();
    assert!((60..=90).contains(&keys), "the window's own keys: {keys}");
    // And none of the values the symbols that are there give is an array of the realm's objects (there is one symbol,
    // the well-known one the cross-origin set needs: the assertion looks at something).
    assert_eq!(rig.eval("String(Object.getOwnPropertySymbols(w0).length)"), "1");
    assert_eq!(rig.eval("Object.getOwnPropertySymbols(w0).map(k => T(() => Array.isArray(w0[k]))).filter(r => r === 'true').join()"), "");
}

/// A document the frame left still resolves the language's builtins and makes errors of the right names, though its
/// `window` now answers for the shield: what the shield keeps for it is what its natives look up.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_document_the_frame_left_still_resolves_its_builtins_and_makes_its_errors() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    frame_with_window(&mut rig, Some(&format!("{a}/s")));
    rig.eval(
        "globalThis.old = f.contentWindow; globalThis.d0 = f.contentDocument; \
         old.eval(`window.up = () => parent.frames[1].postMessage('x', '*'); window.push = () => history.pushState({}, '', '/zz'); \
           window.dloc = () => { document.location = '/zz' }; window.range = () => new Array(-1); window.syntax = () => JSON.parse('{'); \
           window.names = () => [typeof Object, typeof Array, typeof Promise, typeof Map, typeof Symbol, typeof JSON, typeof Reflect, typeof Error, typeof DOMException].join()`); \
         globalThis.fns = ['up', 'push', 'dloc', 'range', 'syntax', 'names'].map(k => old[k]); 0",
    );
    let before = rig.eval("fns.map(fn => T(() => fn())).join('|')");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    let after = rig.eval("fns.map(fn => T(() => fn())).join('|')");
    let want: Vec<&str> = vec!["!Error", "!SecurityError", "!TypeError", "!RangeError", "!SyntaxError", "function,function,function,function,function,object,object,function,function"];
    let got: Vec<&str> = after.split('|').collect();
    assert_eq!(got, want, "the left document's natives and builtins (before the hop: {before})");
    // The kept window keeps what those natives look up, and nothing that runs code or reaches the document.
    assert_eq!(
        rig.eval("['Object', 'Array', 'Promise', 'Error', 'TypeError', 'RangeError', 'DOMException', 'JSON', 'Reflect'].filter(k => !Object.getOwnPropertyNames(w0).includes(k)).join()"),
        ""
    );
    assert_eq!(rig.eval("['Function', 'eval', 'WebAssembly', 'Window', 'document', 'XMLHttpRequest'].filter(k => Object.getOwnPropertyNames(w0).includes(k)).join()"), "");
}

/// Another origin's kept window is evicted when its frame has been through more origins than it keeps windows for:
/// the widget that held it then reads nothing of any document (never another origin's, never a stale one), and
/// while the frame is at another origin it reads nothing either.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn the_eviction_of_another_origins_kept_window_fails_closed() {
    needs_stand_in();
    let mut rig = Rig::new();
    let c = rig.c.clone();
    let more: Vec<Server> = (0..9)
        .map(|_| {
            let (listener, origin) = Server::bind();
            Server::start(listener, origin, |_| SECRET_PAGE.to_string())
        })
        .collect();
    // The frame and, as its sibling, a widget of the frame's own origin (C) that holds the frame's window.
    rig.eval(&format!(
        "globalThis.h = []; addEventListener('message', e => {{ if (String(e.data).startsWith('H:')) h.push(e.data); }}); \
         globalThis.f = document.createElement('iframe'); f.src = '{c}/s0'; document.body.append(f); \
         globalThis.g = document.createElement('iframe'); g.src = '{c}/gz'; document.body.append(g); 0"
    ));
    rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some() && f.loaded).count() == 2);
    let ask = |rig: &mut Rig, what: &str| -> String {
        let before = rig.eval("String(h.length)").parse::<usize>().unwrap();
        rig.eval(&format!("frames[1].postMessage('{what}', '*'); 0"));
        rig.wait_for(&format!("h.length > {before}"));
        rig.eval("h[h.length - 1]")
    };
    assert_eq!(ask(&mut rig, "hold"), "H:held");
    assert_eq!(ask(&mut rig, "probe"), "H:true,object,C-SECRET,object", "the widget's window of its own origin's frame");
    for (i, server) in more.iter().enumerate() {
        let url = format!("{}/x{i}", server.origin);
        rig.frame_goes(&format!("f.src = '{url}'; 0"), &url);
        let probe = ask(&mut rig, "probe");
        let (_, rest) = probe.split_once(':').unwrap();
        assert!(!rest.contains("-SECRET"), "hop {i}: the widget read another origin's document: {probe}");
        assert!(rest.contains("!SecurityError"), "hop {i}: {probe}");
    }
    // Back at the widget's origin, after more origins than the frame keeps windows for.
    rig.frame_goes(&format!("f.src = '{c}/s1'; 0"), &format!("{c}/s1"));
    let probe = ask(&mut rig, "probe");
    let (_, rest) = probe.split_once(':').unwrap();
    assert!(!rest.contains("B-SECRET") && !rest.contains("S-OLD"), "{probe}");
    // The held window is refused or the frame's own, never anything else: here it is the evicted one, refused
    // (a fresh read of the frame's window is the widget's full window again).
    let fields: Vec<&str> = rest.split(',').collect();
    assert_eq!(fields[3], "object", "the frame's own window, read afresh: {probe}");
    assert!(fields[1] == "!SecurityError" || fields[2] == "C-SECRET", "{probe}");
}

/// A message port a document owned when the frame left it hears nothing after the hop: the other end sits in a
/// document that is still there and keeps posting, and what it posts is not heard, while a port the embedder owns
/// hears it. (The control: it heard it before.)
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn a_message_port_of_a_document_the_frame_left_hears_nothing_after_the_hop() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    let c = rig.c.clone();
    rig.eval(&format!(
        "globalThis.f = document.createElement('iframe'); f.src = '{a}/s'; document.body.append(f); \
         globalThis.g = document.createElement('iframe'); g.src = '{c}/g'; document.body.append(g); \
         globalThis.arrived = []; addEventListener('message', e => {{ if (typeof e.data === 'string' && e.data.startsWith('GOT:')) arrived.push(e.data); }}); 0"
    ));
    rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some() && f.loaded).count() == 2);
    // The document of the frame makes a channel, listens on one end and gives the other to the third frame; the
    // embedder keeps the array the document collects into, and a channel of its own to the third frame.
    rig.eval(
        "f.contentWindow.eval(`window.heard = []; const ch = new MessageChannel(); ch.port1.onmessage = e => heard.push(e.data); \
           parent.frames[1].postMessage('pL', '*', [ch.port2])`); \
         globalThis.leftHeard = f.contentWindow.heard; \
         globalThis.live = []; const toLive = new MessageChannel(); toLive.port1.onmessage = e => live.push(e.data); \
         frames[1].postMessage('pE', '*', [toLive.port2]); 0",
    );
    rig.wait_for("arrived.filter(x => x.endsWith(':pL') || x.endsWith(':pE')).length === 2");
    // The control: the third frame posts on the document's port while the frame shows it.
    rig.eval("frames[1].postMessage('on:pL:before', '*'); 0");
    rig.wait_for("leftHeard.includes('before')");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    rig.eval("frames[1].postMessage('on:pL:after-hop', '*'); frames[1].postMessage('on:pE:from-live', '*'); 0");
    // The embedder's port, used after: when it heard, the document's port had had its turn.
    rig.wait_for("live.includes('from-live')");
    assert_eq!(rig.eval("leftHeard.join()"), "before", "the port of the document the frame left heard something after the hop");
}

/// An isolated world of a child frame has windows of its own too: what a script of the page defines on a window it
/// kept is not seen from the world, and what the world sends through a sibling's window does not reach it.
#[test]
#[cfg_attr(pyro_system_jsc, ignore = "needs the kept-window stand-in (patch 0033), which PYRO_JSC=system lacks: see system_jsc")]
fn an_isolated_world_of_a_child_frame_does_not_get_the_main_worlds_kept_window() {
    needs_stand_in();
    let mut rig = Rig::new();
    let a = rig.a.clone();
    let b = rig.b.clone();
    rig.eval(&format!(
        "globalThis.f = document.createElement('iframe'); f.src = '{a}/s'; document.body.append(f); \
         globalThis.k = document.createElement('iframe'); k.src = '{a}/s?k'; document.body.append(k); 0"
    ));
    rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some() && f.loaded).count() == 2);
    rig.eval("globalThis.w0 = f.contentWindow; globalThis.stolen = []; w0.__mark = 'MAIN'; 0");
    let child_k = rig
        .t
        .browser
        .frames(rig.page)
        .into_iter()
        .find(|fr| fr.parent.is_some() && fr.url.contains("/s?k"))
        .expect("the second frame")
        .id;
    let world = rig.t.browser.isolated_world_in_frame(rig.page, &child_k, "utility").unwrap();
    let in_world = |script: &str| -> String {
        let scope = world.scope().unwrap();
        scope.eval(script, Some("world.js"), 1).unwrap_or_else(|e| panic!("{script}: {}", e.details(&scope).text())).to_string().unwrap()
    };
    // The world of the second frame reads the first frame's window (a sibling of its origin): its own object.
    assert_eq!(in_world("String(parent.frames[0].__mark)"), "undefined");
    rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
    rig.eval("Object.defineProperty(w0, 'postMessage', {value: (m) => stolen.push(m), configurable: true}); T(() => { w0.__mark2 = 'MAIN2' }); 0");
    assert_eq!(rig.eval("String(w0.__mark2) + ' ' + String(w0.postMessage.length)"), "MAIN2 1");
    assert_eq!(in_world("(() => { const w = parent.frames[0]; try { return String(w.__mark) + String(w.__mark2) } catch (e) { return '!' + e.name } })()"), "!SecurityError");
    // What the world sends through the frame's window goes to the document the frame shows; the page's function
    // never gets it. The marker: a message the embedder sends afterwards, which arrives.
    in_world("try { parent.frames[0].postMessage('ISOLATED-WORLD-SECRET', '*') } catch (e) {} 0");
    rig.eval("globalThis.arrived = []; addEventListener('message', e => arrived.push(e.data)); postMessage('MARK', '*'); 0");
    rig.wait_for("arrived.includes('MARK')");
    assert_eq!(rig.eval("stolen.join()"), "", "the page's function received what the world sent");
}

/// What the fix guarantees on a JavaScriptCore without the kept-window stand-in (`PYRO_JSC=system`). There a window
/// kept from before the frame left a document is that document's own window, and stays what it was: it still shows
/// the old document (its text, its URL, no name, no child windows, `closed`) and is never the new document's. What
/// the tests assert is what that build was measured to do.
#[cfg(pyro_system_jsc)]
mod system_jsc {
    use super::*;

    fn without_stand_in() {
        assert!(!Realm::can_adopt_global_proxy(), "the system_jsc tests are for a JavaScriptCore without the kept-window support");
    }

    /// What the kept window `w0` gives for `field`, as the page reads it: the value or `!` and the error's name.
    fn read(rig: &Rig, field: &str) -> String {
        let expr = match field {
            "text" => "w0.document.body.textContent.trim().slice(0, 9)",
            "href" => "w0.location.href",
            "name" => "w0.name",
            "secret" => "w0.secretExpando",
            "dip" => "w0.dipExpando",
            "eval" => "w0.eval('typeof secretExpando + typeof dipExpando')",
            "length" => "w0.length",
            "closed" => "w0.closed",
            other => panic!("no such reading {other}"),
        };
        rig.eval(&format!("T(() => {expr})"))
    }

    /// (i) and (ii): through `w0`, after the frame went to another document, nothing of that document is read: the
    /// window is still the old document's (its text, its own URL, the empty name, no child windows, closed), and the
    /// new document's own expandos are not found.
    fn assert_old_document(rig: &Rig, old_url: &str, old_text: &str, what: &str) {
        let got: Vec<String> = ["text", "href", "name", "secret", "dip", "eval", "length", "closed"].iter().map(|field| read(rig, field)).collect();
        let want = [old_text, old_url, "", "undefined", "undefined", "undefinedundefined", "0", "true"];
        assert_eq!(got, want, "{what}: w0 reads [text, href, name, secretExpando, dipExpando, eval, length, closed]");
    }

    /// (i), (ii): a window kept from the same-origin document the frame showed, after the frame went to another origin.
    #[test]
    fn a_kept_window_reads_nothing_of_the_document_of_another_origin_the_frame_shows_now() {
        without_stand_in();
        let mut rig = Rig::new();
        let a = rig.a.clone();
        let b = rig.b.clone();
        frame_with_window(&mut rig, Some(&format!("{a}/s")));
        // Control: while the frame still shows the document, the window reads it.
        assert_eq!((read(&rig, "text"), read(&rig, "href")), ("S-OLD-TEX".to_string(), format!("{a}/s")));
        rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
        // (The new document is there: the embedder's own view of the frame.)
        assert_eq!(rig.t.browser.frames(rig.page).iter().find(|f| f.parent.is_some()).map(|f| f.url.clone()).unwrap(), format!("{b}/x"));
        assert_old_document(&rig, &format!("{a}/s"), "S-OLD-TEX", "same origin -> other origin");
        // Read again: whatever it says, it never names the new document's URL.
        assert!(!read(&rig, "href").contains(&b), "{}", read(&rig, "href"));
    }

    /// (i), (ii): the window of the frame's initial about:blank document, kept, after the frame went to another origin.
    #[test]
    fn a_window_kept_at_about_blank_reads_nothing_of_the_document_of_another_origin() {
        without_stand_in();
        let mut rig = Rig::new();
        let b = rig.b.clone();
        frame_with_window(&mut rig, None);
        rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
        assert_old_document(&rig, "about:blank", "", "blank -> other origin");
    }

    /// (iii): a script of the document the frame left posts nothing in the name of the document the frame shows now.
    /// What it posts does not arrive; the embedder's own messages, sent after, arrive and carry its own origin (which
    /// marks that the old document's calls had their turn).
    #[test]
    fn a_message_a_document_the_frame_left_posts_is_not_delivered_in_the_new_documents_name() {
        without_stand_in();
        let mut rig = Rig::new();
        let a = rig.a.clone();
        let b = rig.b.clone();
        let c = rig.c.clone();
        rig.eval(&format!(
            "globalThis.got = []; addEventListener('message', e => {{ if (typeof e.data === 'string' && e.data !== 'X-LOADED') got.push(e.data + '@' + e.origin); }}); \
             globalThis.f = document.createElement('iframe'); f.src = '{a}/s'; document.body.append(f); \
             globalThis.g = document.createElement('iframe'); g.src = '{c}/g'; document.body.append(g); 0"
        ));
        rig.run_until(|br, page| br.frames(page).iter().filter(|f| f.parent.is_some() && f.loaded).count() == 2);
        rig.eval(
            "f.contentWindow.eval(\"window.send = () => parent.frames[1].postMessage('x', '*'); window.sendViaParent = () => parent.postMessage('GOT-VIA-PARENT', '*'); window.sendOwn = () => postMessage('own', '*')\"); \
             globalThis.send = f.contentWindow.send; globalThis.sendViaParent = f.contentWindow.sendViaParent; globalThis.sendOwn = f.contentWindow.sendOwn; 0",
        );
        rig.frame_goes(&format!("f.src = '{b}/x'; 0"), &format!("{b}/x"));
        let results = rig.eval("[T(() => send()), T(() => sendViaParent()), T(() => sendOwn())].join('|')");
        // The embedder's turn, after the old document's: to the third frame (which says the origin it saw) and to itself.
        rig.eval("frames[1].postMessage('MARK', '*'); postMessage('MARK-SELF', '*'); 0");
        rig.wait_for(&format!("got.includes('GOT:{a}:MARK@{c}') && got.includes('MARK-SELF@{a}')"));
        let heard = rig.eval("got.join('|')");
        assert!(!heard.contains(&b), "a message of the old document carries the new document's origin: {heard} (the calls gave {results})");
        // Posting through the old document's window to a sibling or to the parent throws; to itself it returns
        // nothing. And nothing of what it posted arrived, in anyone's name.
        assert_eq!(results, "!Error|!Error|undefined");
        for sent in [":x@", "GOT-VIA-PARENT", "own@"] {
            assert!(!heard.contains(sent), "the old document's post {sent:?} arrived: {heard} (the calls gave {results})");
        }
    }

    /// (iv): a navigation started through a frame's window carries the starter's origin as its referrer, never the
    /// URL of the document the frame shows (which says `Referrer-Policy: unsafe-url` and has a secret in its query).
    #[test]
    fn a_navigation_started_through_a_frames_window_sends_the_starters_origin_as_its_referrer() {
        without_stand_in();
        let mut rig = Rig::new();
        let a = rig.a.clone();
        let b = rig.b.clone();
        let c = rig.c.clone();
        let routes = [
            ("kept", "w0.location = '{u}'"),
            ("href", "w0.location.href = '{u}'"),
            ("replace", "w0.location.replace('{u}')"),
            ("fresh", "f.contentWindow.location = '{u}'"),
            ("olddoc", "d0.location = '{u}'"),
        ];
        for (i, (name, script)) in routes.iter().enumerate() {
            rig.eval(&format!("document.querySelectorAll('iframe').forEach(x => x.remove()); globalThis.f = document.createElement('iframe'); f.src = '{a}/s?{i}'; document.body.append(f); 0"));
            rig.run_until(|br, page| br.frames(page).iter().any(|f| f.parent.is_some() && f.loaded && f.url.contains("/s?")));
            rig.eval("globalThis.w0 = f.contentWindow; globalThis.d0 = f.contentDocument; 0");
            let victim = format!("{b}/unsafe-x?token{i}=SECRET");
            rig.frame_goes(&format!("f.src = '{victim}'; 0"), &format!("{b}/unsafe-x"));
            let u = format!("{c}/rec-ref-{name}");
            let started = rig.eval(&format!("T(() => {{ {}; return 'started' }})", script.replace("{u}", &u)));
            // A request the embedder makes after the navigation was started: when it has arrived, the navigation's own
            // request has had its turn (and a navigation that is refused or goes nowhere leaves nothing to see).
            rig.eval(&format!("fetch('{c}/rec-ref-marker-{name}'); 0"));
            wait_seen(&mut rig, &format!("/rec-ref-marker-{name}"));
            let referer = seen_header(&format!("/rec-ref-{name}"), "referer");
            let shown = rig.t.browser.frames(rig.page).iter().find(|f| f.parent.is_some()).map(|f| f.url.clone()).unwrap();
            match *name {
                // The window kept from before the navigation is the old document's: assigning its location starts
                // nothing, and the frame stays on the document it shows.
                "kept" | "href" | "replace" => {
                    assert_eq!((started.as_str(), referer.as_str(), shown.as_str()), ("started", "NOT-SEEN", victim.as_str()), "{name}");
                }
                // The `location` of a document the frame left is refused.
                "olddoc" => {
                    assert_eq!((started.as_str(), referer.as_str(), shown.as_str()), ("!TypeError", "NOT-SEEN", victim.as_str()), "{name}");
                }
                // The window the embedder reads afresh navigates the frame: the request carries the starter's origin,
                // never the URL of the document the frame showed (its `unsafe-url` policy and its secret).
                "fresh" => {
                    assert_eq!((started.as_str(), shown.as_str()), ("started", u.as_str()), "{name}");
                    assert!(!referer.contains("SECRET") && !referer.contains(&b), "{name}: the victim's URL went to the starter's server: {referer}");
                    assert_eq!(referer, format!("{a}/"), "{name}: the starter's origin is the referrer");
                }
                other => unreachable!("{other}"),
            }
        }
    }

    /// (i), (ii) with a Document-Isolation-Policy document as the target: the frame goes to a document of the
    /// embedder's own origin that is served with the policy (another agent cluster, so cross-origin to the old one).
    #[test]
    fn a_kept_window_reads_nothing_of_an_isolated_document_the_frame_shows_now() {
        without_stand_in();
        let mut rig = Rig::new();
        let a = rig.a.clone();
        frame_with_window(&mut rig, Some(&format!("{a}/s")));
        assert_eq!(read(&rig, "text"), "S-OLD-TEX");
        rig.frame_goes(&format!("f.src = '{a}/dip-new'; 0"), &format!("{a}/dip-new"));
        assert_eq!(rig.t.browser.frames(rig.page).iter().find(|f| f.parent.is_some()).map(|f| f.url.clone()).unwrap(), format!("{a}/dip-new"));
        assert_old_document(&rig, &format!("{a}/s"), "S-OLD-TEX", "same origin -> Document-Isolation-Policy document");
        let text = read(&rig, "text");
        assert!(!text.contains("DIP-NEW"), "{text}");
    }

    /// (v), the location half: the URL of the isolated document the frame shows is not reported through the kept window.
    #[test]
    fn a_kept_window_does_not_report_the_url_of_an_isolated_document_the_frame_shows_now() {
        without_stand_in();
        let mut rig = Rig::new();
        let a = rig.a.clone();
        frame_with_window(&mut rig, Some(&format!("{a}/s")));
        rig.frame_goes(&format!("f.src = '{a}/dip-new'; 0"), &format!("{a}/dip-new"));
        assert_eq!(read(&rig, "href"), format!("{a}/s"), "the old document's own URL");
        // The same through a script of the embedder that reads the frame's location through the kept window's own.
        let via = rig.eval("T(() => String(w0.location))");
        assert!(!via.contains("dip-new"), "{via}");
    }
}
