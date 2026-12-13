//! HTTP + WebSocket front of the daemon. Reuses `pyro_cdp`'s sans-IO HTTP head parser, WebSocket
//! decoder and upgrade routing (`pyro_cdp::http::route`), so no new stack is added.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pyro_cdp::http::{self, HeadError, RequestHead, Routed, ServerInfo};
use pyro_cdp::ws::{Decoder, Message, WsConfig};
use serde_json::{json, Value};

use super::hub::{Conn, Hub, HubSink};
use super::proto::{self, Encoding, WS_ROOM};
use super::PROTOCOL;
use crate::edit::{EditIntent, EditSession, Target};
use crate::engine::{Engine, FrameId, FrameSpec, Mouse};

#[derive(Clone, Debug)]
pub struct Config {
    /// 0 picks a free port.
    pub port: u16,
    pub data_dir: PathBuf,
    pub max_unacked: u32,
    pub encoding: Encoding,
    /// A fixed token (tests); otherwise a random one.
    pub token: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { port: 47600, data_dir: PathBuf::from("."), max_unacked: 2, encoding: Encoding::Raw, token: None }
    }
}

struct Inner {
    engine: Engine,
    hub: Arc<Hub>,
    session: Mutex<EditSession>,
    token: String,
    cfg: Config,
    stop: AtomicBool,
    threads: Mutex<Vec<JoinHandle<()>>>,
    live: Mutex<Vec<FrameId>>,
}

pub struct Daemon {
    pub port: u16,
    pub token: String,
    inner: Arc<Inner>,
    accept: Option<JoinHandle<()>>,
}

fn random_token() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

impl Daemon {
    pub fn start(cfg: Config) -> Result<Daemon, String> {
        let listener = TcpListener::bind(("127.0.0.1", cfg.port)).map_err(|e| format!("bind 127.0.0.1:{}: {e}", cfg.port))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let hub = Hub::new();
        let engine = Engine::start(Box::new(HubSink(hub.clone())))?;
        let token = cfg.token.clone().unwrap_or_else(random_token);
        let inner = Arc::new(Inner {
            engine,
            hub,
            session: Mutex::new(EditSession::new(Vec::new())),
            token: token.clone(),
            cfg: cfg.clone(),
            stop: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
            live: Mutex::new(Vec::new()),
        });
        write_daemon_json(&cfg.data_dir, port, &token)?;
        let i2 = inner.clone();
        let accept = std::thread::Builder::new()
            .name("studio-daemon-accept".into())
            .spawn(move || accept_loop(listener, i2))
            .map_err(|e| e.to_string())?;
        Ok(Daemon { port, token, inner, accept: Some(accept) })
    }

    /// Stops accepting, closes every connection and the frames, joins the threads.
    pub fn shutdown(mut self) {
        self.stop_all();
    }

    fn stop_all(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        // Wakes the blocking accept.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.port)), Duration::from_millis(500));
        if let Some(a) = self.accept.take() {
            let _ = a.join();
        }
        let threads: Vec<_> = std::mem::take(&mut *self.inner.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for t in threads {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(self.inner.cfg.data_dir.join("daemon.json"));
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.accept.is_some() {
            self.stop_all();
        }
    }
}

fn write_daemon_json(dir: &Path, port: u16, token: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let body = json!({"port": port, "token": token, "pid": std::process::id(), "protocol": PROTOCOL}).to_string();
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dir.join("daemon.json")).map_err(|e| e.to_string())?;
    f.write_all(body.as_bytes()).map_err(|e| e.to_string())
}

fn accept_loop(listener: TcpListener, inner: Arc<Inner>) {
    for stream in listener.incoming() {
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let i2 = inner.clone();
        if let Ok(h) = std::thread::Builder::new().name("studio-daemon-conn".into()).spawn(move || serve(stream, i2)) {
            let mut t = inner.threads.lock().unwrap_or_else(|e| e.into_inner());
            t.retain(|h| !h.is_finished());
            t.push(h);
        }
    }
}

/// `t3code://app` and the loopback origins (any port, http or https).
pub fn origin_allowed(origin: &str) -> bool {
    if origin == "t3code://app" {
        return true;
    }
    let Some(rest) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) else { return false };
    let host = if let Some(r) = rest.strip_prefix('[') { r.split_once(']').map_or("", |(h, _)| h) } else { rest.rsplit_once(':').map_or(rest, |(h, _)| h) };
    let port_ok = rest.rsplit_once(':').is_none_or(|(_, p)| p.chars().all(|c| c.is_ascii_digit()));
    port_ok && matches!(host, "localhost" | "127.0.0.1" | "::1")
}

