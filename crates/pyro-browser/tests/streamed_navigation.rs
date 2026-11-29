//! A navigation commits at its response head and its document parses the body as it arrives
//! (Chrome does): a script of the first bytes runs while the rest is on the wire, `load` waits for
//! the end of the body, Navigation Timing's `responseEnd` is 0 until then, and every judgement of
//! the response (framing policies) runs on the head before a byte of the body reaches a parser.
use pyro_browser::{BrowserThread, NavigateOpts, PageId};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What the server did, in order: `"GET /path"` for a request, `"cut /path"` when a write to a
/// client that had gone away failed.
type Log = Arc<Mutex<Vec<String>>>;

/// A release the test gives the responses that wait for it (one count per call).
#[derive(Default)]
struct Gate {
    released: Mutex<u32>,
    changed: Condvar,
}

impl Gate {
    fn release(&self) {
        *self.released.lock().unwrap() += 1;
        self.changed.notify_all();
    }

    /// Waits for the release number `n` (a response gives up after ten seconds).
    fn wait(&self, n: u32) {
        let mut released = self.released.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while *released < n {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            released = self.changed.wait_timeout(released, left).unwrap().0;
        }
    }
}

struct Server {
    origin: String,
    log: Log,
    gate: Arc<Gate>,
    thread: Option<JoinHandle<()>>,
}

fn chunk(stream: &mut TcpStream, text: &str) -> std::io::Result<()> {
    // (An empty chunk would end the body.)
    if text.is_empty() {
        return Ok(());
    }
    write!(stream, "{:x}\r\n{text}\r\n", text.len())?;
    stream.flush()
}

fn chunk_bytes(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    write!(stream, "{:x}\r\n", bytes.len())?;
    stream.write_all(bytes)?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

/// The head of a chunked response.
fn head(stream: &mut TcpStream, status: &str, headers: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n{headers}\r\n"
    )?;
    stream.flush()
}

const MARKER: &str = "<script>top.leaked = (top.leaked || 0) + 1</script><p id=marker>parsed</p>";

