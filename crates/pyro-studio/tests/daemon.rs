//! space-daemon over a real loopback socket: auth refusals, CORS, and a first full frame followed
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
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!("space-daemon-test-{}-{}-{n}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
    // No Origin counts as the desktop app (it strips the header): a wrong token is told to pair.
    ws.send(json!({"type": "hello", "token": "nope"}));
    ws.wait_text("needsPairing", Duration::from_secs(3));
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
fn idle_exit_counts_from_the_last_client_and_never_fires_while_one_is_connected() {
    let dir = tempdir::Dir::new();
    let d = Daemon::start(Config { port: 0, data_dir: dir.path.clone(), token: Some("sekrit".into()), idle_exit: Some(Duration::from_millis(1500)), ..Config::default() }).unwrap();
    assert!(!d.idle_expired(), "the timer starts at the start, not at zero");
    // A health probe is not a client.
    let _ = http(d.port, &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", d.port));
    let mut ws = connect(&d);
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!d.idle_expired(), "a connected client keeps it alive");
    ws.send(json!({"type": "ping"}));
    drop(ws);
    let t = Instant::now();
    while !d.idle_expired() {
        assert!(t.elapsed() < Duration::from_secs(10), "idle never expired after the client left");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(t.elapsed() >= Duration::from_millis(1000), "expired too early: {:?}", t.elapsed());
    d.shutdown();
}

#[test]
fn without_idle_exit_it_never_expires() {
    let (d, _dir) = start();
    std::thread::sleep(Duration::from_millis(800));
    assert!(!d.idle_expired());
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

// ---- States ---------------------------------------------------------------------------------

/// A page whose #a is green when `/api/items` has items, red when it has none, blue when it fails.
const STATES_HTML: &str = r#"<!doctype html><meta charset=utf-8><title>t</title>
<style>body{margin:0;background:#fff}#a{position:absolute;left:20px;top:20px;width:100px;height:60px;background:#888}</style>
<div id=a>A</div>
<script>fetch('/api/items').then(r=>r.json()).then(i=>{document.getElementById('a').style.background=i.length?'#00ff00':'#ff0000'}).catch(()=>{document.getElementById('a').style.background='#0000ff'})</script>
"#;

/// A fixture app: the page above at every path but `/api/items`, which has three items.
fn states_app() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut b = [0u8; 4096];
                let n = s.read(&mut b).unwrap_or(0);
                let req = String::from_utf8_lossy(&b[..n]).into_owned();
                let (ctype, body) = if req.split_whitespace().nth(1).is_some_and(|p| p.starts_with("/api/items")) { ("application/json", "[1,2,3]") } else { ("text/html; charset=utf-8", STATES_HTML) };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

fn start_with_states(pyro: Option<std::path::PathBuf>) -> (Daemon, tempdir::Dir, tempdir::Dir, String) {
    let dir = tempdir::Dir::new();
    let proj = tempdir::Dir::new();
    let url = format!("http://127.0.0.1:{}/", states_app());
    let d = Daemon::start(Config { port: 0, data_dir: dir.path.clone(), token: Some("sekrit".into()), pyro, ..Config::default() }).unwrap();
    (d, dir, proj, url)
}

fn request(ws: &mut Ws, v: Value, reply: &str, timeout: Duration) -> Value {
    ws.send(v);
    ws.wait_text(reply, timeout)
}

#[test]
fn states_crud_reaches_every_client_and_needs_a_project() {
    let (d, _dir, proj, url) = start_with_states(None);
    let mut a = connect(&d);
    let mut b = connect(&d);
    a.send(json!({"type": "states.list"}));
    assert!(a.wait_text_or_error("error").contains("Open a project"), "no project, no States");
    a.send(json!({"type": "project.open", "path": proj.path, "devUrl": url, "reqId": 1}));
    a.wait_text("project", Duration::from_secs(3));

    let l = request(&mut a, json!({"type": "states.list", "reqId": 2}), "states.list", Duration::from_secs(5));
    assert_eq!(l["states"], json!([]));
    assert_eq!(l["server"]["phase"], "stopped", "the fork server starts with the first build, not before");
    assert_eq!(l["server"]["appUrl"], url);

    let c = request(&mut a, json!({"type": "states.create", "name": "Empty list", "reqId": 3}), "states.created", Duration::from_secs(5));
    assert_eq!((c["state"]["id"].as_str(), c["state"]["name"].as_str()), (Some("empty-list"), Some("Empty list")));
    // Every client hears of it, with the whole list.
    let ev = b.wait_text("states.changed", Duration::from_secs(5));
    assert_eq!(ev["ids"], json!(["empty-list"]));
    assert_eq!(ev["states"][0]["name"], "Empty list");
    // The file is where the core keeps States.
    assert!(proj.path.join(".pyro-studio/states/empty-list.json").is_file());

    // A derived State, a rename (the id stays), a duplicate, an update.
    let d2 = request(&mut a, json!({"type": "states.create", "name": "Empty, signed out", "base": "empty-list"}), "states.created", Duration::from_secs(5));
    assert_eq!(d2["state"]["base"], "empty-list");
    let r = request(&mut a, json!({"type": "states.rename", "id": "empty-list", "name": "No items"}), "states.renamed", Duration::from_secs(5));
    assert_eq!((r["state"]["id"].as_str(), r["state"]["name"].as_str()), (Some("empty-list"), Some("No items")));
    let dup = request(&mut a, json!({"type": "states.duplicate", "id": "empty-list", "name": "No items copy"}), "states.duplicated", Duration::from_secs(5));
    assert_eq!(dup["state"]["id"], "no-items-copy");
    let g = request(&mut a, json!({"type": "states.get", "id": "empty-list"}), "states.state", Duration::from_secs(5));
    let mut st = g["state"].clone();
    st["network"] = json!([{"match": {"method": "GET", "url": "/api/items"}, "respond": {"status": 200, "json": []}}]);
    let u = request(&mut a, json!({"type": "states.update", "state": st}), "states.updated", Duration::from_secs(5));
    assert_eq!(u["state"]["mocks"], 1);
    let resolved = request(&mut a, json!({"type": "states.get", "id": "empty-signed-out", "resolved": true}), "states.state", Duration::from_secs(5));
    assert_eq!(resolved["state"]["network"].as_array().map(Vec::len), Some(1), "a derived State resolves with its base's mock");

    // Refusals are plain sentences.
    a.send(json!({"type": "states.rename", "id": "nope", "name": "x"}));
    assert!(a.wait_text_or_error("error").contains("nope"));
    a.send(json!({"type": "states.update", "state": {"id": 5}}));
    assert!(a.wait_text_or_error("error").contains("not a State"));
    a.send(json!({"type": "states.show", "frame": 4242, "state": "empty-list"}));
    assert!(a.wait_text_or_error("error").contains("no such frame"));

    let del = request(&mut a, json!({"type": "states.delete", "id": "no-items-copy"}), "states.deleted", Duration::from_secs(5));
    assert_eq!(del["frames"], json!([]));
    let l = request(&mut a, json!({"type": "states.list"}), "states.list", Duration::from_secs(5));
    let ids: Vec<&str> = l["states"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["empty-signed-out", "empty-list"], "by name");
    assert!(!proj.path.join(".pyro-studio/states/no-items-copy.json").exists());
    // A change on disk by someone else (git, an agent) is noticed and announced.
    std::fs::remove_file(proj.path.join(".pyro-studio/states/empty-signed-out.json")).unwrap();
    // (b's queue still holds the earlier changes: skip to the one without it.)
    let t = Instant::now();
    loop {
        let ch = b.wait_text("states.changed", Duration::from_secs(10));
        if ch["states"].as_array().unwrap().iter().all(|s| s["id"] != "empty-signed-out") {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(15), "a change on disk was never announced");
    }
    d.shutdown();
}

/// The next `kind` text, or the next error's message: a page that is still loading may refuse a question.
fn answer(ws: &mut Ws, kind: &str) -> Result<Value, String> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        match ws.next(Duration::from_millis(200)) {
            Some(In::Text(v)) if v["type"] == kind => return Ok(v),
            Some(In::Text(v)) if v["type"] == "error" => return Err(v["message"].as_str().unwrap_or("").to_string()),
            Some(In::Bin(b)) => ws.ack(&b),
            _ => {}
        }
    }
    Err(format!("no {kind}"))
}

fn inspected_background(ws: &mut Ws, frame: u64) -> Result<String, String> {
    ws.send(json!({"type": "layers", "frame": frame}));
    let l = answer(ws, "layersList")?;
    let path = l["layers"].as_array().unwrap().iter().find(|x| x["id"] == "a").ok_or("no #a yet")?["path"].clone();
    ws.send(json!({"type": "inspect", "frame": frame, "node": path}));
    let i = answer(ws, "inspected")?;
    Ok(i["inspection"]["computed"].as_array().unwrap().iter().find(|c| c["name"] == "background-color").unwrap()["value"].as_str().unwrap().to_string())
}

/// Waits for the page's script to have coloured #a (it fetches first).
fn settled_background(ws: &mut Ws, frame: u64, want: &str) -> String {
    let t = Instant::now();
    loop {
        let bg = inspected_background(ws, frame);
        if bg.as_deref() == Ok(want) || t.elapsed() > Duration::from_secs(30) {
            return bg.unwrap_or_else(|e| format!("error: {e}"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_frame_shows_a_state_and_hover_select_inspect_and_edits_work_on_it() {
    let Ok(pyro) = pyro_studio::states::server::find_pyro() else {
        eprintln!("no pyro binary (cargo build --profile test-fast -p pyro, or PYRO_BIN): skipped");
        return;
    };
    let (d, _dir, proj, url) = start_with_states(Some(pyro));
    let mut a = connect(&d);
    let mut b = connect(&d);
    a.send(json!({"type": "project.open", "path": proj.path, "devUrl": url}));
    a.wait_text("project", Duration::from_secs(3));
    request(&mut a, json!({"type": "states.create", "name": "Empty list"}), "states.created", Duration::from_secs(5));
    let mut st = request(&mut a, json!({"type": "states.get", "id": "empty-list"}), "states.state", Duration::from_secs(5))["state"].clone();
    st["network"] = json!([{"match": {"method": "GET", "url": "/api/items"}, "respond": {"status": 200, "json": []}}]);
    request(&mut a, json!({"type": "states.update", "state": st}), "states.updated", Duration::from_secs(5));

    let live = open_frame(&mut a, &url, 400, 300, 1);
    assert_eq!(settled_background(&mut a, live, "rgb(0, 255, 0)"), "rgb(0, 255, 0)", "the live page has items");
    while b.next(Duration::from_millis(200)).is_some() {}

    // Show the State in that frame: it is built (the fork server starts), forked, and replaces the live frame.
    let shown = request(&mut a, json!({"type": "states.show", "frame": live, "state": "empty-list", "reqId": 7}), "states.shown", Duration::from_secs(120));
    let sf = shown["frame"].as_u64().unwrap();
    assert!(sf >= 1_000_000, "State frames have ids of their own: {shown}");
    assert_eq!((shown["oldFrame"].as_u64(), shown["cssWidth"].as_u64(), shown["cssHeight"].as_u64()), (Some(live), Some(400), Some(300)));
    let fc = b.wait_text("framesChanged", Duration::from_secs(10));
    assert_eq!(fc["replaced"], json!([[live, sf]]));
    let infos = fc["frameInfos"].as_array().unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!((infos[0]["frame"].as_u64(), infos[0]["state"].as_str(), infos[0]["keep"].as_bool()), (Some(sf), Some("empty-list"), Some(true)));
    // Its pixels arrive like any frame's, to a client that subscribes.
    a.wait_pixels(Duration::from_secs(30));
    b.send(json!({"type": "subscribe", "frame": sf}));
    b.wait_text("subscribed", Duration::from_secs(5));
    assert_eq!(b.wait_pixels(Duration::from_secs(30)).0.frame as u64, sf);
    let l = request(&mut a, json!({"type": "states.list"}), "states.list", Duration::from_secs(5));
    assert_eq!(l["frames"], json!([{"frame": sf, "state": "empty-list"}]));
    assert_eq!(l["statuses"][0]["phase"], "ready");
    assert_eq!(l["server"]["phase"], "running");

    // The State's mock took effect: the page shows no items.
    assert_eq!(settled_background(&mut a, sf, "rgb(255, 0, 0)"), "rgb(255, 0, 0)", "the State answers /api/items with []");
    // Hover, select and inspect on it.
    a.send(json!({"type": "hitTest", "frame": sf, "x": 50, "y": 50}));
    let hit = a.wait_text("hit", Duration::from_secs(10));
    assert_eq!(hit["hit"]["id"], "a");
    a.send(json!({"type": "select", "frame": sf, "x": 50.0, "y": 50.0}));
    let sel = a.wait_text("selected", Duration::from_secs(10));
    assert_eq!(sel["target"]["id"], "a");
    assert_eq!(sel["rects"][sf.to_string()], json!([20.0, 20.0, 100.0, 60.0]));
    // An edit previews on the State frame, undo takes it back.
    a.send(json!({"type": "edit", "id": 21, "intents": [{"type": "set_style", "target": sel["target"], "property": "background-color", "value": "rgb(1, 2, 3)"}]}));
    let done = a.wait_text("editDone", Duration::from_secs(20));
    assert!(done["frames"].as_array().unwrap().iter().any(|f| f[0].as_u64() == Some(sf) && f[1].as_u64().unwrap_or(0) > 0), "{done}");
    assert_eq!(settled_background(&mut a, sf, "rgb(1, 2, 3)"), "rgb(1, 2, 3)");
    a.send(json!({"type": "undo", "id": 22}));
    a.wait_text("undone", Duration::from_secs(20));
    assert_eq!(settled_background(&mut a, sf, "rgb(255, 0, 0)"), "rgb(255, 0, 0)");
    // Input reaches the page: a click is an interaction, and Reset to state works.
    a.send(json!({"type": "input", "frame": sf, "kind": "down", "x": 50.0, "y": 50.0}));
    a.send(json!({"type": "input", "frame": sf, "kind": "up", "x": 50.0, "y": 50.0}));
    a.send(json!({"type": "states.reset", "frame": sf, "reqId": 30}));
    assert_eq!(a.wait_text("states.resetDone", Duration::from_secs(60))["frame"].as_u64(), Some(sf));

    // Back to the live page, then onto the State again.
    let back = request(&mut a, json!({"type": "states.show", "frame": sf, "state": null}), "states.shown", Duration::from_secs(60));
    let lf = back["frame"].as_u64().unwrap();
    assert!(lf < 1_000_000 && back["state"].is_null(), "{back}");
    assert_eq!(settled_background(&mut a, lf, "rgb(0, 255, 0)"), "rgb(0, 255, 0)");
    let again = request(&mut a, json!({"type": "states.show", "frame": lf, "state": "empty-list"}), "states.shown", Duration::from_secs(120));
    let sf2 = again["frame"].as_u64().unwrap();
    // Deleting the State sends the frame back to the live page.
    let del = request(&mut a, json!({"type": "states.delete", "id": "empty-list"}), "states.deleted", Duration::from_secs(10));
    assert_eq!(del["frames"], json!([sf2]));
    let t = Instant::now();
    let infos = loop {
        let fc = a.wait_text("framesChanged", Duration::from_secs(60));
        let infos = fc["frameInfos"].clone();
        if infos[0]["state"].is_null() || t.elapsed() > Duration::from_secs(60) {
            break infos;
        }
    };
    assert!(infos[0]["state"].is_null() && infos[0]["frame"].as_u64().unwrap() < 1_000_000, "{infos}");
    // A State that does not exist is refused in plain words.
    a.send(json!({"type": "states.show", "frame": infos[0]["frame"], "state": "gone"}));
    assert!(a.wait_text_or_error("error").contains("no State"));
    d.shutdown();
}

// ---------------------------------------------------------------- service: install, code, dialog, projects

mod service_tests {
    use super::*;
    use pyro_studio::daemon::service::{self, Launchctl, Options, PairingPrompt, PromptGate};
    use std::sync::{Arc, Mutex};

    /// A launchctl that remembers what it was asked and pretends to load and unload.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<Vec<String>>>,
        loaded: Mutex<bool>,
    }
    impl Launchctl for Fake {
        fn run(&self, args: &[String]) -> Result<(i32, String), String> {
            self.calls.lock().unwrap().push(args.to_vec());
            let mut loaded = self.loaded.lock().unwrap();
            Ok(match args[0].as_str() {
                "bootout" if *loaded => {
                    *loaded = false;
                    (0, String::new())
                }
                "bootout" => (113, "Could not find service".into()),
                "bootstrap" => {
                    *loaded = true;
                    (0, String::new())
                }
                "print" => (if *loaded { 0 } else { 113 }, String::new()),
                _ => (1, "unexpected".into()),
            })
        }
    }

    fn opts(root: &std::path::Path) -> Options {
        Options {
            data_dir: root.join("data"),
            port: 47655,
            launch_agents_dir: root.join("LaunchAgents"),
            pyro: Some("/opt/pyro/bin/pyro".into()),
            allow_origins: vec![],
            launchctl: true,
            uid: 501,
            source_exe: std::env::current_exe().unwrap(),
        }
    }

    #[test]
    fn install_writes_the_plist_and_the_binary_and_is_idempotent() {
        let root = tempdir::Dir::new();
        let o = opts(&root.path);
        let lc = Fake::default();
        let said = service::install(&o, &lc).unwrap();
        assert!(said.iter().any(|l| l.starts_with("copied the binary")), "{said:?}");
        let bin = o.data_dir.join("bin/space-daemon");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&bin).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::metadata(&bin).unwrap().len(), std::fs::metadata(&o.source_exe).unwrap().len());
        assert!(o.data_dir.join("logs").is_dir());
        let plist_path = root.path.join("LaunchAgents/com.povio.pyro-space.plist");
        assert_eq!(o.plist_path(), plist_path);
        let text = std::fs::read_to_string(&plist_path).unwrap();
        let expect = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.povio.pyro-space</string>
    <key>ProgramArguments</key>
    <array>
        <string>{d}/bin/space-daemon</string>
        <string>--data-dir</string>
        <string>{d}</string>
        <string>--port</string>
        <string>47655</string>
        <string>--pairing-prompt</string>
        <string>--pyro</string>
        <string>/opt/pyro/bin/pyro</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>5</integer>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>
    <key>StandardOutPath</key>
    <string>{d}/logs/daemon.log</string>
    <key>StandardErrorPath</key>
    <string>{d}/logs/daemon.log</string>
</dict>
</plist>
"#,
            d = o.data_dir.display()
        );
        assert_eq!(text, expect);
        // First install: nothing to unload (bootout fails quietly), then bootstrap into the user's gui domain.
        let calls = lc.calls.lock().unwrap().clone();
        assert_eq!(calls[0], ["bootout", "gui/501/com.povio.pyro-space"]);
        assert_eq!(calls[1], vec!["bootstrap".to_string(), "gui/501".to_string(), plist_path.to_string_lossy().into_owned()]);
        // Again (an upgrade): same files, the loaded agent is unloaded first, then loaded.
        let said = service::install(&o, &lc).unwrap();
        assert!(said.iter().any(|l| l.starts_with("plist already up to date")), "{said:?}");
        assert!(said.iter().any(|l| l.starts_with("unloaded")), "{said:?}");
        assert_eq!(std::fs::read_to_string(&plist_path).unwrap(), expect);
        assert!(*lc.loaded.lock().unwrap());
        let st = service::status(&o, &lc);
        assert_eq!((st.installed, st.loaded, st.answering), (true, Some(true), false));
        // Uninstall: unloaded, plist gone, data kept.
        let said = service::uninstall(&o, &lc).unwrap();
        assert!(said[0].starts_with("unloaded"), "{said:?}");
        assert!(!plist_path.exists() && bin.exists() && o.data_dir.join("logs").is_dir());
        assert!(!*lc.loaded.lock().unwrap());
        let said = service::uninstall(&o, &lc).unwrap();
        assert!(said[0].contains("was not loaded"), "{said:?}");
        assert_eq!(service::status(&o, &lc).installed, false);
    }

    #[test]
    fn install_from_the_installed_binary_does_not_copy_onto_itself() {
        let root = tempdir::Dir::new();
        let mut o = opts(&root.path);
        o.launchctl = false;
        service::install(&o, &Fake::default()).unwrap();
        o.source_exe = o.installed_binary();
        let said = service::install(&o, &Fake::default()).unwrap();
        assert!(said[0].starts_with("binary already at"), "{said:?}");
        assert!(said.iter().any(|l| l.contains("--no-launchctl")));
    }

    #[test]
    fn the_binary_runs_the_subcommands_against_temp_dirs() {
        let root = tempdir::Dir::new();
        let exe = env!("CARGO_BIN_EXE_space-daemon");
        let flags = |sub: &str| {
            let mut c = std::process::Command::new(exe);
            c.args([sub, "--data-dir"]).arg(root.path.join("d")).arg("--launch-agents-dir").arg(root.path.join("la")).args(["--port", "47656", "--no-launchctl"]);
            c
        };
        let out = flags("install").args(["--pyro", "/x/pyro"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(root.path.join("d/bin/space-daemon").is_file());
        let plist = std::fs::read_to_string(root.path.join("la/com.povio.pyro-space.plist")).unwrap();
        assert!(plist.contains("--pairing-prompt") && plist.contains("/x/pyro"));
        let out = flags("status").output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("installed: yes") && text.contains("answering on 127.0.0.1:47656: no"), "{text}");
        assert_eq!(out.status.code(), Some(1), "status exits 1 while nothing answers");
        let out = flags("code").output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("not running"));
        let out = flags("bogus-flag-test").output().unwrap();
        assert_ne!(out.status.code(), Some(0), "an unknown subcommand is not run as a daemon");
        let out = flags("uninstall").output().unwrap();
        assert!(out.status.success());
        assert!(!root.path.join("la/com.povio.pyro-space.plist").exists());
        let out = flags("install").arg("--bogus").output().unwrap();
        assert_eq!(out.status.code(), Some(2));
    }

    #[test]
    fn code_is_the_live_pairing_code_and_never_on_health() {
        let (d, dir) = start();
        let port = d.port;
        let cli = |sub: &str| service::run_cli(sub, &["--data-dir".into(), dir.path.to_string_lossy().into_owned(), "--port".into(), port.to_string(), "--no-launchctl".into()], &Fake::default(), &std::env::current_exe().unwrap());
        let (c, text) = cli("code");
        assert_eq!((c, text.trim()), (0, d.pairing_code().as_str()));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.path.join("pairing-code")).unwrap().permissions().mode() & 0o777, 0o600);
        // status sees the service answer, and /health carries no code.
        let (c, text) = cli("status");
        assert_eq!(c, 0, "{text}");
        assert!(text.contains("answering on") && text.contains(": yes"));
        let health = http(d.port, "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: t3code://app\r\n\r\n");
        assert!(!health.contains(&d.pairing_code()));
        // A rotation (five wrong codes) rewrites the file.
        let before = d.pairing_code();
        let mut ws = Ws::connect(d.port, "/ws", Some("http://localhost:5733")).unwrap();
        for _ in 0..5 {
            ws.send(json!({"type": "pair", "code": "AAAAAA"}));
            ws.wait_text("pairFailed", Duration::from_secs(3));
        }
        let (_, text) = cli("code");
        assert_eq!(text.trim(), d.pairing_code());
        assert_ne!(text.trim(), before);
        d.shutdown();
        assert_eq!(cli("code").0, 1, "no service, no code");
        assert!(!dir.path.join("pairing-code").exists());
    }

    #[test]
    fn a_page_that_asks_gets_the_dialog_once_and_nothing_pops_up_without_the_flag() {
        let shown: Arc<Mutex<Vec<(String, Vec<String>)>>> = Arc::default();
        let rec = shown.clone();
        let prompt = PairingPrompt::osascript(Arc::new(move |prog, args| rec.lock().unwrap().push((prog.to_string(), args.to_vec()))));
        let dir = tempdir::Dir::new();
        let d = Daemon::start(Config {
            port: 0,
            data_dir: dir.path.clone(),
            allow_origins: vec!["http://localhost:5733".into()],
            pairing_prompt: Some(prompt),
            ..Config::default()
        })
        .unwrap();
        let mut ws = Ws::connect(d.port, "/ws", Some("t3code://app")).unwrap();
        ws.send(json!({"type": "hello"}));
        ws.wait_text("needsPairing", Duration::from_secs(3));
        ws.send(json!({"type": "pair.request", "reqId": 4}));
        let r = ws.wait_text("pairPrompt", Duration::from_secs(3));
        assert_eq!((r["dialog"].as_bool(), r["shown"].as_bool(), r["reqId"].as_u64()), (Some(true), Some(true), Some(4)));
        let t = Instant::now();
        while shown.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let calls = shown.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "osascript");
        assert_eq!(calls[0].1[0], "-e");
        let script = &calls[0].1[1];
        assert!(script.starts_with("display dialog "), "{script}");
        assert!(script.contains("t3code://app") && script.contains(&format!("Pairing code: {}", d.pairing_code())), "{script}");
        assert!(script.contains("with title \"Pyro Space\"") && script.contains("buttons {\"OK\"}") && script.contains("giving up after 120"), "{script}");
        // Rate limited: a second ask right away starts no second dialog.
        ws.send(json!({"type": "pair.request"}));
        let r = ws.wait_text("pairPrompt", Duration::from_secs(3));
        assert_eq!((r["dialog"].as_bool(), r["shown"].as_bool()), (Some(true), Some(false)));
        assert_eq!(shown.lock().unwrap().len(), 1);
        // The code still pairs, and the lock after five wrong codes stays.
        ws.send(json!({"type": "pair", "code": d.pairing_code()}));
        ws.wait_text("paired", Duration::from_secs(3));
        let mut bad = Ws::connect(d.port, "/ws", Some("t3code://app")).unwrap();
        for _ in 0..5 {
            bad.send(json!({"type": "pair", "code": "AAAAAA"}));
            bad.wait_text("pairFailed", Duration::from_secs(3));
        }
        bad.send(json!({"type": "pair.request"}));
        assert_eq!(bad.wait_text("pairPrompt", Duration::from_secs(3))["shown"], false, "no dialog while pairing is locked");
        bad.send(json!({"type": "pair", "code": d.pairing_code()}));
        assert!(bad.wait_text("pairFailed", Duration::from_secs(3))["retryInMs"].as_u64().unwrap() > 0);
        d.shutdown();

        // Without the flag: dialog false, nothing runs.
        let (d, _dir) = start();
        let mut ws = Ws::connect(d.port, "/ws", Some("http://localhost:5733")).unwrap();
        ws.send(json!({"type": "pair.request"}));
        let r = ws.wait_text("pairPrompt", Duration::from_secs(3));
        assert_eq!((r["dialog"].as_bool(), r["shown"].as_bool()), (Some(false), Some(false)));
        // A client without an Origin is treated as the desktop app, which strips the header.
        let mut ws = Ws::connect(d.port, "/ws", None).unwrap();
        ws.send(json!({"type": "pair.request"}));
        let r = ws.wait_text("pairPrompt", Duration::from_secs(3));
        assert_eq!((r["dialog"].as_bool(), r["shown"].as_bool()), (Some(false), Some(false)));
        // It pairs with the code like the desktop origin, and the token then works without an Origin.
        ws.send(json!({"type": "pair", "code": d.pairing_code()}));
        let token = ws.wait_text("paired", Duration::from_secs(3))["token"].as_str().unwrap().to_string();
        let mut again = Ws::connect(d.port, "/ws", None).unwrap();
        again.send(json!({"type": "hello", "token": token, "reqId": 1}));
        again.wait_text("welcome", Duration::from_secs(3));
        d.shutdown();
    }

    #[test]
    fn the_gate_runs_one_dialog_at_a_time_and_waits_between_them() {
        let gate = PromptGate::default();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let rx = Arc::new(Mutex::new(rx));
        let runs = Arc::new(Mutex::new(0u32));
        let r2 = runs.clone();
        let prompt = PairingPrompt {
            show: Arc::new(move |_, _| {
                *r2.lock().unwrap() += 1;
                let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
            }),
            min_interval: Duration::from_millis(0),
        };
        assert!(gate.request(&prompt, "o", "AAAAAA"));
        assert!(!gate.request(&prompt, "o", "AAAAAA"), "a dialog is still open");
        tx.send(()).unwrap();
        let t = Instant::now();
        while !gate.request(&prompt, "o", "BBBBBB") {
            assert!(t.elapsed() < Duration::from_secs(3), "the gate opens once the dialog was dismissed");
            std::thread::sleep(Duration::from_millis(10));
        }
        let t = Instant::now();
        while *runs.lock().unwrap() < 2 && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*runs.lock().unwrap(), 2);
        tx.send(()).unwrap();
    }

    #[test]
    fn the_dialog_text_escapes_what_it_quotes() {
        let (prog, args) = service::dialog_command("http://x\"; do shell script \"id\"", "ABC234");
        assert_eq!(prog, "osascript");
        assert!(args[1].contains("x\\\"; do shell script \\\"id\\\""), "{}", args[1]);
    }

    #[test]
    fn a_daemon_without_a_project_idles_then_opens_and_switches_projects() {
        let (a_dir, a_page) = project();
        let (b_dir, b_page) = project();
        let (c_dir, _c_page) = project();
        let (d, data) = start();
        assert_eq!(http(d.port, "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").contains("200 OK"), true);
        let mut a = connect(&d);
        let mut b = connect(&d);
        a.send(json!({"type": "project.get"}));
        assert!(a.wait_text("project", Duration::from_secs(3))["project"].is_null());
        a.send(json!({"type": "states.list"}));
        assert!(a.wait_text_or_error("error").contains("Open a project"));
        let (a_url, b_url) = (format!("http://127.0.0.1:{a_page}/"), format!("http://127.0.0.1:{b_page}/"));
        a.send(json!({"type": "project.open", "path": a_dir.path, "devUrl": a_url}));
        let r = a.wait_text("project", Duration::from_secs(5));
        assert_eq!((r["changed"].as_bool(), r["discardedEdits"].as_u64()), (Some(true), Some(0)));
        let f = open_frame(&mut a, &a_url, 400, 400, 1);
        let t = Instant::now();
        loop {
            a.send(json!({"type": "hitTest", "frame": f, "x": 50, "y": 50}));
            if a.wait_text("hit", Duration::from_secs(10))["hit"]["id"] == "a" {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "the page loads");
            std::thread::sleep(Duration::from_millis(100));
        }
        // Opening the same project again (every reconnect of the page does) changes nothing and tells nobody.
        a.send(json!({"type": "project.open", "path": a_dir.path, "devUrl": a_url}));
        assert_eq!(a.wait_text("project", Duration::from_secs(5))["changed"], false);
        a.send(json!({"type": "project.open", "path": a_dir.path}));
        let r = a.wait_text("project", Duration::from_secs(5));
        assert_eq!((r["changed"].as_bool(), r["project"]["devUrl"].as_str()), (Some(false), Some(a_url.as_str())));
        // An unsaved edit and a selection exist...
        a.send(json!({"type": "select", "frame": f, "x": 50.0, "y": 50.0}));
        let target = a.wait_text("selected", Duration::from_secs(10))["target"].clone();
        a.send(json!({"type": "edit", "id": 5, "intents": [{"type": "set_style", "target": target, "property": "background-color", "value": "rgb(255, 0, 0)"}]}));
        assert_eq!(a.wait_text("editDone", Duration::from_secs(10))["pending"], 1);
        while b.next(Duration::from_millis(300)).is_some() {}
        // ...and another project replaces it: edits and undo are discarded, the frame loads the new dev URL.
        a.send(json!({"type": "project.open", "path": b_dir.path, "devUrl": b_url}));
        let r = a.wait_text("project", Duration::from_secs(5));
        assert_eq!((r["changed"].as_bool(), r["discardedEdits"].as_u64()), (Some(true), Some(1)));
        assert_eq!(event(&mut b, "projectChanged")["discardedEdits"], 1);
        let reset = event(&mut b, "editApplied");
        assert_eq!((reset["kind"].as_str(), reset["canUndo"].as_bool(), reset["pending"].as_u64()), (Some("reset"), Some(false), Some(0)));
        let mut c2 = Ws::connect(d.port, "/ws?token=sekrit", None).unwrap();
        c2.send(json!({"type": "hello"}));
        let w = c2.wait_text("welcome", Duration::from_secs(3));
        assert_eq!(w["frameInfos"][0]["url"], b_url);
        assert_eq!((w["canUndo"].as_bool(), w["canRedo"].as_bool()), (Some(false), Some(false)));
        assert!(w["selection"]["path"].is_null());
        a.send(json!({"type": "undo"}));
        // Nothing to undo: no panic, the connection lives.
        a.send(json!({"type": "ping"}));
        a.wait_text("pong", Duration::from_secs(5));
        // A project opened without a dev URL gets the one remembered for its folder.
        a.send(json!({"type": "project.open", "path": a_dir.path}));
        let r = a.wait_text("project", Duration::from_secs(5));
        assert_eq!((r["changed"].as_bool(), r["project"]["devUrl"].as_str()), (Some(true), Some(a_url.as_str())));
        assert!(std::fs::read_to_string(data.path.join("projects.json")).unwrap().contains(&b_url));
        // A folder with no dev URL known closes the live frames: nothing of the old app stays on the board.
        a.send(json!({"type": "project.open", "path": c_dir.path}));
        let r = a.wait_text("project", Duration::from_secs(5));
        assert!(r["project"]["devUrl"].is_null());
        let fc = event(&mut b, "framesChanged");
        assert_eq!(fc["frameInfos"], json!([]));
        d.shutdown();
    }
}

