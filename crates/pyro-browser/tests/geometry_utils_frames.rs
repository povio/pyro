//! GeometryUtils across frames (CSSOM View): an A-B-A frame path must not give geometry through a
//! document of another origin, while the same-origin parts of the path keep working.
//!
//! (No sandboxed-B variant: sandbox flags are inherited by nested frames, so the inner document
//! of a sandboxed B is opaque-origin too and no node of it reaches the top document's script.)
use pyro_browser::{BrowserThread, NavigateOpts, PageId};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A local server; `body` makes the response of a path, `None` for the stop request.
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
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                if path == "/stop" {
                    break;
                }
                let body = body(&path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

fn eval(t: &BrowserThread, page: PageId, script: &str) -> String {
    let realm = t.browser.page(page).unwrap().main_frame.main_realm().unwrap();
    let scope = realm.scope().unwrap();
    scope.eval(script, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&scope).text())).to_string().unwrap()
}

/// What each of the four calls on the innermost A document's node did, joined with spaces: the
/// name of the error it threw, or `ok:<number of quads>` / `ok`.
const PROBE: &str = r#"
(() => {
  const top = document.getElementById('topnode');
  // (The inner A document hands its node up itself: a sandboxed or other-origin B between the two
  // would not let the top document reach into it.)
  const inner = window.innernode;
  const run = f => { try { const r = f(); return 'ok' + (Array.isArray(r) ? ':' + r.length : ''); } catch (e) { return e.name; } };
  return [
    run(() => inner.getBoxQuads({relativeTo: top})),
    run(() => top.convertPointFromNode({x: 0, y: 0}, inner)),
    run(() => top.convertRectFromNode(new DOMRect(0, 0, 10, 10), inner)),
    run(() => inner.getBoxQuads()),
  ].join(' ');
})()
"#;

fn probe(top_markup: &str) -> String {
    let (a_listener, a) = Server::bind();
    let (b_listener, b) = Server::bind();
    let (a_inner, b_mid) = (format!("{a}/inner"), format!("{b}/mid"));
    let markup = top_markup.replace("MID", &b_mid);
    let _b = Server::start(b_listener, b, move |_| format!("<iframe src='{a_inner}'></iframe>"));
    let _a = Server::start(a_listener, a.clone(), move |path| match path {
        "/top" => format!(
            "<style>body{{margin:0}}</style><div id=topnode style='width:50px;height:20px'></div>{markup}"
        ),
        _ => "<style>body{margin:0}</style><div id=innernode style='width:30px;height:10px'></div>\
              <script>top.innernode = document.getElementById('innernode')</script>"
            .to_string(),
    });
    let mut t = crate::browser_thread().unwrap();
    t.enable_network(Default::default()).unwrap();
    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar(format!("{a}/top"))).unwrap();
    // The top document, the B frame and the A frame in it.
    let outcome = t.run_until(Some(Instant::now() + Duration::from_secs(10)), |b| {
        let frames = b.frames(page);
        frames.len() == 3 && frames.iter().all(|f| f.loaded)
    });
    assert_eq!(outcome, pyro_runtime::RunOutcome::Done);
    assert_eq!(eval(&t, page, "typeof window.innernode"), "object", "the inner A document ran its script");
    eval(&t, page, PROBE)
}

#[test]
fn a_b_a_frame_path_gives_no_geometry_between_the_a_documents() {
    // The two A documents are same-origin, but the B document between them is not: a script
    // could learn where and how big B's frame is from the coordinates.
    assert_eq!(
        probe("<iframe id=mid src='MID'></iframe>"),
        "SecurityError SecurityError SecurityError ok:1"
    );
}
