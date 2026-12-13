//! studio-daemon over a real loopback socket: auth refusals, CORS, and a first full frame followed
//! by a dirty tile after an edit. A raw-socket WebSocket client; every wait has a timeout.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use pyro_studio::daemon::proto::{self, Encoding, FLAG_FULL};
use pyro_studio::daemon::server::{origin_allowed, Config, Daemon};
use serde_json::{json, Value};

const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>t</title>
<style>body{margin:0;background:#fff;font:16px sans-serif}#a{position:absolute;left:20px;top:20px;width:100px;height:60px;background:#08f}#b{position:absolute;left:300px;top:300px;width:50px;height:50px;background:#f80}</style>
<div id=a>A</div><div id=b>B</div>"#;

fn serve_page() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut b = [0u8; 4096];
                let _ = s.read(&mut b);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len());
            });
        }
    });
    port
}

fn start() -> (Daemon, tempdir::Dir) {
    let dir = tempdir::Dir::new();
    let d = Daemon::start(Config { port: 0, data_dir: dir.path.clone(), token: Some("sekrit".into()), allow_origins: ["http://localhost:5173", "http://localhost:3000", "http://localhost:5733", "http://localhost:9999"].map(String::from).to_vec(), ..Config::default() }).unwrap();
    (d, dir)
}