fn cors(origin: Option<&str>, req: &RequestHead) -> String {
    let mut h = String::new();
    if let Some(o) = origin {
        h.push_str(&format!("Access-Control-Allow-Origin: {o}\r\nVary: Origin\r\n"));
        if req.header("access-control-request-private-network").is_some() {
            h.push_str("Access-Control-Allow-Private-Network: true\r\n");
        }
    }
    h
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, extra: &str, body: &[u8]) {
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n", body.len());
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn query_param<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
}

fn serve(mut stream: TcpStream, inner: Arc<Inner>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = Vec::new();
    let started = Instant::now();
    let (head, used) = loop {
        match http::parse_head(&buf) {
            Ok(Some(x)) => break x,
            Ok(None) => {}
            Err(HeadError::TooLarge) | Err(HeadError::Malformed) => return respond(&mut stream, "400 Bad Request", "text/plain", "", b"bad request\n"),
        }
        if started.elapsed() > Duration::from_secs(5) || inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    };
    let origin = head.header("origin");
    if let Some(o) = origin {
        if !origin_allowed(o) {
            return respond(&mut stream, "403 Forbidden", "text/plain", "", b"origin not allowed\n");
        }
    }
    let host_ok = head.header("host").is_none_or(|h| {
        let name = h.rsplit_once(':').map_or(h, |(n, _)| n);
        matches!(name, "127.0.0.1" | "localhost" | "[::1]")
    });
    if !host_ok {
        return respond(&mut stream, "403 Forbidden", "text/plain", "", b"host not allowed\n");
    }
    let path_only = head.path.split('?').next().unwrap_or("");
    let cors_h = cors(origin, &head);
    if head.method == "OPTIONS" {
        let req_headers = head.header("access-control-request-headers").unwrap_or("content-type");
        let extra = format!("{cors_h}Access-Control-Allow-Methods: GET, OPTIONS\r\nAccess-Control-Allow-Headers: {req_headers}\r\nAccess-Control-Max-Age: 600\r\n");
        return respond(&mut stream, "204 No Content", "text/plain", &extra, b"");
    }
    let upgrade = head.header("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if path_only == "/health" && !upgrade && head.method == "GET" {
        let body = json!({"ok": true, "version": env!("CARGO_PKG_VERSION"), "protocol": PROTOCOL}).to_string();
        return respond(&mut stream, "200 OK", "application/json", &cors_h, body.as_bytes());
    }
    if path_only == "/ws" && upgrade {
        let query_token = query_param(&head.path, "token");
        if query_token.is_some_and(|t| !ct_eq(t, &inner.token)) {
            return respond(&mut stream, "401 Unauthorized", "text/plain", "", b"bad token\n");
        }
        // `route` refuses an Origin (browsers send one); the allowlist above already decided.
        let text = String::from_utf8_lossy(&buf[..used]).into_owned();
        let stripped: String = text.split("\r\n").filter(|l| !l.to_ascii_lowercase().starts_with("origin:")).collect::<Vec<_>>().join("\r\n");
        let Ok(Some((head2, _))) = http::parse_head(stripped.as_bytes()) else { return respond(&mut stream, "400 Bad Request", "text/plain", "", b"bad upgrade\n") };
        let info = ServerInfo { product: "pyro-studio-daemon", protocol_version: "1", user_agent: "studio-daemon", authority: "127.0.0.1" };
        match http::route(&head2, &info) {
            Routed::Upgrade(bytes) => {
                if stream.write_all(&bytes).is_err() {
                    return;
                }
                ws_session(stream, inner, buf[used..].to_vec(), query_token.is_some());
            }
            Routed::Response(b) => {
                let _ = stream.write_all(&b);
            }
        }
        return;
    }
    respond(&mut stream, "404 Not Found", "text/plain", &cors_h, b"not found\n");
}

