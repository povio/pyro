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
    let d = Daemon::start(Config { port: 0, data_dir: dir.path.clone(), token: Some("sekrit".into()), ..Config::default() }).unwrap();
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
    assert!(origin_allowed("http://127.0.0.1:5173") && origin_allowed("t3code://app") && !origin_allowed("http://127.0.0.1.evil.com") && !origin_allowed("t3code://other"));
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