fn respond(mut stream: TcpStream, path: String, gate: Arc<Gate>, log: Log) {
    let (route, query) = path.split_once('?').unwrap_or((path.as_str(), ""));
    let write = |log: &Log, result: std::io::Result<()>| {
        if result.is_err() {
            log.lock().unwrap().push(format!("cut {route}"));
        }
    };
    match route {
        // The body in two pieces: the second waits for the release.
        "/slow" => {
            let _ = head(&mut stream, "200 OK", "");
            let _ = chunk(
                &mut stream,
                "<!doctype html><body><p id=a>first</p><script>window.early = [document.readyState, \
                 document.getElementById('a') !== null, document.getElementById('b') === null, \
                 performance.getEntriesByType('navigation')[0].responseEnd].join()</script>",
            );
            gate.wait(1);
            let _ = chunk(&mut stream, "<p id=b>second</p><script>window.late = document.getElementById('b') !== null</script>");
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        // The body ends in an error: the connection goes away in the middle of it.
        "/cut" => {
            let _ = head(&mut stream, "200 OK", "");
            let _ = chunk(&mut stream, "<!doctype html><body><p id=a>before the end</p><script>window.ran = 1</script>");
            gate.wait(1);
            // (No terminating chunk: the response is cut short.)
        }
        // No encoding declared, bytes that are not ASCII in the last piece, then the connection goes away
        // before the end: what the parser held back for the encoding's decision is parsed.
        "/cut-held" => {
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            );
            let first = format!("<!doctype html><!-- {} --><body><p id=a>one</p><script>window.s1 = 1</script>", "x".repeat(1200));
            let _ = chunk(&mut stream, &first);
            thread::sleep(Duration::from_millis(300));
            let _ = chunk_bytes(&mut stream, b"<p id=b>caf\xe9</p><script>window.s2 = 1</script><p id=c>end</p>");
            gate.wait(1);
        }
        // A blocking script whose fetch is slow, then more markup that names images.
        "/preload" => {
            let _ = head(&mut stream, "200 OK", "");
            let _ = chunk(&mut stream, "<!doctype html><body><script src=/blocker.js></script>");
            thread::sleep(Duration::from_millis(300));
            let _ = chunk(&mut stream, "<img src=/late-a.png><img src=/spl");
            thread::sleep(Duration::from_millis(100));
            let _ = chunk(&mut stream, "it.png><p id=x>x</p>");
            gate.wait(2);
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        // An overlong comment / attribute value, in pieces, behind a blocking script, with requests
        // inside it that nothing may make, and one behind it that the scan makes.
        "/cmt" | "/attr" => {
            let _ = head(&mut stream, "200 OK", "");
            let _ = chunk(&mut stream, "<!doctype html><body><script src=/blocker.js></script>");
            thread::sleep(Duration::from_millis(200));
            let opening = if route == "/cmt" { "<!-- " } else { "<div title=\"" };
            let _ = chunk(&mut stream, opening);
            // More than 64 KiB, in pieces of 8000 bytes (and a lone dash and quote at the ends).
            for _ in 0..9 {
                let _ = chunk(&mut stream, &"x".repeat(8000));
                thread::sleep(Duration::from_millis(15));
            }
            let inside = "<img src=/leak_in_construct> <script src=/leak_script_in_construct.js></script> ";
            let _ = chunk(&mut stream, inside);
            thread::sleep(Duration::from_millis(15));
            let _ = chunk(&mut stream, if route == "/cmt" { "-" } else { "" });
            thread::sleep(Duration::from_millis(15));
            let _ = chunk(&mut stream, if route == "/cmt" { "->" } else { "\"></div>" });
            let _ = chunk(&mut stream, "<img src=/after-construct.png>");
            gate.wait(2);
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        // A long `<meta>` that changes what the requests behind it are (a policy the scan cannot read
        // in pieces), then an image. The image is the parser's to request, with that policy.
        "/meta-ref" | "/meta-csp" => {
            let _ = head(&mut stream, "200 OK", "");
            let _ = chunk(&mut stream, "<!doctype html><head><script src=/blocker.js></script>");
            thread::sleep(Duration::from_millis(200));
            let meta = if route == "/meta-ref" {
                "<meta name=referrer content=no-referrer data-x=\""
            } else {
                "<meta http-equiv=content-security-policy content=\"img-src 'none'\" data-x=\""
            };
            let _ = chunk(&mut stream, meta);
            for _ in 0..3 {
                let _ = chunk(&mut stream, &"x".repeat(8000));
                thread::sleep(Duration::from_millis(15));
            }
            let _ = chunk(&mut stream, "\"></head><body><img src=/policy-image.png>");
            gate.wait(2);
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        // A top-level document that a response header puts under a policy from its first byte: its first
        // piece names a script to run, a request to make and an image to load; the policy is the
        // header's, which the commit applies before the first byte is parsed.
        "/pol" => {
            let case = query.strip_prefix("case=").unwrap_or("");
            let (headers, first) = match case {
                "csp" => (
                    "Content-Security-Policy: script-src 'none'; img-src 'none'; connect-src 'none'\r\n",
                    "<script>window.ran = 1; fetch('/leak_fetch')</script><img src=/leak_img><p id=a>first</p>",
                ),
                "sandbox" => (
                    "Content-Security-Policy: sandbox\r\n",
                    "<script>window.ran = 1; fetch('/leak_fetch')</script><p id=a>first</p>",
                ),
                "integrity" => (
                    "Integrity-Policy: blocked-destinations=(script)\r\n",
                    "<script src=/leak_script.js></script><script>window.ran = 1</script><p id=a>first</p>",
                ),
                "allowlist" => (
                    "Connection-Allowlist: ()\r\n",
                    "<script>window.ran = 1; fetch('/leak_fetch').catch(() => {})</script><img src=/leak_img><p id=a>first</p>",
                ),
                _ => ("Document-Isolation-Policy: isolate-and-require-corp\r\n", "<script>window.ran = 1</script><p id=a>first</p>"),
            };
            let _ = head(&mut stream, "200 OK", headers);
            let _ = chunk(&mut stream, &format!("<!doctype html><body>{first}"));
            gate.wait(1);
            let _ = chunk(&mut stream, "<p id=late>late</p>");
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        // A document a newer navigation supersedes, and one `window.stop()` ends, while their body
        // is still arriving: what comes later is not parsed and the transfer is cancelled.
        "/stream-a" | "/stream-stop" => {
            let _ = head(&mut stream, "200 OK", "");
            let first = if route == "/stream-a" {
                "<!doctype html><body><script>window.a = 1</script>"
            } else {
                "<!doctype html><body><script>window.s = 1; window.stop()</script><p id=after-stop>x</p>"
            };
            let _ = chunk(&mut stream, first);
            gate.wait(1);
            for i in 0..5 {
                let late = if i == 0 { "<script>window.late = 1</script><img src=/late-after-end.png>" } else { "<p>more</p>" };
                let result = chunk(&mut stream, late);
                write(&log, result);
                thread::sleep(Duration::from_millis(40));
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        "/b" => {
            let body = "<!doctype html><p id=b>b</p>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        "/sw.js" => {
            let body = "self.addEventListener('install', e => self.skipWaiting());\
                self.addEventListener('activate', e => e.waitUntil(clients.claim()));\
                self.addEventListener('fetch', e => { if (e.request.mode === 'navigate') e.respondWith(fetch(e.request)); });";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        "/sw-page" => {
            let body = "<!doctype html><title>sw</title>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        // The initiator page of a speculation-rules prerender of `/pr-slow`.
        "/pr-init" => {
            let body = "<!doctype html><title>init</title><script type=speculationrules>{\"prerender\":[{\"source\":\"list\",\"urls\":[\"/pr-slow\"]}]}</script>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        "/pr-slow" => {
            let _ = head(&mut stream, "200 OK", "");
            let _ = chunk(&mut stream, "<!doctype html><body><script>fetch('/leak_prerender_ran')</script><p id=a>first</p>");
            gate.wait(1);
            let _ = chunk(&mut stream, "<p id=late>late</p>");
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        "/blocker.js" => {
            gate.wait(2);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: 18\r\nConnection: close\r\n\r\nwindow.blocked = 1");
        }
        // The page that frames what the query names.
        "/parent" => {
            let src = query.split('&').find_map(|pair| pair.strip_prefix("src=")).unwrap_or("/none");
            let coep = if query.contains("coep") { "Cross-Origin-Embedder-Policy: require-corp\r\n" } else { "" };
            // CSP Embedded Enforcement: the frame's response must accept the policy (`Allow-CSP-From`).
            let csp = if query.contains("csp") { " csp=\"script-src 'none'\"" } else { "" };
            // Connection-Allowlist embedded enforcement: a required allowlist the response does not accept.
            let ca = if query.split('&').any(|p| p == "ca") { " connectionallowlist=\"()\"" } else { "" };
            let body = format!("<!doctype html><iframe id=f{csp}{ca} src='{src}'></iframe>");
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{coep}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        // Framing policies that refuse the response at its head; each sends its body regardless.
        "/frame-xfo" | "/frame-ancestors" | "/frame-coep" | "/frame-ok" => {
            let headers = match route {
                "/frame-xfo" => "X-Frame-Options: DENY\r\n",
                "/frame-ancestors" => "Content-Security-Policy: frame-ancestors 'none'\r\n",
                _ => "",
            };
            let _ = head(&mut stream, "200 OK", headers);
            let _ = chunk(&mut stream, &format!("<!doctype html><body>{MARKER}"));
            gate.wait(1);
            // A client that cancelled the transfer is gone by now.
            for _ in 0..5 {
                let result = chunk(&mut stream, "<p>more</p>");
                write(&log, result);
                thread::sleep(Duration::from_millis(40));
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        "/nocontent" => {
            let _ = write!(stream, "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
        }
        "/attach" => {
            let _ = head(&mut stream, "200 OK", "Content-Disposition: attachment; filename=x.html\r\n");
            let _ = chunk(&mut stream, &format!("<!doctype html><body>{MARKER}"));
            gate.wait(1);
            let _ = stream.write_all(b"0\r\n\r\n");
        }
        "/image.png" | "/late-a.png" | "/split.png" | "/policy-image.png" => {
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
        _ => {
            let _ = write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    }
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let log: Log = Arc::default();
        let gate = Arc::new(Gate::default());
        let (seen, released) = (log.clone(), gate.clone());
        let thread = thread::spawn(move || {
            let mut handlers = Vec::new();
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                if reader.read_line(&mut request).unwrap_or(0) == 0 {
                    continue;
                }
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                let mut referer = String::from("none");
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("referer:") {
                        referer = value.trim().to_string();
                    }
                }
                if path == "/stop" {
                    break;
                }
                seen.lock().unwrap().push(format!("GET {}", path.split('?').next().unwrap_or("/")));
                // The `Referer` a request carried, for the ones a test asks about.
                seen.lock().unwrap().push(format!("REFERER {} {}", path.split('?').next().unwrap_or("/"), referer));
                let (gate, log) = (released.clone(), seen.clone());
                handlers.push(thread::spawn(move || respond(stream, path, gate, log)));
            }
            for handler in handlers {
                let _ = handler.join();
            }
        });
        Self { origin, log, gate, thread: Some(thread) }
    }

    fn requests(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Whatever still waits for a release goes on, and the server ends.
        for _ in 0..4 {
            self.gate.release();
        }
        if let Ok(mut stream) = TcpStream::connect(self.origin.trim_start_matches("http://")) {
            let _ = stream.write_all(b"GET /stop HTTP/1.1\r\nHost: localhost\r\n\r\n");
        }
        let _ = self.thread.take().unwrap().join();
    }
}

fn probe_err(b: &pyro_browser::Browser, page: PageId, script: &str) -> String {
    let Some(realm) = b.page(page).and_then(|p| p.main_frame.main_realm().cloned()) else { return "no realm".into() };
    let scope = realm.scope().unwrap();
    match scope.eval(script, None, 1) {
        Ok(v) => v.to_string().unwrap_or_default(),
        Err(e) => e.details(&scope).text(),
    }
}

fn probe(b: &pyro_browser::Browser, page: PageId, script: &str) -> Option<String> {
    let realm = b.page(page)?.main_frame.main_realm()?;
    let scope = realm.scope().ok()?;
    scope.eval(script, None, 1).ok()?.to_string().ok()
}

fn eval(t: &BrowserThread, page: PageId, script: &str) -> String {
    probe(&t.browser, page, script).unwrap_or_else(|| panic!("{script} does not evaluate: {}", probe_err(&t.browser, page, script)))
}

/// `script` in the realm of the page's first child frame.
fn child_eval(t: &BrowserThread, page: PageId, script: &str) -> String {
    let child = t.browser.frames(page).into_iter().find(|f| f.parent.is_some()).expect("a child frame");
    let frame = t.browser.frame(page, &child.id).expect("the frame");
    let scope = frame.main_realm().expect("a realm").scope().unwrap();
    scope.eval(script, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&scope).text())).to_string().unwrap()
}

fn start(server: &Server, path: &str) -> (BrowserThread, PageId) {
    let mut t = crate::browser_thread().unwrap();
    t.enable_network(Default::default()).unwrap();
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar(format!("{}{path}", server.origin))).unwrap();
    (t, page)
}

fn within(secs: u64) -> Option<Instant> {
    Some(Instant::now() + Duration::from_secs(secs))
}

fn loaded(b: &pyro_browser::Browser, page: PageId) -> bool {
    let frames = b.frames(page);
    !frames.is_empty() && frames.iter().all(|f| f.loaded)
}

#[test]
fn the_document_parses_while_its_body_arrives_and_loads_when_it_ends() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/slow");
    // The first piece: committed, parsed, its script ran, and the rest is still on the wire.
    let outcome = t.run_until(within(10), |b| probe(b, page, "typeof window.early") == Some("string".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    // (Interactive until it ends: loading; the element after the script is not there yet; `responseEnd` is 0.)
    assert_eq!(eval(&t, page, "window.early"), "loading,true,true,0");
    assert_eq!(eval(&t, page, "document.readyState"), "loading");
    assert_eq!(eval(&t, page, "String(window.late)"), "undefined");
    assert!(!loaded(&t.browser, page));
    let entry = "performance.getEntriesByType('navigation')[0]";
    assert_eq!(eval(&t, page, &format!("{entry}.responseEnd + ',' + {entry}.transferSize + ',' + {entry}.duration")), "0,0,0");
    // The entry a script holds is the one that fills in.
    eval(&t, page, &format!("window.held = {entry}; 0"));
    // Even running longer, nothing more arrives and nothing loads.
    t.run_until(within(1), |b| loaded(b, page));
    assert!(!loaded(&t.browser, page));
    server.gate.release();
    let outcome = t.run_until(within(10), |b| loaded(b, page));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    assert_eq!(eval(&t, page, "window.late"), "true");
    assert_eq!(eval(&t, page, "document.readyState"), "complete");
    assert_eq!(eval(&t, page, &format!("String({entry}.responseEnd > 0 && {entry}.transferSize > 0 && {entry}.decodedBodySize > 0)")), "true");
    assert_eq!(eval(&t, page, "String(held.responseEnd > 0 && held.duration > 0 && held.duration >= held.responseEnd)"), "true");
}

/// A response refused at its head (a framing policy) feeds no byte of its body to a parser, and its
/// transfer is cancelled.
fn refused_at_its_head(target: &str, parent: &str) {
    let server = Server::new();
    let (mut t, page) = start(&server, &format!("/parent?{parent}src={target}"));
    let outcome = t.run_until(within(10), |b| {
        let frames = b.frames(page);
        frames.len() == 2 && frames.iter().all(|f| f.loaded)
    });
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{target}");
    assert!(server.requests().contains(&format!("GET {target}")), "{:?}", server.requests());
    server.gate.release();
    // Time for the server to send what it has and for a parser to take it, if one would.
    t.run_until(within(1), |_| false);
    assert_eq!(eval(&t, page, "String(top.leaked)"), "undefined", "{target}: its script ran");
    // (The refused frame shows an error document of its own.)
    assert_eq!(child_eval(&t, page, "String(document.getElementById('marker'))"), "null", "{target}");
    assert_eq!(child_eval(&t, page, "String(document.documentElement.outerHTML.includes('parsed'))"), "false", "{target}");
    // The transfer was cancelled: the server's later writes failed.
    assert!(server.requests().iter().any(|r| r == &format!("cut {target}")), "{target}: not cancelled: {:?}", server.requests());
}

#[test]
fn a_response_x_frame_options_refuses_feeds_its_parser_nothing() {
    refused_at_its_head("/frame-xfo", "");
}

#[test]
fn a_response_frame_ancestors_refuses_feeds_its_parser_nothing() {
    refused_at_its_head("/frame-ancestors", "");
}

#[test]
fn a_response_the_embedders_policy_refuses_feeds_its_parser_nothing() {
    refused_at_its_head("/frame-coep", "coep&");
}

#[test]
fn a_response_that_does_not_accept_the_required_csp_feeds_its_parser_nothing() {
    refused_at_its_head("/frame-ok", "csp&");
}

/// A response that is no navigation (a 204) or is a download (`Content-Disposition: attachment`)
/// is not given to a parser: the frame keeps its document.
#[test]
fn a_204_and_a_download_are_not_parsed() {
    for target in ["/nocontent", "/attach"] {
        let server = Server::new();
        let (mut t, page) = start(&server, target);
        let outcome = t.run_until(within(10), |_| server.requests().contains(&format!("GET {target}")));
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
        server.gate.release();
        t.run_until(within(1), |_| false);
        assert_eq!(eval(&t, page, "String(top.leaked)"), "undefined", "{target}");
        assert_eq!(eval(&t, page, "document.URL"), "about:blank", "{target}");
    }
}

/// The same frame without a policy against it parses its body: the refusals above are the policies'.
#[test]
fn an_allowed_frame_parses_its_streamed_body() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/parent?src=/frame-ok");
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(top.leaked)") == Some("1".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    // Its load waits for the end of the body (and so does the top document's).
    assert!(!loaded(&t.browser, page));
    server.gate.release();
    let outcome = t.run_until(within(10), |b| loaded(b, page));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
}

/// What the preload scan finds in the pieces of a body that arrive while a script holds the parser
/// is requested as they arrive, cut anywhere (an `<img src=/spl` in one piece, `it.png>` in the next).
#[test]
fn the_preload_scan_reads_the_pieces_that_arrive_behind_a_blocking_script() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/preload");
    let outcome = t.run_until(within(10), |_| {
        let seen = server.requests();
        seen.contains(&"GET /late-a.png".to_string()) && seen.contains(&"GET /split.png".to_string())
    });
    // (The blocking script's response is still held: nothing but the scan could have asked.)
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{:?}", server.requests());
    let seen = server.requests();
    let at = |r: &str| seen.iter().position(|s| s == r).unwrap();
    assert!(at("GET /blocker.js") < at("GET /late-a.png"), "{seen:?}");
    server.gate.release();
    server.gate.release();
    let outcome = t.run_until(within(10), |b| loaded(b, page));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
}

/// A body cut short by the network leaves the document it committed, as Chrome does (a headless Chrome
/// 150 shows the same for a connection closed in the middle of a chunked body or reset): what arrived
/// is parsed and stays, no error page replaces it, the document is still loading (no
/// `DOMContentLoaded`, no `load`) and its `responseEnd` is still 0.
#[test]
fn a_body_that_fails_leaves_the_document_it_committed_loading() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/cut");
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(window.ran)") == Some("1".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    server.gate.release();
    // Time for the server to close the connection and for the client to notice.
    t.run_until(within(2), |b| loaded(b, page));
    assert!(!loaded(&t.browser, page));
    assert_eq!(eval(&t, page, "document.getElementById('a').textContent"), "before the end");
    assert_eq!(eval(&t, page, "document.readyState"), "loading");
    let entry = "performance.getEntriesByType('navigation')[0]";
    assert_eq!(eval(&t, page, &format!("String({entry}.responseEnd)")), "0");
}

/// A comment longer than the scan keeps (64 KiB and more, in pieces) arrives behind a blocking script:
/// what is inside is no markup and requests nothing, and the markup behind the terminator is still
/// scanned. A tag (a quoted attribute value) that long ends the scan: it too requests nothing it
/// should not, and the parser still loads everything.
#[test]
fn an_overlong_comment_is_skipped_and_an_overlong_tag_stops_the_preload_scan() {
    for route in ["/cmt", "/attr"] {
        let server = Server::new();
        let (mut t, page) = start(&server, route);
        if route == "/cmt" {
            let outcome = t.run_until(within(10), |_| server.requests().contains(&"GET /after-construct.png".to_string()));
            assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{route}: {:?}", server.requests());
        }
        // A while longer: whatever the scan would have asked for it has asked for by now.
        t.run_until(within(2), |_| false);
        let seen = server.requests();
        assert!(seen.contains(&"GET /blocker.js".to_string()), "{route}: {seen:?}");
        assert!(!seen.iter().any(|r| r.contains("leak_")), "{route}: a request from inside the construct: {seen:?}");
        if route == "/attr" {
            assert!(!seen.contains(&"GET /after-construct.png".to_string()), "{route}: the scan went on: {seen:?}");
        }
        server.gate.release();
        server.gate.release();
        let outcome = t.run_until(within(10), |b| loaded(b, page));
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{route}");
        let seen = server.requests();
        assert!(!seen.iter().any(|r| r.contains("leak_")), "{route}: {seen:?}");
        // The parser read everything: the image behind the construct is requested in the end.
        assert!(seen.contains(&"GET /after-construct.png".to_string()), "{route}: {seen:?}");
    }
}

/// A `<meta>` of more than the scan keeps changes the policy of the requests behind it: the scan
/// cannot read it in pieces, so it asks for nothing behind it, and the parser's request is the one
/// that happens, with the policy (no `Referer`; no image at all under `img-src 'none'`).
#[test]
fn a_long_meta_policy_is_the_parsers_not_the_preload_scans() {
    for route in ["/meta-ref", "/meta-csp"] {
        let server = Server::new();
        let (mut t, page) = start(&server, route);
        let outcome = t.run_until(within(10), |_| server.requests().contains(&"GET /blocker.js".to_string()));
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{route}");
        // Everything of the body has arrived behind the held script; nothing was asked ahead of it.
        t.run_until(within(2), |_| false);
        assert!(!server.requests().contains(&"GET /policy-image.png".to_string()), "{route}: {:?}", server.requests());
        server.gate.release();
        server.gate.release();
        let outcome = t.run_until(within(10), |b| loaded(b, page));
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{route}");
        t.run_until(within(1), |_| false);
        let seen = server.requests();
        if route == "/meta-ref" {
            assert!(seen.contains(&"REFERER /policy-image.png none".to_string()), "{seen:?}");
        } else {
            assert!(!seen.contains(&"GET /policy-image.png".to_string()), "{seen:?}");
        }
    }
}

#[test]
fn a_navigation_that_supersedes_a_streaming_document_cancels_it() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/stream-a");
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(window.a)") == Some("1".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    t.browser.navigate(page, NavigateOpts::address_bar(format!("{}/b", server.origin))).unwrap();
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(!!document.getElementById('b'))") == Some("true".into()) && loaded(b, page));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    server.gate.release();
    t.run_until(within(1), |_| false);
    assert!(!server.requests().contains(&"GET /late-after-end.png".to_string()), "{:?}", server.requests());
    assert!(server.requests().iter().any(|r| r == "cut /stream-a"), "not cancelled: {:?}", server.requests());
    assert_eq!(eval(&t, page, "String(window.late)"), "undefined");
}

#[test]
fn window_stop_with_the_body_still_arriving_ends_the_document_and_cancels_the_transfer() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/stream-stop");
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(window.s)") == Some("1".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    server.gate.release();
    t.run_until(within(1), |_| false);
    assert_eq!(eval(&t, page, "document.readyState"), "complete");
    assert_eq!(eval(&t, page, "String(window.late)"), "undefined");
    assert!(!server.requests().contains(&"GET /late-after-end.png".to_string()), "{:?}", server.requests());
    assert!(server.requests().iter().any(|r| r == "cut /stream-stop"), "not cancelled: {:?}", server.requests());
}

/// A body that fails while the parser holds bytes back for the encoding's decision: the held bytes are
/// parsed (their script runs) as those of a document with only ASCII are, and the document stays loading.
#[test]
fn a_body_that_fails_with_bytes_held_for_the_encoding_is_parsed_up_to_the_failure() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/cut-held");
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(window.s1)") == Some("1".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    // The last piece is held: nothing of it is parsed while the body may go on.
    t.run_until(within(1), |_| false);
    assert_eq!(eval(&t, page, "String(window.s2)"), "undefined");
    server.gate.release();
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(window.s2)") == Some("1".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    assert_eq!(eval(&t, page, "String(!!document.getElementById('c'))"), "true");
    assert_eq!(eval(&t, page, "document.readyState"), "loading");
}

/// The policies of a response header (a CSP, a CSP `sandbox`, an Integrity Policy, a Connection-Allowlist,
/// a Document-Isolation-Policy) are the document's before its first byte is parsed: what the first piece
/// asks for (a script, a request, an image) is judged by them, whatever the body goes on to say.
#[test]
fn the_policies_of_the_response_head_apply_from_the_first_streamed_byte() {
    for case in ["csp", "sandbox", "integrity", "allowlist", "dip"] {
        let server = Server::new();
        let (mut t, page) = start(&server, &format!("/pol?case={case}"));
        let outcome = t.run_until(within(10), |b| probe(b, page, "String(!!document.getElementById('a'))") == Some("true".into()));
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{case}");
        t.run_until(within(1), |_| false);
        let ran = eval(&t, page, "String(window.ran)");
        let seen = server.requests();
        let leaked: Vec<&String> = seen.iter().filter(|r| r.contains("leak_")).collect();
        match case {
            // The inline script is refused, and so are the request and the image.
            "csp" => assert!(ran == "undefined" && leaked.is_empty(), "{case}: ran {ran}, {seen:?}"),
            // A sandboxed document has no scripts (and an opaque origin).
            "sandbox" => {
                assert_eq!(ran, "undefined", "{case}");
                assert_eq!(eval(&t, page, "String(self.origin)"), "null", "{case}");
                assert!(!seen.contains(&"GET /leak_fetch".to_string()), "{case}: {seen:?}");
            }
            // A script without integrity metadata is blocked and never requested; the inline one runs.
            "integrity" => assert!(ran == "1" && !seen.contains(&"GET /leak_script.js".to_string()), "{case}: ran {ran}, {seen:?}"),
            // Nothing connects, the image included.
            "allowlist" => assert!(leaked.is_empty(), "{case}: {seen:?}"),
            // The document has its isolation key by the time its first piece's script has run, while the body
            // is held (what the key changes is observable only across documents: crossOriginIsolated and
            // SharedArrayBuffer read the same here with and without the header, so the test says no more).
            _ => {
                let dom = t.browser.page(page).unwrap().main_frame.page_dom.clone().unwrap();
                assert_ne!(dom.document_isolation(), 0, "{case}");
                assert_eq!(ran, "1", "{case}");
            }
        }
        server.gate.release();
        let outcome = t.run_until(within(10), |b| loaded(b, page));
        assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{case}");
        // The late piece is parsed under the same policy.
        assert_eq!(eval(&t, page, "String(!!document.getElementById('late'))"), "true", "{case}");
        if case != "sandbox" {
            assert!(!server.requests().iter().any(|r| r.contains("leak_")), "{case}: {:?}", server.requests());
        }
    }
}

#[test]
fn a_response_that_does_not_accept_the_required_connection_allowlist_feeds_its_parser_nothing() {
    refused_at_its_head("/frame-ok", "ca&");
}

/// A navigation a service worker handles takes the whole-body path: nothing of its body is parsed until
/// the body is complete (the stream gate is `stream_target`), where the same body streams without a worker.
#[test]
fn a_navigation_a_service_worker_handles_is_not_streamed() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/sw-page");
    let outcome = t.run_until(within(10), |b| probe(b, page, "location.pathname + document.readyState") == Some("/sw-pagecomplete".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    eval(&t, page, "navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(() => { window.swready = 1; }); 'ok'");
    let outcome = t.run_until(within(20), |b| probe(b, page, "String(window.swready) + String(!!navigator.serviceWorker.controller)") == Some("1true".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "the worker controls the page");
    // The controlled page navigates to a slow document: its first piece is not parsed while the body is held.
    t.browser.navigate(page, NavigateOpts::address_bar(format!("{}/slow", server.origin))).unwrap();
    let outcome = t.run_until(within(10), |_| server.requests().contains(&"GET /slow".to_string()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    t.run_until(within(2), |b| probe(b, page, "String(window.early)").is_some_and(|v| v != "undefined"));
    assert_eq!(eval(&t, page, "String(window.early)"), "undefined", "a body a worker answered is parsed when it is whole");
    server.gate.release();
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(window.late)") == Some("true".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
}

/// A prerender's navigation takes the whole-body path (an activation takes the document it fetched whole,
/// or discards it, `Browser::prerender_response`): nothing of its body is parsed while the body is held.
#[test]
fn a_prerender_navigation_is_not_streamed() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/pr-init");
    let outcome = t.run_until(within(10), |_| server.requests().contains(&"GET /pr-slow".to_string()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{:?}", server.requests());
    // Its first piece is there and nothing of it ran.
    t.run_until(within(2), |_| false);
    assert!(!server.requests().contains(&"GET /leak_prerender_ran".to_string()), "{:?}", server.requests());
    server.gate.release();
    // The whole body is parsed when it ends.
    let outcome = t.run_until(within(10), |_| server.requests().contains(&"GET /leak_prerender_ran".to_string()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done, "{:?}", server.requests());
    let _ = page;
}

/// Only what came over HTTP(S) streams: a `data:` and a `blob:` document are answered whole.
#[test]
fn a_data_and_a_blob_navigation_are_not_streamed() {
    let server = Server::new();
    let (mut t, page) = start(&server, "/sw-page");
    let outcome = t.run_until(within(10), |b| probe(b, page, "location.pathname + document.readyState") == Some("/sw-pagecomplete".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    // The page itself streamed (an HTTP response).
    let before = t.browser.streamed_documents();
    assert!(before >= 1, "{before}");
    t.browser.navigate(page, NavigateOpts::address_bar("data:text/html,<!doctype html><p id=d>data</p>".to_string())).unwrap();
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(!!document.getElementById('d'))") == Some("true".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    assert_eq!(t.browser.streamed_documents(), before, "a data: document streamed");
    // A `blob:` document: made by a document of the origin, then navigated to.
    t.browser.navigate(page, NavigateOpts::address_bar(format!("{}/sw-page", server.origin))).unwrap();
    let outcome = t.run_until(within(10), |b| probe(b, page, "location.pathname + document.readyState") == Some("/sw-pagecomplete".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    let before = t.browser.streamed_documents();
    eval(&t, page, "location.href = URL.createObjectURL(new Blob(['<!doctype html><p id=b>blob</p>'], {type: 'text/html'})); 'ok'");
    let outcome = t.run_until(within(10), |b| probe(b, page, "String(!!document.getElementById('b'))") == Some("true".into()));
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    assert_eq!(t.browser.streamed_documents(), before, "a blob: document streamed");
}