fn close_frame(code: u16, reason: &str) -> Vec<u8> {
    let mut v = vec![0u8; WS_ROOM];
    v.extend_from_slice(&code.to_be_bytes());
    v.extend_from_slice(reason.as_bytes());
    let s = proto::ws_finish(&mut v, 0x8);
    v.drain(..s);
    v
}

fn ws_session(stream: TcpStream, inner: Arc<Inner>, leftover: Vec<u8>, authed: bool) {
    let conn = Conn::new(inner.cfg.encoding, inner.cfg.max_unacked);
    inner.hub.attach(&conn);
    let Ok(write_half) = stream.try_clone() else { return };
    let w_conn = conn.clone();
    let w_hub = inner.hub.clone();
    let writer = std::thread::Builder::new().name("studio-daemon-writer".into()).spawn(move || writer_loop(write_half, w_conn, w_hub));
    let mut stream = stream;
    let mut dec = Decoder::new(WsConfig { max_message_size: 4 * 1024 * 1024 });
    dec.feed(&leftover);
    let mut authed = authed;
    let mut mine: Vec<FrameId> = Vec::new();
    'outer: loop {
        loop {
            match dec.next_message() {
                Ok(Some(Message::Text(t))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else {
                        conn.send_text(&json!({"type": "error", "message": "invalid JSON"}).to_string());
                        continue;
                    };
                    let kind = v["type"].as_str().unwrap_or("");
                    if !authed {
                        if kind == "hello" && v["token"].as_str().is_some_and(|t| ct_eq(t, &inner.token)) {
                            authed = true;
                        } else {
                            conn.lock().ctrl.push(close_frame(1008, "unauthorized"));
                            conn.cv.notify_all();
                            std::thread::sleep(Duration::from_millis(50));
                            break 'outer;
                        }
                    }
                    handle(&inner, &conn, &v, &mut mine);
                }
                Ok(Some(Message::Binary(_))) => conn.send_text(&json!({"type": "error", "message": "binary messages are not accepted"}).to_string()),
                Ok(Some(Message::Ping(p))) => {
                    let mut f = vec![0u8; WS_ROOM];
                    f.extend_from_slice(&p[..p.len().min(125)]);
                    let s = proto::ws_finish(&mut f, 0xA);
                    f.drain(..s);
                    conn.lock().ctrl.push(f);
                    conn.cv.notify_all();
                }
                Ok(Some(Message::Pong(_))) => {}
                Ok(Some(Message::Close(_))) | Err(_) => break 'outer,
                Ok(None) => break,
            }
        }
        if inner.stop.load(Ordering::SeqCst) || conn.lock().closed {
            break;
        }
        match dec.read_from(&mut stream, 64 * 1024) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    conn.close();
    if let Ok(w) = writer {
        let _ = w.join();
    }
    let _ = stream.shutdown(Shutdown::Both);
    inner.hub.detach(&conn);
    // Frames a connection opened live and die with it.
    for f in mine {
        close_one(&inner, f);
    }
}

fn close_one(inner: &Inner, frame: FrameId) {
    inner.engine.close(frame);
    inner.hub.forget(frame);
    let mut live = inner.live.lock().unwrap_or_else(|e| e.into_inner());
    live.retain(|f| *f != frame);
    inner.session.lock().unwrap_or_else(|e| e.into_inner()).set_frames(live.clone());
}

fn writer_loop(mut out: TcpStream, conn: Arc<Conn>, hub: Arc<Hub>) {
    while let Some((ctrl, job)) = conn.next_work() {
        for c in ctrl {
            if out.write_all(&c).is_err() {
                conn.close();
                return;
            }
        }
        if let Some(job) = job {
            let Some(mut msg) = hub.build(&job) else { continue };
            let enc_us = u32::from_le_bytes(msg[WS_ROOM + 40..WS_ROOM + 44].try_into().unwrap_or([0; 4]));
            let start = proto::ws_finish(&mut msg, 0x2);
            let t = Instant::now();
            if out.write_all(&msg[start..]).is_err() {
                conn.close();
                return;
            }
            let w_us = t.elapsed().as_micros() as u64;
            let mut s = conn.lock();
            s.bytes += (msg.len() - start) as u64;
            s.msgs += 1;
            s.encode_us += u64::from(enc_us);
            s.write_us += w_us;
            s.max_write_us = s.max_write_us.max(w_us);
        }
    }
    let _ = out.shutdown(Shutdown::Write);
}