// ───────────────────────────── dev servers: found or started by the service ─────────────────────────────

mod dev {
    use super::*;
    use pyro_studio::daemon::dev::plan_for;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};

    /// A tiny dev server: prints its address in colour among other noise, serves HTML.
    const SERVER_PY: &str = r#"
import http.server, os, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        b = b"<!doctype html><title>fake</title><h1 id=a>fake dev</h1>"
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def log_message(self, *a): pass
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
port = srv.server_address[1]
print("\x1b[2J\x1b[1;1H  \x1b[32mVITE\x1b[0m v9 ready", flush=True)
print("env MARK=%s BROWSER=%s HOME=%s" % (os.environ.get("SPACE_TEST_MARK"), os.environ.get("BROWSER"), "yes" if os.environ.get("HOME") else "no"), flush=True)
print("pid=%d" % os.getpid(), flush=True)
print("  \x1b[32m➜\x1b[0m  \x1b[1mNetwork\x1b[22m: http://192.168.1.20:%d/" % port, flush=True)
print("  \x1b[32m➜\x1b[0m  \x1b[1mLocal\x1b[22m:   \x1b[36mhttp://localhost:\x1b[1m%d\x1b[22m/\x1b[0m" % port, flush=True)
if os.environ.get("MARKER_FILE"):
    open(os.environ["MARKER_FILE"], "w").write("x")