mod tempdir {
    pub struct Dir {
        pub path: std::path::PathBuf,
    }
    impl Dir {
        pub fn new() -> Dir {
            let path = std::env::temp_dir().join(format!("studio-daemon-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir_all(&path).unwrap();
            Dir { path }
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn http(port: u16, request: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug)]
struct Ws {
    s: TcpStream,
    buf: Vec<u8>,
}

enum In {
    Text(Value),
    Bin(Vec<u8>),
    Close(u16),
}

impl Ws {
    fn connect(port: u16, path: &str, origin: Option<&str>) -> Result<Ws, String> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let o = origin.map(|o| format!("Origin: {o}\r\n")).unwrap_or_default();
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{o}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").unwrap();
        let mut buf = Vec::new();
        let t = Instant::now();
        loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..p]).into_owned();
                if !head.starts_with("HTTP/1.1 101") {
                    return Err(head.lines().next().unwrap_or("").to_string());
                }
                let rest = buf[p + 4..].to_vec();
                return Ok(Ws { s, buf: rest });
            }
            assert!(t.elapsed() < Duration::from_secs(5), "handshake timed out");
            let mut c = [0u8; 1024];
            match s.read(&mut c) {
                Ok(0) => return Err("closed".into()),
                Ok(n) => buf.extend_from_slice(&c[..n]),
                Err(_) => {}
            }
        }
    }

    fn send(&mut self, v: Value) {
        let p = v.to_string().into_bytes();
        let mask = [1u8, 2, 3, 4];
        let mut f = vec![0x81];
        if p.len() < 126 {
            f.push(0x80 | p.len() as u8);
        } else {
            f.push(0x80 | 126);
            f.extend_from_slice(&(p.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        f.extend(p.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.s.write_all(&f).unwrap();
    }

    fn next(&mut self, timeout: Duration) -> Option<In> {
        let t = Instant::now();
        loop {
            if self.buf.len() >= 2 {
                let op = self.buf[0] & 0x0f;
                let (len, hl) = match self.buf[1] & 0x7f {
                    126 if self.buf.len() >= 4 => (u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize, 4),
                    127 if self.buf.len() >= 10 => (u64::from_be_bytes(self.buf[2..10].try_into().unwrap()) as usize, 10),
                    n if n < 126 => (n as usize, 2),
                    _ => (usize::MAX, 0),
                };
                if len != usize::MAX && self.buf.len() >= hl + len {
                    let payload = self.buf[hl..hl + len].to_vec();
                    self.buf.drain(..hl + len);
                    return Some(match op {
                        1 => In::Text(serde_json::from_slice(&payload).unwrap()),
                        2 => In::Bin(payload),
                        8 => In::Close(u16::from_be_bytes([payload[0], payload[1]])),
                        _ => continue,
                    });
                }
            }
            if t.elapsed() > timeout {
                return None;
            }
            let mut c = vec![0u8; 256 * 1024];
            match self.s.read(&mut c) {
                Ok(0) => return None,
                Ok(n) => self.buf.extend_from_slice(&c[..n]),
                Err(_) => {}
            }
        }
    }

    /// The next text message of `kind`, skipping binary messages (acked) and other texts.
    fn wait_text(&mut self, kind: &str, timeout: Duration) -> Value {
        let t = Instant::now();
        while t.elapsed() < timeout {
            match self.next(Duration::from_millis(200)) {
                Some(In::Text(v)) if v["type"] == kind => return v,
                Some(In::Text(v)) if v["type"] == "error" => panic!("error: {v}"),
                Some(In::Bin(b)) => self.ack(&b),
                _ => {}
            }
        }
        panic!("no {kind} within {timeout:?}");
    }

    fn ack(&mut self, msg: &[u8]) {
        let (h, _) = proto::parse(msg).unwrap();
        self.send(json!({"type": "ack", "frame": h.frame, "seq": h.seq}));
    }

    /// Text of the next `error` message (or panics).
    fn wait_text_or_error(&mut self, _kind: &str) -> String {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            match self.next(Duration::from_millis(200)) {
                Some(In::Text(v)) if v["type"] == "error" => return v["message"].as_str().unwrap_or("").to_string(),
                Some(In::Bin(b)) => self.ack(&b),
                _ => {}
            }
        }
        panic!("no error");
    }

    /// The next pixel message, acked.
    fn wait_pixels(&mut self, timeout: Duration) -> (proto::MsgHeader, Vec<proto::Rect>, Vec<u8>) {
        let t = Instant::now();
        while t.elapsed() < timeout {
            if let Some(In::Bin(b)) = self.next(Duration::from_millis(200)) {
                self.ack(&b);
                let (h, tiles) = proto::parse(&b).unwrap();
                let rects = tiles.iter().map(|t| t.rect).collect();
                let first = tiles[0].payload.to_vec();
                return (h, rects, first);
            }
        }
        panic!("no pixels within {timeout:?}");
    }
}

#[test]
fn health_cors_and_private_network_preflight() {
    let (d, _dir) = start();
    let r = http(d.port, &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: t3code://app\r\n\r\n", d.port));
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert!(r.contains("Access-Control-Allow-Origin: t3code://app"), "{r}");
    assert!(r.contains("\"ok\":true") && r.contains("\"protocol\":1"), "{r}");
    let r = http(d.port, &format!("OPTIONS /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://localhost:5173\r\nAccess-Control-Request-Method: GET\r\nAccess-Control-Request-Private-Network: true\r\n\r\n", d.port));
    assert!(r.starts_with("HTTP/1.1 204"), "{r}");
    assert!(r.contains("Access-Control-Allow-Private-Network: true"), "{r}");
    assert!(r.contains("Access-Control-Allow-Origin: http://localhost:5173"), "{r}");
    let r = http(d.port, &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://evil.example\r\n\r\n", d.port));
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    let r = http(d.port, "GET /health HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    assert!(origin_allowed("t3code://app") && !origin_allowed("http://127.0.0.1:5173") && !origin_allowed("http://localhost:5173") && !origin_allowed("t3code://other"));
    assert!(pyro_studio::daemon::server::origin_allowed_in("http://127.0.0.1:5733", &["http://127.0.0.1:5733".to_string()]));
    // A loopback origin that was not named is refused, for the pre-flight and for the socket.
    let r = http(d.port, &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://localhost:8080\r\n\r\n", d.port));
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    assert!(Ws::connect(d.port, "/ws", Some("http://localhost:8080")).unwrap_err().contains("403"));
    // daemon.json has the port and token, owner-only.
    let j: Value = serde_json::from_str(&std::fs::read_to_string(_dir.path.join("daemon.json")).unwrap()).unwrap();
    assert_eq!(j["port"], d.port);
    assert_eq!(j["token"], "sekrit");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(_dir.path.join("daemon.json")).unwrap().permissions().mode() & 0o777, 0o600);
    d.shutdown();
}

#[test]
fn websocket_requires_the_token() {
    let (d, _dir) = start();
    assert!(Ws::connect(d.port, "/ws?token=wrong", None).unwrap_err().contains("401"));
    assert!(Ws::connect(d.port, "/ws?token=sekrit", Some("https://evil.example")).unwrap_err().contains("403"));
    // No token in the URL: the first message must be hello with it.
    let mut ws = Ws::connect(d.port, "/ws", None).unwrap();
    ws.send(json!({"type": "openFrame", "url": "data:text/html,x"}));
    assert!(matches!(ws.next(Duration::from_secs(3)), Some(In::Close(1008))));
    let mut ws = Ws::connect(d.port, "/ws", None).unwrap();
    ws.send(json!({"type": "hello", "token": "nope"}));
    assert!(matches!(ws.next(Duration::from_secs(3)), Some(In::Close(1008))));
    let mut ws = Ws::connect(d.port, "/ws", Some("t3code://app")).unwrap();
    ws.send(json!({"type": "hello", "token": "sekrit", "encoding": "rle", "reqId": 1}));
    let w = ws.wait_text("welcome", Duration::from_secs(3));
    assert_eq!(w["encoding"], "rle");
    assert_eq!(w["protocol"], 1);
    let mut ws2 = Ws::connect(d.port, "/ws?token=sekrit", Some("http://localhost:3000")).unwrap();
    ws2.send(json!({"type": "ping", "reqId": 5}));
    assert_eq!(ws2.wait_text("pong", Duration::from_secs(3))["reqId"], 5);
    d.shutdown();
}

#[test]
fn first_full_frame_then_a_dirty_tile_after_an_edit() {
    let page = serve_page();
    let (d, _dir) = start();
    let mut ws = Ws::connect(d.port, "/ws?token=sekrit", None).unwrap();
    ws.send(json!({"type": "hello", "encoding": "rle", "maxUnacked": 2}));
    ws.wait_text("welcome", Duration::from_secs(3));
    ws.send(json!({"type": "openFrame", "url": format!("http://127.0.0.1:{page}/"), "width": 400, "height": 400, "dpr": 2, "reqId": 7}));
    let opened = ws.wait_text("opened", Duration::from_secs(20));
    assert_eq!((opened["width"].as_u64(), opened["height"].as_u64(), opened["reqId"].as_u64()), (Some(800), Some(800), Some(7)));
    let frame = opened["frame"].as_u64().unwrap();
    let (h, rects, payload) = ws.wait_pixels(Duration::from_secs(30));
    assert_eq!((h.width, h.height, h.frame as u64), (800, 800, frame));
    assert!(h.flags & FLAG_FULL != 0, "the first message is the whole frame");
    assert_eq!(rects[0], proto::Rect { x: 0, y: 0, w: 800, h: 800 });
    let mut px = pyro_studio::daemon::encode::rle_decode(&payload, 800, 800).unwrap();
    // #a is #0088ff at (20..120, 20..80) css = (40..240, 40..160) device. The first picture can
    // precede the stylesheet: apply tiles to a client canvas until the page shows.
    let at = |px: &[u8], x: usize, y: usize| px[(y * 800 + x) * 4..(y * 800 + x) * 4 + 4].to_vec();
    let t0 = Instant::now();
    while at(&px, 100, 100) != [0, 0x88, 0xff, 255] {
        assert!(t0.elapsed() < Duration::from_secs(10), "the page never showed: {:?}", at(&px, 100, 100));
        let (_, rects, payload) = ws.wait_pixels(Duration::from_secs(10));
        let r = rects[0];
        let tile = pyro_studio::daemon::encode::rle_decode(&payload, r.w, r.h).unwrap();
        for y in 0..r.h as usize {
            let o = ((r.y as usize + y) * 800 + r.x as usize) * 4;
            px[o..o + r.w as usize * 4].copy_from_slice(&tile[y * r.w as usize * 4..(y + 1) * r.w as usize * 4]);
        }
    }
    assert_eq!(at(&px, 100, 100), [0, 0x88, 0xff, 255], "straight RGBA, not BGRA, not premultiplied");
    assert_eq!(at(&px, 500, 500), [255, 255, 255, 255]);
    // Hit-test #a, then edit its background.
    ws.send(json!({"type": "hitTest", "frame": frame, "x": 50, "y": 50, "reqId": 1}));
    let hit = ws.wait_text("hit", Duration::from_secs(10));
    assert_eq!(hit["hit"]["id"], "a");
    let target = hit["target"].clone();
    ws.send(json!({"type": "edit", "id": 42, "intents": [{"type": "set_style", "target": target, "property": "background-color", "value": "rgb(255, 0, 0)"}]}));
    let t = Instant::now();
    let (h, rects, payload) = loop {
        let m = ws.wait_pixels(Duration::from_secs(10));
        if m.0.tag == 42 {
            break m;
        }
        assert!(t.elapsed() < Duration::from_secs(10));
    };
    assert_eq!(h.flags & FLAG_FULL, 0, "a small edit is a dirty tile");
    let r = rects[0];
    assert!(r.w * r.h < 800 * 800 / 4, "{r:?} should be a small tile");
    assert!(r.x <= 40 && r.y <= 40 && r.x + r.w >= 240 && r.y + r.h >= 160, "{r:?} covers #a");
    let tile = pyro_studio::daemon::encode::rle_decode(&payload, r.w, r.h).unwrap();
    let o = (((100 - r.y) * r.w + (100 - r.x)) * 4) as usize;
    assert_eq!(&tile[o..o + 4], [255, 0, 0, 255]);
    assert!(h.cause_us > 0 && h.recv_to_sink_us >= h.cause_us, "stage times are filled in: {h:?}");
    // Stats show the backpressure counters.
    ws.send(json!({"type": "stats"}));
    let st = ws.wait_text("stats", Duration::from_secs(5));
    assert!(st["bytes"].as_u64().unwrap() > 0 && st["frames"][0]["maxUnacked"].as_u64().unwrap() <= 2, "{st}");
    ws.send(json!({"type": "closeFrame", "frame": frame}));
    ws.wait_text("closed", Duration::from_secs(5));
    d.shutdown();
}

#[test]
fn encodings_agree_on_pixels() {
    let page = serve_page();
    let (d, _dir) = start();
    let mut got = Vec::new();
    for enc in ["raw", "rle", "deflate", "png"] {
        let mut ws = Ws::connect(d.port, "/ws?token=sekrit", None).unwrap();
        ws.send(json!({"type": "hello", "encoding": enc}));
        ws.wait_text("welcome", Duration::from_secs(3));
        ws.send(json!({"type": "openFrame", "url": format!("http://127.0.0.1:{page}/"), "width": 200, "height": 100, "dpr": 1}));
        let o = ws.wait_text("opened", Duration::from_secs(20));
        let (_, rects, payload) = ws.wait_pixels(Duration::from_secs(30));
        let (w, h) = (rects[0].w, rects[0].h);
        let px = match Encoding::from_name(enc).unwrap() {
            Encoding::Raw => payload,
            Encoding::Rle => pyro_studio::daemon::encode::rle_decode(&payload, w, h).unwrap(),
            Encoding::Deflate => pyro_studio::daemon::encode::deflate_decode(&payload).unwrap(),
            Encoding::Png => pyro_studio::daemon::encode::png_decode(&payload).unwrap().2,
        };
        got.push(px);
        ws.send(json!({"type": "closeFrame", "frame": o["frame"]}));
        ws.wait_text("closed", Duration::from_secs(5));
    }
    assert!(got.windows(2).all(|p| p[0] == p[1]), "all encodings decode to the same pixels");
    d.shutdown();
}

// ---- Design view messages -------------------------------------------------------------------

const PROJECT_HTML: &str = r#"<!doctype html><meta charset=utf-8><title>t</title>
<style>
body { margin: 0; background: #fff; font: 16px sans-serif; }
#a { position: absolute; left: 20px; top: 20px; width: 100px; height: 60px; background: #0088ff; }
#b { position: absolute; left: 300px; top: 300px; width: 50px; height: 50px; background: #ff8800; }
</style>
<div id="a">A</div><div id="b">B</div>
"#;

/// A project folder with index.html, served from disk on every request (a dev server of sorts).
fn project() -> (tempdir::Dir, u16) {
    let dir = tempdir::Dir::new();
    std::fs::write(dir.path.join("index.html"), PROJECT_HTML).unwrap();
    let root = dir.path.clone();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let root = root.clone();
            std::thread::spawn(move || {
                let mut s = s;
                let mut b = [0u8; 4096];
                let _ = s.read(&mut b);
                let body = std::fs::read_to_string(root.join("index.html")).unwrap_or_default();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (dir, port)
}

fn connect(d: &Daemon) -> Ws {
    let mut ws = Ws::connect(d.port, "/ws?token=sekrit", None).unwrap();
    ws.send(json!({"type": "hello"}));
    ws.wait_text("welcome", Duration::from_secs(3));
    ws
}

fn open_frame(ws: &mut Ws, url: &str, w: u32, h: u32, dpr: u32) -> u64 {
    ws.send(json!({"type": "openFrame", "url": url, "width": w, "height": h, "dpr": dpr, "keep": true}));
    let f = ws.wait_text("opened", Duration::from_secs(20))["frame"].as_u64().unwrap();
    ws.wait_pixels(Duration::from_secs(30));
    f
}

/// Waits for `kind`, acking pixels, and returns the first one (events of other kinds are skipped).
fn event(ws: &mut Ws, kind: &str) -> Value {
    ws.wait_text(kind, Duration::from_secs(15))
}

#[test]
fn pairing_gives_a_page_a_token_for_its_origin_only() {
    let (d, dir) = start();
    let code = d.pairing_code();
    assert_eq!(code.len(), 6);
    let origin = "http://localhost:5733";
    // A page without a token is told to pair and may do nothing else.
    let mut ws = Ws::connect(d.port, "/ws", Some(origin)).unwrap();
    ws.send(json!({"type": "hello"}));
    ws.wait_text("needsPairing", Duration::from_secs(3));
    ws.send(json!({"type": "pair", "code": "WRONG1", "reqId": 3}));
    let f = ws.wait_text("pairFailed", Duration::from_secs(3));
    assert_eq!(f["reqId"], 3);
    assert!(f["message"].as_str().unwrap().contains("not right"));
    ws.send(json!({"type": "openFrame", "url": "data:text/html,x"}));
    assert!(matches!(ws.next(Duration::from_secs(3)), Some(In::Close(1008))), "an unpaired page cannot open frames");
    // The right code (any case) pairs, and the code is single use.
    let mut ws = Ws::connect(d.port, "/ws", Some(origin)).unwrap();
    ws.send(json!({"type": "pair", "code": code.to_lowercase()}));
    let p = ws.wait_text("paired", Duration::from_secs(3));
    let token = p["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 32);
    assert_ne!(d.pairing_code(), code);
    ws.send(json!({"type": "ping"}));
    ws.wait_text("pong", Duration::from_secs(3));
    // The token works for that origin, over hello and over the URL, and survives in pairings.json (0600).
    let mut ws = Ws::connect(d.port, "/ws", Some(origin)).unwrap();
    ws.send(json!({"type": "hello", "token": token}));
    ws.wait_text("welcome", Duration::from_secs(3));
    Ws::connect(d.port, &format!("/ws?token={token}"), Some(origin)).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(dir.path.join("pairings.json")).unwrap().permissions().mode() & 0o777, 0o600);
    // Not for another origin, not for a non-browser client.
    assert!(Ws::connect(d.port, &format!("/ws?token={token}"), Some("http://localhost:9999")).unwrap_err().contains("401"));
    assert!(Ws::connect(d.port, &format!("/ws?token={token}"), None).unwrap_err().contains("401"));
    let mut ws = Ws::connect(d.port, "/ws", Some("http://localhost:9999")).unwrap();
    ws.send(json!({"type": "hello", "token": token}));
    ws.wait_text("needsPairing", Duration::from_secs(3));
    // An origin off the allowlist is refused before any of this.
    assert!(Ws::connect(d.port, "/ws", Some("https://evil.example")).unwrap_err().contains("403"));
    // Five wrong codes lock pairing and rotate the code.
    let before = d.pairing_code();
    let mut ws = Ws::connect(d.port, "/ws", Some(origin)).unwrap();
    for _ in 0..5 {
        ws.send(json!({"type": "pair", "code": "AAAAAA"}));
        ws.wait_text("pairFailed", Duration::from_secs(3));
    }
    assert_ne!(d.pairing_code(), before);
    ws.send(json!({"type": "pair", "code": d.pairing_code()}));
    let f = ws.wait_text("pairFailed", Duration::from_secs(3));
    assert!(f["retryInMs"].as_u64().unwrap() > 0, "locked: even the right code waits");
    d.shutdown();
}

#[test]
fn project_layers_inspect_select_and_events_reach_every_client() {
    let (proj, page) = project();
    let (d, _dir) = start();
    let mut a = connect(&d);
    let mut b = connect(&d);
    a.send(json!({"type": "project.open", "path": proj.path, "devUrl": format!("http://127.0.0.1:{page}/"), "reqId": 1}));
    let p = a.wait_text("project", Duration::from_secs(3));
    assert_eq!(p["project"]["devUrl"], format!("http://127.0.0.1:{page}/"));
    assert!(p["project"]["root"].as_str().unwrap().ends_with(proj.path.file_name().unwrap().to_str().unwrap()));
    assert_eq!(event(&mut b, "projectChanged")["project"]["devUrl"], p["project"]["devUrl"]);
    a.send(json!({"type": "project.open", "path": "/nonexistent-studio-dir"}));
    assert!(a.wait_text_or_error("error").contains("not a folder"));

    let url = format!("http://127.0.0.1:{page}/");
    let f1 = open_frame(&mut a, &url, 390, 844, 1);
    let f2 = open_frame(&mut a, &url, 768, 600, 1);
    // A second client learns of the frames (and the project) in its welcome and attaches to them.
    let mut c = Ws::connect(d.port, "/ws?token=sekrit", None).unwrap();
    c.send(json!({"type": "hello"}));
    let w = c.wait_text("welcome", Duration::from_secs(3));
    assert_eq!(w["frameInfos"].as_array().unwrap().len(), 2);
    assert_eq!(w["frameInfos"][0]["cssWidth"], 390);
    assert_eq!(w["project"]["devUrl"], url);
    c.send(json!({"type": "subscribe", "frame": f2}));
    c.wait_text("subscribed", Duration::from_secs(3));
    assert_eq!(c.wait_pixels(Duration::from_secs(10)).0.frame as u64, f2);

    a.send(json!({"type": "layers", "frame": f1, "reqId": 2}));
    let l = a.wait_text("layersList", Duration::from_secs(10));
    let tags: Vec<&str> = l["layers"].as_array().unwrap().iter().map(|x| x["tag"].as_str().unwrap()).collect();
    assert!(tags.contains(&"body") && tags.iter().filter(|t| **t == "div").count() == 2, "{tags:?}");
    let div_a = l["layers"].as_array().unwrap().iter().find(|x| x["id"] == "a").unwrap()["path"].clone();

    a.send(json!({"type": "inspect", "frame": f1, "node": div_a, "reqId": 3}));
    let i = a.wait_text("inspected", Duration::from_secs(10));
    let ins = &i["inspection"];
    assert_eq!((ins["tag"].as_str(), ins["id"].as_str()), (Some("div"), Some("a")));
    assert_eq!(ins["boxes"]["border_box"]["w"], 100.0);
    assert!(ins["computed"].as_array().unwrap().iter().any(|c| c["name"] == "background-color"));
    let rule = ins["rules"].as_array().unwrap().iter().find(|r| r["selector"] == "#a").expect("the #a rule matched");
    assert!(rule["declarations"].as_array().unwrap().iter().any(|d| d["name"] == "background" || d["name"] == "background-color"));
    assert_eq!(rule["sheet"], "<style> #0", "an inline <style> has no file, so no line");
    assert_eq!(i["target"]["id"], "a");

    // hitTest, then select by pixel: the selection goes to every client with the element's box in every frame.
    a.send(json!({"type": "hitTest", "frame": f1, "x": 50, "y": 50}));
    assert_eq!(a.wait_text("hit", Duration::from_secs(10))["hit"]["id"], "a");
    a.send(json!({"type": "select", "frame": f1, "x": 50.0, "y": 50.0, "reqId": 4}));
    let sel = a.wait_text("selected", Duration::from_secs(10));
    assert_eq!(sel["target"]["id"], "a");
    assert_eq!(sel["rects"][f1.to_string()], json!([20.0, 20.0, 100.0, 60.0]));
    assert_eq!(sel["rects"][f2.to_string()], json!([20.0, 20.0, 100.0, 60.0]));
    let ev = event(&mut b, "selectionChanged");
    assert_eq!(ev["path"], div_a);
    assert_eq!(event(&mut c, "selectionChanged")["path"], div_a);
    // A client connecting later is told the selection too, and select with a node and no pixel works.
    a.send(json!({"type": "select", "frame": f1, "node": null}));
    assert!(event(&mut b, "selectionChanged")["path"].is_null());
    a.send(json!({"type": "select", "frame": f2, "node": div_a}));
    assert_eq!(event(&mut b, "selectionChanged")["target"]["id"], "a");
    d.shutdown();
}

#[test]
fn edits_preview_on_every_frame_undo_and_save_to_the_source_file() {
    let (proj, page) = project();
    let (d, _dir) = start();
    let mut a = connect(&d);
    let mut b = connect(&d);
    let url = format!("http://127.0.0.1:{page}/");
    // Nothing to save before a project is open: said in plain words.
    a.send(json!({"type": "commitEdits"}));
    assert!(a.wait_text("committed", Duration::from_secs(5))["error"].as_str().unwrap().contains("Open a project"));
    a.send(json!({"type": "project.open", "path": proj.path, "devUrl": url}));
    a.wait_text("project", Duration::from_secs(3));
    let f1 = open_frame(&mut a, &url, 400, 400, 1);
    let f2 = open_frame(&mut a, &url, 500, 400, 1);
    a.send(json!({"type": "select", "frame": f1, "x": 50.0, "y": 50.0}));
    let target = a.wait_text("selected", Duration::from_secs(10))["target"].clone();
    // Drain what b got so far, so its next events are the edit's.
    while b.next(Duration::from_millis(300)).is_some() {}
    a.send(json!({"type": "edit", "id": 11, "intents": [{"type": "set_style", "target": target, "property": "background-color", "value": "rgb(255, 0, 0)"}]}));
    let done = a.wait_text("editDone", Duration::from_secs(10));
    assert_eq!((done["canUndo"].as_bool(), done["canRedo"].as_bool(), done["pending"].as_u64()), (Some(true), Some(false), Some(1)));
    let frames: Vec<u64> = done["frames"].as_array().unwrap().iter().map(|f| f[0].as_u64().unwrap()).collect();
    assert!(frames.contains(&f1) && frames.contains(&f2), "preview on all frames: {done}");
    let applied = b.wait_text("editApplied", Duration::from_secs(10));
    assert_eq!((applied["kind"].as_str(), applied["id"].as_u64(), applied["pending"].as_u64()), (Some("edit"), Some(11), Some(1)));
    // Both frames repaint, tagged with the edit.
    let mut seen = std::collections::HashSet::new();
    let t = Instant::now();
    while seen.len() < 2 && t.elapsed() < Duration::from_secs(10) {
        if let Some(In::Bin(m)) = a.next(Duration::from_millis(200)) {
            a.ack(&m);
            let (h, _) = proto::parse(&m).unwrap();
            if h.tag == 11 {
                seen.insert(h.frame);
            }
        }
    }
    assert_eq!(seen.len(), 2, "an edit's pixels arrive for both frames");

    a.send(json!({"type": "undo", "id": 12}));
    a.wait_text("undone", Duration::from_secs(10));
    let u = b.wait_text("editApplied", Duration::from_secs(10));
    assert_eq!((u["kind"].as_str(), u["canUndo"].as_bool(), u["canRedo"].as_bool()), (Some("undo"), Some(false), Some(true)));
    a.send(json!({"type": "redo", "id": 13}));
    a.wait_text("redone", Duration::from_secs(10));
    assert_eq!(b.wait_text("editApplied", Duration::from_secs(10))["kind"], "redo");

    // Save to source: the file changes, minimally, and every client hears of it.
    a.send(json!({"type": "commitEdits", "timeoutMs": 5000, "reqId": 9}));
    let c = a.wait_text("committed", Duration::from_secs(30));
    assert!(c["error"].is_null(), "{c}");
    assert_eq!(c["written"], json!(["index.html"]), "{c}");
    let now = std::fs::read_to_string(proj.path.join("index.html")).unwrap();
    assert_ne!(now, PROJECT_HTML);
    assert!(now.contains("rgb(255, 0, 0)") || now.contains("#ff0000") || now.contains("red"), "{now}");
    let changed = now.lines().zip(PROJECT_HTML.lines()).filter(|(x, y)| x != y).count();
    assert_eq!(changed, 1, "a one-line diff:\n{now}");
    assert!(c["summary"].as_str().unwrap().starts_with("Saved to index.html"));
    assert!(c["diffs"][0]["diff"].as_str().unwrap().contains("-#a"), "{c}");
    assert_eq!(b.wait_text("hmrReloaded", Duration::from_secs(10))["source"], "commit");
    d.shutdown();
}

#[test]
fn frames_marked_keep_outlive_their_connection() {
    let page = serve_page();
    let (d, _dir) = start();
    let url = format!("http://127.0.0.1:{page}/");
    let mut a = connect(&d);
    let kept = open_frame(&mut a, &url, 200, 200, 1);
    a.send(json!({"type": "openFrame", "url": url, "width": 100, "height": 100, "dpr": 1}));
    let temp = a.wait_text("opened", Duration::from_secs(20))["frame"].as_u64().unwrap();
    drop(a);
    std::thread::sleep(Duration::from_millis(500));
    let mut b = Ws::connect(d.port, "/ws?token=sekrit", None).unwrap();
    b.send(json!({"type": "hello"}));
    let w = b.wait_text("welcome", Duration::from_secs(3));
    assert_eq!(w["frames"], json!([kept]), "the unkept frame {temp} died with its connection");
    b.send(json!({"type": "subscribe", "frame": kept}));
    b.wait_text("subscribed", Duration::from_secs(3));
    let (h, _, _) = b.wait_pixels(Duration::from_secs(10));
    assert_eq!(h.frame as u64, kept);
    b.send(json!({"type": "navigate", "url": url}));
    b.wait_text("navigated", Duration::from_secs(3));
    d.shutdown();
}

#[test]
fn default_encoding_is_rle_at_dpr_two_and_raw_for_small_tiles_at_one() {
    let page = serve_page();
    let (d, _dir) = start();
    let url = format!("http://127.0.0.1:{page}/");
    let mut ws = connect(&d);
    ws.send(json!({"type": "config", "tile": 16}));
    ws.wait_text("configured", Duration::from_secs(3));
    // dpr 2: every tile is rle, however small.
    ws.send(json!({"type": "openFrame", "url": url, "width": 100, "height": 100, "dpr": 2}));
    ws.wait_text("opened", Duration::from_secs(20));
    let encs = |ws: &mut Ws| loop {
        if let Some(In::Bin(b)) = ws.next(Duration::from_millis(500)) {
            ws.ack(&b);
            let (_, tiles) = proto::parse(&b).unwrap();
            return tiles.iter().map(|t| t.enc).collect::<Vec<_>>();
        }
    };
    assert!(encs(&mut ws).iter().all(|e| *e == Encoding::Rle));
    // dpr 1 with 16 px tiles: raw.
    ws.send(json!({"type": "openFrame", "url": url, "width": 100, "height": 100, "dpr": 1}));
    ws.wait_text("opened", Duration::from_secs(20));
    loop {
        let e = encs(&mut ws);
        if e.iter().all(|e| *e == Encoding::Raw) {
            break;
        }
    }
    d.shutdown();
}