fn frame_of(v: &Value) -> Option<FrameId> {
    v["frame"].as_u64().map(|f| f as FrameId)
}

fn reply(conn: &Conn, v: &Value, mut body: Value) {
    if let Some(r) = v.get("reqId") {
        body["reqId"] = r.clone();
    }
    conn.send_text(&body.to_string());
}

fn fail(conn: &Conn, v: &Value, msg: &str) {
    reply(conn, v, json!({"type": "error", "message": msg}));
}

fn mark_next(conn: &Conn, frames: &[FrameId], tag: u32) {
    if tag == 0 {
        return;
    }
    let now = Instant::now();
    let mut s = conn.lock();
    for f in frames {
        if let Some(sub) = s.subs.get_mut(f) {
            sub.next_tag = tag;
            sub.next_tag_at = Some(now);
        }
    }
}

fn handle(inner: &Arc<Inner>, conn: &Arc<Conn>, v: &Value, mine: &mut Vec<FrameId>) {
    let kind = v["type"].as_str().unwrap_or("");
    match kind {
        "hello" | "config" => {
            let mut s = conn.lock();
            if let Some(e) = v["encoding"].as_str().and_then(Encoding::from_name) {
                s.encoding = e;
            }
            if let Some(n) = v["maxUnacked"].as_u64() {
                s.max_unacked = (n as u32).clamp(1, 64);
            }
            if let Some(n) = v["tile"].as_u64() {
                s.tile = n as u32;
            }
            let body = json!({"type": if kind == "hello" { "welcome" } else { "configured" }, "protocol": PROTOCOL, "version": env!("CARGO_PKG_VERSION"),
                "encoding": format!("{:?}", s.encoding).to_lowercase(), "maxUnacked": s.max_unacked, "tile": s.tile,
                "frames": inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone()});
            drop(s);
            reply(conn, v, body);
        }
        "openFrame" => {
            let (w, h) = (v["width"].as_u64().unwrap_or(1280) as u32, v["height"].as_u64().unwrap_or(900) as u32);
            let dpr = v["dpr"].as_f64().unwrap_or(1.0);
            let Some(url) = v["url"].as_str() else { return fail(conn, v, "url required") };
            match inner.engine.open(FrameSpec { url: url.to_string(), width: w, height: h, scale: dpr, mobile: v["mobile"].as_bool().unwrap_or(false) }) {
                Ok(id) => {
                    mine.push(id);
                    {
                        let mut live = inner.live.lock().unwrap_or_else(|e| e.into_inner());
                        live.push(id);
                        inner.session.lock().unwrap_or_else(|e| e.into_inner()).set_frames(live.clone());
                    }
                    reply(conn, v, json!({"type": "opened", "frame": id, "width": (f64::from(w) * dpr).round() as u32, "height": (f64::from(h) * dpr).round() as u32, "cssWidth": w, "cssHeight": h, "dpr": dpr}));
                    inner.hub.subscribe(conn, id);
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "closeFrame" => {
            if let Some(f) = frame_of(v) {
                mine.retain(|x| *x != f);
                close_one(inner, f);
                reply(conn, v, json!({"type": "closed", "frame": f}));
            }
        }
        "resizeFrame" => {
            if let Some(f) = frame_of(v) {
                let (w, h) = (v["width"].as_u64().unwrap_or(1280) as u32, v["height"].as_u64().unwrap_or(900) as u32);
                let dpr = v["dpr"].as_f64().unwrap_or(1.0);
                inner.engine.resize(f, w, h, dpr);
                reply(conn, v, json!({"type": "resized", "frame": f, "width": (f64::from(w) * dpr).round() as u32, "height": (f64::from(h) * dpr).round() as u32}));
            }
        }
        "input" => {
            let Some(f) = frame_of(v) else { return };
            let (x, y) = (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
            let (dx, dy) = (v["dx"].as_f64().unwrap_or(0.0), v["dy"].as_f64().unwrap_or(0.0));
            mark_next(conn, &[f], v["tag"].as_u64().unwrap_or(0) as u32);
            match v["kind"].as_str().unwrap_or("") {
                "move" => inner.engine.mouse(f, Mouse::Move, x, y, 0.0, 0.0),
                "down" => inner.engine.mouse(f, Mouse::Down, x, y, 0.0, 0.0),
                "up" => inner.engine.mouse(f, Mouse::Up, x, y, 0.0, 0.0),
                "wheel" => inner.engine.mouse(f, Mouse::Wheel, x, y, dx, dy),
                "text" => inner.engine.text(f, v["text"].as_str().unwrap_or("").to_string()),
                other => fail(conn, v, &format!("unknown input kind {other}")),
            }
        }
        "hitTest" => {
            let Some(f) = frame_of(v) else { return };
            let t = Instant::now();
            let hit = inner.engine.hit_test(f, v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
            let us = t.elapsed().as_micros() as u64;
            let body = match hit {
                Some(h) => {
                    let target = Target::locate(&inner.engine, f, &h.path, None).ok().and_then(|t| serde_json::to_value(t).ok());
                    json!({"type": "hit", "frame": f, "us": us, "hit": {"tag": h.tag, "id": h.id, "classes": h.classes, "rect": [h.rect.0, h.rect.1, h.rect.2, h.rect.3], "path": h.path, "source": h.source}, "target": target})
                }
                None => json!({"type": "hit", "frame": f, "us": us, "hit": null}),
            };
            reply(conn, v, body);
        }
        "locate" => {
            let Some(f) = frame_of(v) else { return };
            let path: Vec<u32> = v["path"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
            match Target::locate(&inner.engine, f, &path, None) {
                Ok(t) => reply(conn, v, json!({"type": "located", "frame": f, "target": t, "rect": inner.engine.rect(f, path).map(|r| [r.0, r.1, r.2, r.3])})),
                Err(e) => fail(conn, v, &e),
            }
        }
        "inspect" => {
            let Some(f) = frame_of(v) else { return };
            let path: Vec<u32> = v["path"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
            let t = Instant::now();
            match crate::inspect::inspect(&inner.engine, f, &path) {
                Ok(i) => {
                    let dbg = format!("{:?}", i.boxes);
                    reply(conn, v, json!({"type": "inspected", "frame": f, "us": t.elapsed().as_micros() as u64, "tag": i.tag, "id": i.id, "classes": i.classes,
                        "boxes": dbg, "computed": i.computed.len(), "rules": i.rules.len(), "scroll": [i.scroll.0, i.scroll.1]}));
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "edit" => {
            let tag = v["id"].as_u64().unwrap_or(0) as u32;
            let intents: Vec<EditIntent> = match serde_json::from_value(v["intents"].clone()) {
                Ok(i) => i,
                Err(e) => return fail(conn, v, &format!("intents: {e}")),
            };
            let frames = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
            mark_next(conn, &frames, tag);
            let t = Instant::now();
            let r = inner.session.lock().unwrap_or_else(|e| e.into_inner()).apply(&inner.engine, intents, v["coalesce"].as_bool().unwrap_or(false));
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            match r {
                Ok(rep) => reply(conn, v, json!({"type": "editDone", "id": tag, "ms": ms, "frames": rep.frames.iter().map(|(f, ok, miss)| json!([f, ok, miss])).collect::<Vec<_>>(), "skipped": rep.skipped.iter().map(|(f, e)| json!([f, e])).collect::<Vec<_>>()})),
                Err(e) => fail(conn, v, &e),
            }
        }
        "ack" => {
            if let (Some(f), Some(seq)) = (frame_of(v), v["seq"].as_u64()) {
                conn.ack(f, seq as u32);
            }
        }
        "stats" => {
            let s = conn.lock();
            let frames: Vec<Value> = s.subs.iter().map(|(f, sub)| json!({"frame": f, "sent": sub.sent, "coalesced": sub.coalesced, "maxUnacked": sub.max_unacked_seen, "unacked": sub.unacked})).collect();
            let body = json!({"type": "stats", "bytes": s.bytes, "msgs": s.msgs, "encodeUs": s.encode_us, "writeUs": s.write_us, "maxWriteUs": s.max_write_us, "frames": frames, "engineUpdates": inner.hub.updates.load(Ordering::Relaxed)});
            drop(s);
            reply(conn, v, body);
        }
        "ping" => reply(conn, v, json!({"type": "pong"})),
        other => fail(conn, v, &format!("unknown message type {other:?}")),
    }
}