srv.serve_forever()
"#;

    /// A login shell that greets, sets a variable the way an rc file would, and runs the script it is given.
    const SHELL_SH: &str = "#!/bin/sh\necho \"Last login: Mon Dec 14\"\necho \"zsh: you have new mail\"\nshift 3\nexport SPACE_TEST_MARK=from-login-shell\nexec /bin/sh -c \"$1\"\n";

    struct Fixture {
        dir: tempdir::Dir,
        app: PathBuf,
        shell: PathBuf,
    }

    /// A project folder with `package.json` (`scripts`), a lockfile, `node_modules` (so nothing installs) and `server.py`.
    fn fixture(scripts: &str, lock: &str) -> Fixture {
        let dir = tempdir::Dir::new();
        let app = dir.path.join("app");
        std::fs::create_dir_all(app.join("node_modules")).unwrap();
        std::fs::write(app.join("package.json"), format!(r#"{{"name":"fixture","scripts":{scripts}}}"#)).unwrap();
        if !lock.is_empty() {
            std::fs::write(app.join(lock), "").unwrap();
        }
        std::fs::write(app.join("server.py"), SERVER_PY).unwrap();
        let shell = dir.path.join("shell.sh");
        std::fs::write(&shell, SHELL_SH).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        Fixture { dir, app, shell }
    }

    fn daemon(f: &Fixture) -> (Daemon, tempdir::Dir) {
        let data = tempdir::Dir::new();
        let d = Daemon::start(Config { port: 0, data_dir: data.path.clone(), token: Some("sekrit".into()), login_shell: Some(f.shell.clone()), ..Config::default() }).unwrap();
        (d, data)
    }

    fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    fn gone(pid: u32) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) {
            if !alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The next `devServer` event with `status`; every status seen on the way is appended to `seen`.
    fn until(ws: &mut Ws, status: &str, seen: &mut Vec<String>) -> Value {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(40) {
            let v = ws.wait_text("devServer", Duration::from_secs(40));
            let s = v["devServer"]["status"].as_str().unwrap_or("").to_string();
            seen.push(s.clone());
            if s == status {
                return v["devServer"].clone();
            }
        }
        panic!("no devServer {status}; saw {seen:?}");
    }

    fn open(ws: &mut Ws, path: &Path) -> Value {
        ws.send(json!({"type": "project.open", "path": path}));
        ws.wait_text("project", Duration::from_secs(5))
    }

    fn get(url: &str) -> String {
        let hostport = url.trim_start_matches("http://").trim_end_matches('/');
        let (host, port) = hostport.rsplit_once(':').unwrap();
        let host = if host == "localhost" { "127.0.0.1" } else { host };
        http(port.parse().unwrap(), &format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"))
    }

    fn output_pid(ws: &mut Ws) -> u32 {
        ws.send(json!({"type": "devServer.output"}));
        let lines = ws.wait_text("devServerOutput", Duration::from_secs(5))["lines"].clone();
        lines.as_array().unwrap().iter().filter_map(|l| l.as_str()?.strip_prefix("pid=")?.parse().ok()).next().expect("pid line")
    }

    #[test]
    fn the_command_comes_from_the_override_then_t3_json_then_the_lockfiles_package_manager() {
        let cmd = |lock: &str, scripts: &str| {
            let f = fixture(scripts, lock);
            plan_for(&f.app, None).map(|p| (p.command, p.source))
        };
        let scripts = r#"{"dev":"vite","start":"node s.js"}"#;
        assert_eq!(cmd("bun.lock", scripts), Ok(("bun run dev".into(), "package.json")));
        assert_eq!(cmd("bun.lockb", scripts), Ok(("bun run dev".into(), "package.json")));
        assert_eq!(cmd("pnpm-lock.yaml", scripts), Ok(("pnpm run dev".into(), "package.json")));
        assert_eq!(cmd("yarn.lock", scripts), Ok(("yarn dev".into(), "package.json")));
        assert_eq!(cmd("package-lock.json", scripts), Ok(("npm run dev".into(), "package.json")));
        assert_eq!(cmd("", scripts), Ok(("npm run dev".into(), "package.json")));
        // dev, then start, then serve.
        assert_eq!(cmd("pnpm-lock.yaml", r#"{"start":"x","serve":"y"}"#), Ok(("pnpm run start".into(), "package.json")));
        assert_eq!(cmd("", r#"{"serve":"y","build":"z"}"#), Ok(("npm run serve".into(), "package.json")));
        let err = cmd("", r#"{"build":"z"}"#).unwrap_err();
        assert!(err.contains("Enter the command"), "{err}");
        // An explicit override wins over everything.
        let f = fixture(scripts, "bun.lock");
        let p = plan_for(&f.app, Some("  make serve ")).unwrap();
        assert_eq!((p.command.as_str(), p.source), ("make serve", "override"));
        // t3.json: a script with a preview URL, else one named like a dev server; setup/build scripts never.
        std::fs::write(f.app.join("t3.json"), r#"{"scripts":[{"name":"Install","command":"bun i","runOnWorktreeCreate":true},{"name":"Build","command":"bun run build"},{"name":"Dev server","command":"bun run web"}]}"#).unwrap();
        let p = plan_for(&f.app, None).unwrap();
        assert_eq!((p.command.as_str(), p.source), ("bun run web", "t3.json"));
        std::fs::write(f.app.join("t3.json"), r#"{"scripts":[{"name":"Open app","command":"make up","previewUrl":"http://localhost:4000"},{"name":"Dev","command":"x"}]}"#).unwrap();
        assert_eq!(plan_for(&f.app, None).unwrap().command, "make up");
        std::fs::write(f.app.join("t3.json"), r#"{"scripts":[{"name":"Test","command":"bun test"}]}"#).unwrap();
        assert_eq!(plan_for(&f.app, None).unwrap().source, "package.json");
    }

    #[test]
    fn a_monorepo_runs_its_one_obvious_app_or_says_to_choose() {
        let dir = tempdir::Dir::new();
        let root = dir.path.join("repo");
        let mk = |rel: &str, scripts: &str| {
            let d = root.join(rel);
            std::fs::create_dir_all(d.join("node_modules")).unwrap();
            std::fs::write(d.join("package.json"), format!(r#"{{"scripts":{scripts}}}"#)).unwrap();
            d
        };
        mk("", r#"{"build":"turbo build"}"#);
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(root.join("pnpm-workspace.yaml"), "packages:\n  - apps/*\n").unwrap();
        mk("packages/ui", r#"{"build":"tsc"}"#);
        let web = mk("apps/web", r#"{"dev":"vite"}"#);
        let p = plan_for(&root, None).unwrap();
        assert_eq!((p.command.as_str(), p.source, p.cwd.clone()), ("pnpm run dev", "workspace", web.clone()));
        mk("apps/docs", r#"{"dev":"astro dev"}"#);
        let err = plan_for(&root, None).unwrap_err();
        assert!(err.contains("apps/docs") && err.contains("apps/web") && err.contains("several"), "{err}");
    }

    #[test]
    fn a_dev_server_is_started_in_the_login_environment_and_its_address_read_from_noisy_output() {
        let f = fixture(r#"{"dev":"python3 server.py"}"#, "pnpm-lock.yaml");
        // The lockfile says pnpm, which is not necessarily installed: the saved command stands in, the choice is asserted above.
        let (d, data) = daemon(&f);
        let mut a = connect(&d);
        let mut b = connect(&d);
        let r = open(&mut a, &f.app);
        assert!(r["project"]["devUrl"].is_null(), "the reply does not wait for the server");
        assert_eq!(r["project"]["devServer"]["status"], "searching");
        let mut seen = Vec::new();
        a.send(json!({"type": "devServer.setCommand", "command": "python3 server.py"}));
        let ready = until(&mut a, "ready", &mut seen);
        assert!(seen.contains(&"starting".to_string()), "{seen:?}");
        assert_eq!((ready["how"].as_str(), ready["command"].as_str(), ready["source"].as_str()), (Some("started"), Some("python3 server.py"), Some("override")));
        let url = ready["url"].as_str().unwrap().to_string();
        assert!(url.starts_with("http://localhost:") && url.ends_with('/') && !url.contains("192.168") && !url.contains('\u{1b}'), "{url}");
        assert!(get(&url).contains("fake dev"));
        // Another connection hears it too, and the project carries the address.
        let ev = until(&mut b, "ready", &mut Vec::new());
        assert_eq!(ev["url"], url.as_str());
        a.send(json!({"type": "project.get"}));
        let p = a.wait_text("project", Duration::from_secs(5));
        assert_eq!((p["project"]["devUrl"].as_str(), p["project"]["devServer"]["status"].as_str()), (Some(url.as_str()), Some("ready")));
        // The login shell's environment reached the command; nothing opens a browser.
        a.send(json!({"type": "devServer.output"}));
        let lines: Vec<String> = a.wait_text("devServerOutput", Duration::from_secs(5))["lines"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_string()).collect();
        assert!(lines.iter().any(|l| l.contains("MARK=from-login-shell BROWSER=none HOME=yes")), "{lines:?}");
        assert!(lines.iter().all(|l| !l.contains('\u{1b}')));
        // Opening the same project again, from a reload, starts nothing new.
        let pid = output_pid(&mut a);
        let r = open(&mut b, &f.app);
        assert_eq!((r["changed"].as_bool(), r["project"]["devServer"]["status"].as_str()), (Some(false), Some("ready")));
        assert_eq!(output_pid(&mut b), pid);
        // Stopping kills the server's whole group; the service shutting down does the same.
        a.send(json!({"type": "devServer.stop"}));
        assert_eq!(a.wait_text("devServer", Duration::from_secs(10))["devServer"]["status"], "stopped");
        assert!(gone(pid), "the server is gone after stop");
        a.send(json!({"type": "devServer.restart"}));
        let mut seen = Vec::new();
        let again = until(&mut a, "ready", &mut seen);
        let pid2 = output_pid(&mut a);
        assert_ne!(pid2, pid);
        assert!(get(again["url"].as_str().unwrap()).contains("fake dev"));
        drop((a, b));
        d.shutdown();
        assert!(gone(pid2), "the server is gone after the service shuts down");
        drop(data);
    }

    #[test]
    fn a_failing_dev_server_reports_what_ran_and_what_it_printed_and_can_be_fixed_with_a_command() {
        let f = fixture(r#"{"dev":"echo compiling; echo boom-on-stderr 1>&2; exit 3"}"#, "package-lock.json");
        let (d, _data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        let failed = until(&mut a, "failed", &mut Vec::new());
        assert_eq!(failed["command"], "npm run dev");
        assert!(failed["message"].as_str().unwrap().contains("exit code"), "{failed}");
        let out: Vec<&str> = failed["output"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
        assert!(out.iter().any(|l| l.contains("compiling")) && out.iter().any(|l| l.contains("boom-on-stderr")), "{out:?}");
        // Reopening does not retry on its own; Retry does; a command fixes it, and is remembered.
        assert_eq!(open(&mut a, &f.app)["changed"], false);
        a.send(json!({"type": "devServer.setCommand", "command": "python3 server.py"}));
        let ready = until(&mut a, "ready", &mut Vec::new());
        assert_eq!(ready["source"], "override");
        assert!(std::fs::read_to_string(_data.path.join("dev-commands.json")).unwrap().contains("python3 server.py"));
        a.send(json!({"type": "devServer.command"}));
        assert_eq!(a.wait_text("devServerCommand", Duration::from_secs(5))["override"], "python3 server.py");
        d.shutdown();
    }

    #[test]
    fn a_project_without_a_way_to_start_says_so() {
        let f = fixture("{}", "");
        let (d, _data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        let failed = until(&mut a, "failed", &mut Vec::new());
        assert!(failed["message"].as_str().unwrap().contains("Enter the command"), "{failed}");
        assert!(failed["url"].is_null());
        d.shutdown();
    }

    /// Starts the fixture's server on its own, the way a developer would in a terminal: in the project folder, its own group.
    fn run_by_hand(f: &Fixture) -> (Child, u16) {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("python3").arg("server.py").current_dir(&f.app).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0).spawn().unwrap();
        let mut out = std::io::BufReader::new(c.stdout.take().unwrap());
        let mut port = 0;
        let mut line = String::new();
        while port == 0 {
            line.clear();
            use std::io::BufRead;
            assert!(out.read_line(&mut line).unwrap() > 0, "server printed no address");
            if let Some(i) = line.find("localhost:") {
                port = line[i + 10..].trim_start_matches("\u{1b}[1m").split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap();
            }
        }
        std::mem::forget(out);
        (c, port)
    }

    #[test]
    fn a_server_that_already_runs_for_the_folder_is_used_and_never_stopped() {
        let marker = tempdir::Dir::new().path.join("started");
        let f = fixture(&format!(r#"{{"dev":"MARKER_FILE={} python3 server.py"}}"#, marker.display()), "");
        let (mut child, port) = run_by_hand(&f);
        let (d, _data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        let ready = until(&mut a, "ready", &mut Vec::new());
        assert_eq!((ready["how"].as_str(), ready["url"].as_str()), (Some("found"), Some(format!("http://127.0.0.1:{port}/").as_str())));
        assert!(ready["command"].is_null());
        assert!(!marker.exists(), "nothing was started");
        // Restart refuses (not ours); stop forgets it; shutting down leaves it running.
        a.send(json!({"type": "devServer.restart"}));
        assert!(a.wait_text_or_error("error").contains("did not start"));
        a.send(json!({"type": "devServer.stop"}));
        a.wait_text("devServer", Duration::from_secs(5));
        assert!(get(&format!("http://127.0.0.1:{port}/")).contains("fake dev"));
        d.shutdown();
        assert!(get(&format!("http://127.0.0.1:{port}/")).contains("fake dev"), "a found server outlives the service");
        // SAFETY: kills the group of the process this test started.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.wait();
    }

    #[test]
    fn a_server_of_another_folder_is_not_taken() {
        let f = fixture(r#"{"dev":"python3 server.py"}"#, "");
        let g = fixture(r#"{"dev":"false"}"#, "");
        let (mut child, port) = run_by_hand(&g);
        let (d, _data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        let ready = until(&mut a, "ready", &mut Vec::new());
        assert_eq!(ready["how"], "started");
        assert_ne!(url_port(ready["url"].as_str().unwrap()), port);
        d.shutdown();
        // SAFETY: kills the group of the process this test started.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.wait();
    }

    fn url_port(u: &str) -> u16 {
        u.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap()
    }

    #[test]
    fn switching_project_stops_what_the_service_started() {
        let f = fixture(r#"{"dev":"python3 server.py"}"#, "");
        let (other, other_page) = project();
        let (d, _data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        let ready = until(&mut a, "ready", &mut Vec::new());
        let pid = output_pid(&mut a);
        let url = ready["url"].as_str().unwrap().to_string();
        assert!(alive(pid));
        // Another project (with an address given) replaces it; the old server's group is killed, the page of the new one is untouched.
        a.send(json!({"type": "project.open", "path": other.path, "devUrl": format!("http://127.0.0.1:{other_page}/")}));
        a.wait_text("project", Duration::from_secs(5));
        assert!(gone(pid), "the old project's server is gone");
        assert!(TcpStream::connect(("127.0.0.1", url_port(&url))).is_err(), "nothing answers on the old address");
        assert!(get(&format!("http://127.0.0.1:{other_page}/")).contains("200"));
        d.shutdown();
    }

    #[test]
    fn servers_left_by_a_crashed_service_are_reaped_at_start() {
        use std::os::unix::process::CommandExt;
        let f = fixture("{}", "");
        let data = tempdir::Dir::new();
        let script = "sleep 300";
        let c = Command::new("/bin/sh").arg("-c").arg(script).process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let pid = c.id();
        std::fs::write(data.path.join("dev-pids.json"), serde_json::to_string(&[(pid, script)]).unwrap()).unwrap();
        // A recorded pid whose command line is not ours is left alone.
        let mut stranger = Command::new("sleep").arg("301").stdin(Stdio::null()).spawn().unwrap();
        let mut recorded: Vec<(u32, &str)> = vec![(pid, script)];
        recorded.push((stranger.id(), "sleep 300"));
        std::fs::write(data.path.join("dev-pids.json"), serde_json::to_string(&recorded).unwrap()).unwrap();
        let d = Daemon::start(Config { port: 0, data_dir: data.path.clone(), token: Some("sekrit".into()), login_shell: Some(f.shell.clone()), ..Config::default() }).unwrap();
        let mut c = c;
        let t = Instant::now();
        while c.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(8), "the orphan was not killed");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(alive(stranger.id()), "an unrelated process is not touched");
        let _ = stranger.kill();
        let _ = stranger.wait();
        d.shutdown();
    }

    // ───────────── instances: the base branch and variants, each a worktree with its own dev server ─────────────

    const TITLE_PY: &str = r#"
import http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        b = ("<!doctype html><h1>" + open("title.txt").read().strip() + "</h1>").encode()
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def log_message(self, *a): pass
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
print("  Local:   http://localhost:%d/" % srv.server_address[1], flush=True)
srv.serve_forever()
"#;

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git").current_dir(dir).args(args).env("GIT_AUTHOR_NAME", "T").env("GIT_AUTHOR_EMAIL", "t@example.com").env("GIT_COMMITTER_NAME", "T").env("GIT_COMMITTER_EMAIL", "t@example.com").output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A repository: `main` says "Main title"; the checked-out branch `work` says "Work title".
    fn repo() -> Fixture {
        let f = fixture(r#"{"dev":"python3 serve.py"}"#, "");
        std::fs::remove_dir_all(f.app.join("node_modules")).unwrap();
        std::fs::write(f.app.join("serve.py"), TITLE_PY).unwrap();
        std::fs::write(f.app.join("title.txt"), "Main title\n").unwrap();
        std::fs::write(f.app.join(".gitignore"), "node_modules\n").unwrap();
        git(&f.app, &["init", "-q", "-b", "main"]);
        git(&f.app, &["config", "user.name", "Space Test"]);
        git(&f.app, &["config", "user.email", "space@example.com"]);
        git(&f.app, &["add", "."]);
        git(&f.app, &["commit", "-qm", "main"]);
        git(&f.app, &["checkout", "-qb", "work"]);
        std::fs::write(f.app.join("title.txt"), "Work title\n").unwrap();
        git(&f.app, &["commit", "-qam", "work"]);
        f
    }

    fn instance_until(ws: &mut Ws, id: &str, status: &str) -> Value {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(40) {
            let v = ws.wait_text("instanceChanged", Duration::from_secs(40));
            if v["instance"]["id"] == id && v["instance"]["status"] == status {
                return v["instance"].clone();
            }
            assert_ne!(v["instance"]["status"], "failed", "{v}");
        }
        panic!("no {id} {status}");
    }

    #[test]
    fn compare_with_main_runs_the_base_branch_in_a_worktree_and_stops_it_when_idle() {
        let f = repo();
        let (d, data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        a.send(json!({"type": "git.info"}));
        let info = a.wait_text("gitInfo", Duration::from_secs(5))["git"].clone();
        assert_eq!((info["repo"].as_bool(), info["branch"].as_str(), info["base"]["name"].as_str()), (Some(true), Some("work"), Some("main")));
        a.send(json!({"type": "instance.start", "idleSeconds": 3}));
        let started = a.wait_text("instance", Duration::from_secs(10))["instance"].clone();
        let wt = PathBuf::from(started["worktree"].as_str().unwrap());
        assert!(wt.starts_with(data.path.canonicalize().unwrap()), "the worktree is in the data dir, not the project: {wt:?}");
        let ready = instance_until(&mut a, "base", "ready");
        let url = ready["url"].as_str().unwrap().to_string();
        assert!(get(&url).contains("Main title"), "the base instance serves main");
        let pid = ready["pid"].as_u64().unwrap() as u32;
        let pids = std::fs::read_to_string(data.path.join("dev-pids.json")).unwrap();
        assert!(pids.contains(&pid.to_string()), "{pids}");
        // A frame on it loads the instance's page; closing it lets the idle clock run.
        a.send(json!({"type": "openFrame", "instance": "base", "url": "/", "width": 400, "height": 300}));
        let frame = a.wait_text("opened", Duration::from_secs(10))["frame"].as_u64().unwrap();
        let (h, _, _) = a.wait_pixels(Duration::from_secs(15));
        assert_eq!(u64::from(h.frame), frame, "the instance frame streams pixels");
        a.send(json!({"type": "closeFrame", "frame": frame}));
        a.wait_text("closed", Duration::from_secs(5));
        let gone_ev = a.wait_text("instanceChanged", Duration::from_secs(10));
        assert_eq!(gone_ev["removed"], true, "{gone_ev}");
        assert!(gone(pid), "the base dev server stopped after the idle period");
        assert!(!wt.exists(), "the worktree is removed");
        assert!(!git(&f.app, &["worktree", "list"]).contains(&wt.to_string_lossy().to_string()));
        assert_eq!(git(&f.app, &["rev-parse", "--abbrev-ref", "HEAD"]), "work", "the user's branch did not change");
        // Not a repository: no base.
        let plain = fixture(r#"{"dev":"python3 server.py"}"#, "");
        open(&mut a, &plain.app);
        a.send(json!({"type": "git.info"}));
        assert_eq!(a.wait_text("gitInfo", Duration::from_secs(5))["git"]["repo"], false);
        a.send(json!({"type": "instance.start"}));
        assert!(a.wait_text_or_error("instance").contains("not a git repository"));
        drop(a);
        d.shutdown();
    }

    #[test]
    fn a_variant_is_a_branch_with_a_worktree_kept_parked_or_discarded() {
        let f = repo();
        let (d, data) = daemon(&f);
        let mut a = connect(&d);
        open(&mut a, &f.app);
        a.send(json!({"type": "variant.create", "name": "Dense cards!"}));
        let v = a.wait_text("variant", Duration::from_secs(10))["instance"].clone();
        assert_eq!(v["branch"], "variant/dense-cards");
        let ready = instance_until(&mut a, "variant/dense-cards", "ready");
        assert!(get(ready["url"].as_str().unwrap()).contains("Work title"), "made from the user's HEAD");
        let wt = PathBuf::from(ready["worktree"].as_str().unwrap());
        assert!(wt.starts_with(data.path.canonicalize().unwrap()));
        // A change saved on the variant (what Save does: written, then committed there).
        std::fs::write(wt.join("title.txt"), "Variant title\n").unwrap();
        git(&wt, &["commit", "-qam", "variant edit"]);
        assert!(get(ready["url"].as_str().unwrap()).contains("Variant title"));
        a.send(json!({"type": "git.info"}));
        let vs = a.wait_text("gitInfo", Duration::from_secs(5))["git"]["variants"].clone();
        assert_eq!((vs[0]["commits"].as_u64(), vs[0]["files"].as_u64(), vs[0]["name"].as_str()), (Some(1), Some(1), Some("Dense cards!")));
        // Keep: the change is in the user's working tree, uncommitted, on their branch.
        let head = git(&f.app, &["rev-parse", "HEAD"]);
        let pid = ready["pid"].as_u64().unwrap() as u32;
        a.send(json!({"type": "variant.keep", "branch": "variant/dense-cards"}));
        let kept = a.wait_text("variantKept", Duration::from_secs(15));
        assert_eq!(kept["files"], json!(["title.txt"]));
        assert_eq!(std::fs::read_to_string(f.app.join("title.txt")).unwrap(), "Variant title\n");
        assert_eq!(git(&f.app, &["rev-parse", "HEAD"]), head, "no commit on the user's branch");
        assert_eq!(git(&f.app, &["rev-parse", "--abbrev-ref", "HEAD"]), "work");
        assert_eq!(git(&f.app, &["diff", "--cached", "--name-only"]), "", "nothing staged");
        assert!(gone(pid) && !wt.exists(), "kept variants are parked");
        // Parked: listed, re-openable; Discard deletes the branch.
        a.send(json!({"type": "git.info"}));
        let vs = a.wait_text("gitInfo", Duration::from_secs(5))["git"]["variants"].clone();
        assert_eq!((vs[0]["status"].as_str(), vs[0]["parked"].as_bool()), (Some("parked"), Some(true)));
        a.send(json!({"type": "variant.open", "branch": "variant/dense-cards"}));
        a.wait_text("variant", Duration::from_secs(10));
        let again = instance_until(&mut a, "variant/dense-cards", "ready");
        assert!(get(again["url"].as_str().unwrap()).contains("Variant title"));
        let pid2 = again["pid"].as_u64().unwrap() as u32;
        a.send(json!({"type": "variant.park", "branch": "variant/dense-cards"}));
        a.wait_text("variantParked", Duration::from_secs(15));
        assert!(gone(pid2) && !wt.exists());
        assert!(git(&f.app, &["branch", "--list", "variant/*"]).contains("variant/dense-cards"));
        a.send(json!({"type": "variant.discard", "branch": "variant/dense-cards"}));
        a.wait_text("variantDiscarded", Duration::from_secs(15));
        assert_eq!(git(&f.app, &["branch", "--list", "variant/*"]), "");
        assert_eq!(git(&f.app, &["worktree", "list"]).lines().count(), 1);
        drop(a);
        d.shutdown();
    }

    /// Serves `index.html` from the current directory, read on every request (a dev server with no HMR).
    const INDEX_PY: &str = r#"
import http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        b = open("index.html", "rb").read()
        self.send_response(200); self.send_header("Content-Type", "text/html; charset=utf-8"); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def log_message(self, *a): pass
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
print("  Local:   http://localhost:%d/" % srv.server_address[1], flush=True)
srv.serve_forever()
"#;

    /// Make a variant with an unsaved edit, the variant's pages reload on their own after the edit moved onto them (what
    /// Vite does once it has optimised the dependencies of a fresh dev server), then Save. The reloaded frames get the
    /// moved edit back, and Save commits it once: one commit, nothing unsaved, and the page confirms the value.
    #[test]
    fn a_moved_edit_survives_the_variant_reloading_and_save_commits_it_once() {
        moved_edit_then_save(false);
    }

    /// The variant's server keeps serving the page as it was at start, so after Save the page shows the old value: the
    /// edit is in the commit all the same. It is counted once (the commit), nothing stays unsaved, the frames show what
    /// the server gives, and the reply says what differed.
    #[test]
    fn a_committed_edit_the_page_does_not_confirm_is_counted_once_and_said() {
        moved_edit_then_save(true);
    }

    fn moved_edit_then_save(stale_server: bool) {
        let f = fixture(r#"{"dev":"python3 serve.py"}"#, "");
        std::fs::remove_dir_all(f.app.join("node_modules")).unwrap();
        let py = if stale_server { INDEX_PY.replace("    def do_GET(self):\n        b = open(\"index.html\", \"rb\").read()", "    first = open(\"index.html\", \"rb\").read()\n    def do_GET(self):\n        b = self.first") } else { INDEX_PY.to_string() };
        assert!(!stale_server || py.contains("self.first"));
        std::fs::write(f.app.join("serve.py"), py).unwrap();
        std::fs::write(f.app.join("index.html"), PROJECT_HTML).unwrap();
        std::fs::write(f.app.join(".gitignore"), "node_modules\n").unwrap();
        git(&f.app, &["init", "-q", "-b", "main"]);
        git(&f.app, &["config", "user.name", "Space Test"]);
        git(&f.app, &["config", "user.email", "space@example.com"]);
        git(&f.app, &["add", "."]);
        git(&f.app, &["commit", "-qm", "main"]);
        // The user's own app, served from the project folder.
        let root = f.app.clone();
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
        let (d, _data) = daemon(&f);
        let mut a = connect(&d);
        let url = format!("http://127.0.0.1:{port}/");
        a.send(json!({"type": "project.open", "path": f.app, "devUrl": url}));
        a.wait_text("project", Duration::from_secs(5));
        let uf = open_frame(&mut a, &url, 400, 300, 1);
        settled_background(&mut a, uf, "rgb(0, 136, 255)");
        a.send(json!({"type": "select", "frame": uf, "x": 50.0, "y": 50.0}));
        let sel = a.wait_text("selected", Duration::from_secs(10));
        let target = sel["target"].clone();
        assert!(target.is_object(), "{sel}");
        a.send(json!({"type": "edit", "id": 1, "intents": [{"type": "set_style", "target": target, "property": "background-color", "value": "rgb(255, 0, 0)"}]}));
        assert_eq!(a.wait_text("editDone", Duration::from_secs(10))["pending"], 1);

        a.send(json!({"type": "variant.create", "name": "Red"}));
        let v = a.wait_text("variant", Duration::from_secs(10));
        assert_eq!(v["moved"], 1, "{v}");
        let id = v["instance"]["id"].as_str().unwrap().to_string();
        let ready = instance_until(&mut a, &id, "ready");
        let vurl = ready["url"].as_str().unwrap().to_string();
        let mut vfs = Vec::new();
        for w in [400, 500] {
            a.send(json!({"type": "openFrame", "instance": id, "url": "/", "width": w, "height": 300, "dpr": 1}));
            vfs.push(a.wait_text("opened", Duration::from_secs(20))["frame"].as_u64().unwrap());
        }
        for &vf in &vfs {
            assert_eq!(settled_background(&mut a, vf, "rgb(255, 0, 0)"), "rgb(255, 0, 0)", "the moved edit shows in variant frame {vf}");
        }
        assert_eq!(settled_background(&mut a, uf, "rgb(0, 136, 255)"), "rgb(0, 136, 255)", "the user's frame went back to saved");

        // The variant's pages reload by themselves: the moved edit comes back on them.
        for &vf in &vfs {
            a.send(json!({"type": "navigate", "frame": vf, "url": vurl}));
            a.wait_text("navigated", Duration::from_secs(5));
        }
        for &vf in &vfs {
            assert_eq!(settled_background(&mut a, vf, "rgb(255, 0, 0)"), "rgb(255, 0, 0)", "a reloaded variant frame {vf} gets the moved edit back");
        }

        // Save: written, committed once on the variant branch, nothing left unsaved; confirmed by the page unless its
        // server serves the old page, which the reply then says.
        a.send(json!({"type": "commitEdits", "instance": id, "timeoutMs": 8000}));
        let c = a.wait_text("committed", Duration::from_secs(40));
        assert!(c["error"].is_null(), "{c}");
        assert_eq!(c["written"], json!(["index.html"]), "{c}");
        assert!(c["commit"].is_string(), "{c}");
        assert_eq!(c["pending"], 0, "{c}");
        let verified = c["verified"].as_array().unwrap();
        assert_eq!(verified.len(), 1, "{c}");
        if stale_server {
            assert_eq!((verified[0]["ok"].as_bool(), verified[0]["expected"].as_str(), verified[0]["actual"].as_str()), (Some(false), Some("rgb(255, 0, 0)"), Some("rgb(0, 136, 255)")), "{c}");
            assert_eq!(c["unconfirmed"], json!([verified[0]["change"]]), "{c}");
            assert!(c["summary"].as_str().unwrap().contains("The page shows rgb(0, 136, 255) where the edit set rgb(255, 0, 0)."), "{c}");
            for &vf in &vfs {
                assert_eq!(settled_background(&mut a, vf, "rgb(0, 136, 255)"), "rgb(0, 136, 255)", "frame {vf} shows what its server gives, with no override left");
            }
        } else {
            assert_eq!(verified[0]["ok"], true, "{c}");
            assert_eq!(c["unconfirmed"], json!([]), "{c}");
        }
        let wt = PathBuf::from(v["instance"]["worktree"].as_str().unwrap());
        assert!(std::fs::read_to_string(wt.join("index.html")).unwrap().contains("rgb(255, 0, 0)") || std::fs::read_to_string(wt.join("index.html")).unwrap().contains("#ff0000"));
        assert_eq!(std::fs::read_to_string(f.app.join("index.html")).unwrap(), PROJECT_HTML, "the user's files are untouched");
        assert_eq!(git(&f.app, &["rev-list", "--count", &format!("main..{id}")]), "1");
        a.send(json!({"type": "instance.get", "instance": id}));
        let i = a.wait_text("instance", Duration::from_secs(5))["instance"].clone();
        assert_eq!((i["pending"].as_u64(), i["commits"].as_u64(), i["changes"].as_u64()), (Some(0), Some(1), Some(1)), "{i}");
        a.send(json!({"type": "variant.discard", "branch": id}));
        a.wait_text("variantDiscarded", Duration::from_secs(15));
        drop(a);
        d.shutdown();
    }
}
