//! HTTP + WebSocket front of the daemon. Reuses `pyro_cdp`'s sans-IO HTTP head parser, WebSocket
//! decoder and upgrade routing (`pyro_cdp::http::route`), so no new stack is added.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pyro_cdp::http::{self, HeadError, RequestHead, Routed, ServerInfo};
use pyro_cdp::ws::{Decoder, Message, WsConfig};
use serde_json::{json, Value};

use super::hub::{Conn, Hub, HubSink};
use super::proto::{self, Encoding, WS_ROOM};
use super::service::{self, PairingPrompt, PromptGate};
use super::PROTOCOL;
use crate::edit::{EditIntent, EditSession, Target};
use crate::engine::{Engine, FrameId, FrameSpec, Mouse};
use crate::frames::{Host, Remotes};
use crate::host::FrameHost;
use crate::states::StatesCore;

#[derive(Clone, Debug)]
pub struct Config {
    /// 0 picks a free port.
    pub port: u16,
    pub data_dir: PathBuf,
    pub max_unacked: u32,
    pub encoding: Encoding,
    /// A fixed token (tests, `--dev-token`); otherwise a random one.
    pub token: Option<String>,
    /// Pick the encoding per message (rle at dpr >= 2 or for big tiles, raw below) until a client asks for one.
    pub auto_encoding: bool,
    /// WebSocket/CORS origins allowed besides `t3code://app` and loopback (`--allow-origin`).
    pub allow_origins: Vec<String>,
    /// Print the pairing code (and every new one) on stdout.
    pub print_pairing: bool,
    /// Project folder and dev-server URL to start with (`--project`, `--dev-url`).
    pub project: Option<(PathBuf, Option<String>)>,
    /// The `pyro` binary that serves States (`--pyro`); otherwise `PYRO_BIN`, next to this one, or the repository's build.
    pub pyro: Option<PathBuf>,
    /// Show the pairing code in a native dialog when an unpaired page asks (`--pairing-prompt`); `None`: nothing pops up.
    pub pairing_prompt: Option<PairingPrompt>,
    /// The shell whose login environment dev servers start in (`--login-shell`); `None`: `$SHELL`, else `/bin/zsh`.
    pub login_shell: Option<PathBuf>,
    /// Stop (see `Daemon::idle_expired`) once no WebSocket client has been connected for this long, counted from the start (`--idle-exit SECONDS`). `None`: never.
    pub idle_exit: Option<Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Config { port: 47600, data_dir: PathBuf::from("."), max_unacked: 2, encoding: Encoding::Raw, token: None, auto_encoding: true, allow_origins: Vec::new(), print_pairing: false, project: None, pyro: None, pairing_prompt: None, login_shell: None, idle_exit: None }
    }
}

pub(super) struct Inner {
    /// Live frames in the engine, State frames in `remotes`: one `FrameHost` for the inspector and the edit session.
    pub(super) host: Host,
    pub(super) hub: Arc<Hub>,
    pub(super) session: Mutex<EditSession>,
    token: String,
    pub(super) cfg: Config,
    stop: AtomicBool,
    threads: Mutex<Vec<JoinHandle<()>>>,
    pub(super) live: Mutex<Vec<FrameId>>,
    pub(super) infos: Mutex<HashMap<FrameId, FrameInfo>>,
    pub(super) project: Mutex<Option<Project>>,
    /// The open project's dev server: found or started by the service.
    pub(super) dev: super::dev::Dev,
    /// Other copies of the app: the base branch (Compare with main) and variants, each a worktree with its own dev server.
    pub(super) instances: super::instances::Instances,
    /// The open project's States, made with the first `states.*` message.
    pub(super) states: Mutex<Option<Arc<StatesCore>>>,
    /// Frame ids of State frames: a range of their own, so they never meet the engine's.
    pub(super) next_state_frame: AtomicU32,
    /// Paths the live frames have been on (in-page navigation included), for `pages.list`.
    pub(super) visited: Mutex<Vec<String>>,
    /// Elements (source `file:line:column`) whose edits were made with `scope: "all"`: Save writes them
    /// where the element is written (the component, the loop body) instead of refusing a shared element.
    pub(super) all_scope: Mutex<std::collections::HashSet<String>>,
    selection: Mutex<Option<Vec<u32>>>,
    /// The frame the selection was made in: its group (the live frames, or one instance's frames) gets the rects.
    selection_frame: Mutex<Option<FrameId>>,
    pairing: Mutex<Pairing>,
    /// When the last edit, undo or redo ran: a change of a page's generation soon after is ours.
    last_edit: Mutex<Instant>,
    committing: AtomicBool,
    next_conn: AtomicU64,
    /// WebSocket sessions open now, and when the last one ended (the start, while none came yet): `Config::idle_exit` counts from there.
    clients: AtomicU32,
    idle_since: Mutex<Instant>,
    idle_expired: AtomicBool,
}

#[derive(Clone, Debug)]
pub(super) struct FrameInfo {
    pub(super) url: String,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) dpr: f64,
    pub(super) mobile: bool,
    /// Survives its connection (the Design page re-attaches after a reload).
    pub(super) keep: bool,
    /// The State this frame shows; `None`: the app's live page.
    pub(super) state: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Project {
    pub(super) root: PathBuf,
    pub(super) dev_url: Option<String>,
}

/// Pairing: a short code the daemon prints (or shows in a dialog, or keeps in `<data-dir>/pairing-code`), typed once per origin into the page, which gets a token
/// for that origin back. Five wrong codes lock pairing for 30 s and rotate the code.
struct Pairing {
    code: String,
    fails: u32,
    locked_until: Option<Instant>,
    gate: PromptGate,
    /// origin -> token; kept in `<data-dir>/pairings.json` (0600).
    tokens: HashMap<String, String>,
}

const PAIR_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

fn random_code() -> String {
    let mut b = [0u8; 6];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| PAIR_ALPHABET[*x as usize % PAIR_ALPHABET.len()] as char).collect()
}

fn load_pairings(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(dir.join("pairings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_pairings(dir: &Path, tokens: &HashMap<String, String>) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dir.join("pairings.json")) {
        let _ = f.write_all(serde_json::to_string(tokens).unwrap_or_default().as_bytes());
    }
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
    /// The pairing code a page types in once (tests and the binary print it).
    pub fn pairing_code(&self) -> String {
        self.inner.pairing.lock().unwrap_or_else(|e| e.into_inner()).code.clone()
    }

    pub fn start(cfg: Config) -> Result<Daemon, String> {
        let listener = TcpListener::bind(("127.0.0.1", cfg.port)).map_err(|e| format!("bind 127.0.0.1:{}: {e}", cfg.port))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let hub = Hub::new();
        let engine = Engine::start(Box::new(HubSink(hub.clone())))?;
        let host = Host::new(engine, Remotes::new());
        let token = cfg.token.clone().unwrap_or_else(random_token);
        let inner = Arc::new(Inner {
            host,
            hub,
            session: Mutex::new(EditSession::new(Vec::new())),
            token: token.clone(),
            cfg: cfg.clone(),
            stop: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
            live: Mutex::new(Vec::new()),
            infos: Mutex::new(HashMap::new()),
            project: Mutex::new(cfg.project.as_ref().and_then(|(p, u)| p.canonicalize().ok().map(|root| Project { root, dev_url: u.clone() }))),
            dev: super::dev::Dev::new(),
            instances: super::instances::Instances::new(),
            states: Mutex::new(None),
            next_state_frame: AtomicU32::new(super::states::STATE_FRAME_BASE),
            visited: Mutex::new(Vec::new()),
            all_scope: Mutex::new(std::collections::HashSet::new()),
            selection: Mutex::new(None),
            selection_frame: Mutex::new(None),
            pairing: Mutex::new(Pairing { code: random_code(), fails: 0, locked_until: None, gate: PromptGate::default(), tokens: HashMap::new() }),
            last_edit: Mutex::new(Instant::now() - Duration::from_secs(60)),
            committing: AtomicBool::new(false),
            next_conn: AtomicU64::new(1),
            clients: AtomicU32::new(0),
            idle_since: Mutex::new(Instant::now()),
            idle_expired: AtomicBool::new(false),
        });
        write_daemon_json(&cfg.data_dir, port, &token)?;
        super::dev::reap_orphans(&cfg.data_dir);
        super::dev::Dev::attach(&inner);
        super::instances::Instances::attach(&inner);
        {
            let p = inner.project.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match p {
                Some(Project { dev_url: Some(u), .. }) => {
                    inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&super::dev::DevState { status: "ready", url: Some(u), how: Some("manual"), ..Default::default() });
                }
                Some(Project { root, dev_url: None }) => super::dev::begin(&inner, root, false),
                None => {}
            }
        }
        {
            let mut p = inner.pairing.lock().unwrap_or_else(|e| e.into_inner());
            p.tokens = load_pairings(&cfg.data_dir);
            service::write_code_file(&cfg.data_dir, &p.code);
            if cfg.print_pairing {
                println!("space-daemon pairing code {}", p.code);
            }
        }
        let i3 = inner.clone();
        if let Ok(h) = std::thread::Builder::new().name("space-daemon-monitor".into()).spawn(move || monitor_loop(i3)) {
            inner.threads.lock().unwrap_or_else(|e| e.into_inner()).push(h);
        }
        let i2 = inner.clone();
        let accept = std::thread::Builder::new()
            .name("space-daemon-accept".into())
            .spawn(move || accept_loop(listener, i2))
            .map_err(|e| e.to_string())?;
        Ok(Daemon { port, token, inner, accept: Some(accept) })
    }

    /// True once `Config::idle_exit` passed with no client connected: the owner should `shutdown` (the binary does).
    pub fn idle_expired(&self) -> bool {
        self.inner.idle_expired.load(Ordering::SeqCst)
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
        super::states::shutdown(&self.inner);
        super::instances::stop_all(&self.inner);
        self.inner.dev.shutdown(&self.inner.cfg.data_dir);
        let threads: Vec<_> = std::mem::take(&mut *self.inner.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for t in threads {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(self.inner.cfg.data_dir.join("daemon.json"));
        service::remove_code_file(&self.inner.cfg.data_dir);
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
        if let Ok(h) = std::thread::Builder::new().name("space-daemon-conn".into()).spawn(move || serve(stream, i2)) {
            let mut t = inner.threads.lock().unwrap_or_else(|e| e.into_inner());
            t.retain(|h| !h.is_finished());
            t.push(h);
        }
    }
}

/// The origins allowed to connect: `t3code://app` (the desktop app) and what was passed with
/// `--allow-origin` (the fork's dev origin). No loopback wildcard: another local dev server's page is refused.
pub fn origin_allowed(origin: &str) -> bool {
    origin_allowed_in(origin, &[])
}

pub fn origin_allowed_in(origin: &str, extra: &[String]) -> bool {
    origin == "t3code://app" || extra.iter().any(|e| e == origin)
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
        if !origin_allowed_in(o, &inner.cfg.allow_origins) {
            eprintln!("space-daemon refused origin {o}");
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
    {
        // One line per origin, so the log shows who reaches the service.
        static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let o = origin.unwrap_or("(no origin)").to_string();
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&o) && seen.len() < 64 {
            eprintln!("space-daemon first request from origin {o}");
            seen.push(o);
        }
    }
    // The packaged T3 Code desktop app strips `Origin` (and `Sec-Fetch-*`) from its main window's
    // requests, while its network stack still checks our CORS answer against `t3code://app`. A browser
    // page cannot omit `Origin` on a cross-origin fetch or WebSocket, so a request without one is the
    // desktop app or a local process; both still need the pairing code or a token.
    let origin = origin.or(Some("t3code://app"));
    let cors_h = cors(origin, &head);
    if head.method == "OPTIONS" {
        let req_headers = head.header("access-control-request-headers").unwrap_or("content-type");
        let extra = format!("{cors_h}Access-Control-Allow-Methods: GET, OPTIONS\r\nAccess-Control-Allow-Headers: {req_headers}\r\nAccess-Control-Max-Age: 600\r\n");
        return respond(&mut stream, "204 No Content", "text/plain", &extra, b"");
    }
    let upgrade = head.header("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if path_only == "/health" && !upgrade && head.method == "GET" {
        let body = json!({"ok": true, "version": env!("CARGO_PKG_VERSION"), "protocol": PROTOCOL, "auth": "pairing"}).to_string();
        return respond(&mut stream, "200 OK", "application/json", &cors_h, body.as_bytes());
    }
    if path_only == "/ws" && upgrade {
        let query_token = query_param(&head.path, "token");
        if query_token.is_some_and(|t| !token_ok(&inner, origin, t)) {
            return respond(&mut stream, "401 Unauthorized", "text/plain", "", b"bad token\n");
        }
        // `route` refuses an Origin (browsers send one); the allowlist above already decided.
        let text = String::from_utf8_lossy(&buf[..used]).into_owned();
        let stripped: String = text.split("\r\n").filter(|l| !l.to_ascii_lowercase().starts_with("origin:")).collect::<Vec<_>>().join("\r\n");
        let Ok(Some((head2, _))) = http::parse_head(stripped.as_bytes()) else { return respond(&mut stream, "400 Bad Request", "text/plain", "", b"bad upgrade\n") };
        let info = ServerInfo { product: "pyro-space-daemon", protocol_version: "1", user_agent: "space-daemon", authority: "127.0.0.1" };
        match http::route(&head2, &info) {
            Routed::Upgrade(bytes) => {
                if stream.write_all(&bytes).is_err() {
                    return;
                }
                ws_session(stream, inner, buf[used..].to_vec(), query_token.is_some(), origin.map(str::to_string));
            }
            Routed::Response(b) => {
                let _ = stream.write_all(&b);
            }
        }
        return;
    }
    respond(&mut stream, "404 Not Found", "text/plain", &cors_h, b"not found\n");
}

/// The daemon's own token (daemon.json), or the token paired for exactly this origin.
fn token_ok(inner: &Inner, origin: Option<&str>, token: &str) -> bool {
    if ct_eq(token, &inner.token) {
        return true;
    }
    let p = inner.pairing.lock().unwrap_or_else(|e| e.into_inner());
    origin.and_then(|o| p.tokens.get(o)).is_some_and(|t| ct_eq(token, t))
}

/// A `pair {code}` request: the new token for `origin`, or why not.
fn try_pair(inner: &Inner, origin: &str, code: &str) -> Result<String, (String, u64)> {
    let mut p = inner.pairing.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = p.locked_until {
        if Instant::now() < t {
            return Err(("Too many wrong codes. Wait a moment and try again.".into(), (t - Instant::now()).as_millis() as u64));
        }
        p.locked_until = None;
    }
    if ct_eq(&code.trim().to_ascii_uppercase(), &p.code) {
        let token = random_token();
        p.tokens.insert(origin.to_string(), token.clone());
        p.code = random_code();
        service::write_code_file(&inner.cfg.data_dir, &p.code);
        p.fails = 0;
        save_pairings(&inner.cfg.data_dir, &p.tokens);
        if inner.cfg.print_pairing {
            println!("space-daemon paired {origin}; next pairing code {}", p.code);
        }
        return Ok(token);
    }
    p.fails += 1;
    if p.fails >= 5 {
        p.fails = 0;
        p.code = random_code();
        service::write_code_file(&inner.cfg.data_dir, &p.code);
        p.locked_until = Some(Instant::now() + Duration::from_secs(30));
        if inner.cfg.print_pairing {
            println!("space-daemon pairing locked after 5 wrong codes; new code {}", p.code);
        }
        return Err(("Too many wrong codes. Wait a moment and try again.".into(), 30_000));
    }
    Err(("That code is not right. Check the one the service printed.".into(), 0))
}

/// A page asked for the code to be shown: `(dialog configured, a dialog was started now)`.
fn request_dialog(inner: &Inner, origin: &str) -> (bool, bool) {
    let Some(prompt) = inner.cfg.pairing_prompt.as_ref() else { return (false, false) };
    let p = inner.pairing.lock().unwrap_or_else(|e| e.into_inner());
    if p.locked_until.is_some_and(|t| Instant::now() < t) {
        return (true, false);
    }
    (true, p.gate.request(prompt, origin, &p.code))
}

fn close_frame(code: u16, reason: &str) -> Vec<u8> {
    let mut v = vec![0u8; WS_ROOM];
    v.extend_from_slice(&code.to_be_bytes());
    v.extend_from_slice(reason.as_bytes());
    let s = proto::ws_finish(&mut v, 0x8);
    v.drain(..s);
    v
}

/// Counts a WebSocket session for the idle timer, however `ws_session` ends.
struct ClientGuard<'a>(&'a Inner);

impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        if self.0.clients.fetch_sub(1, Ordering::SeqCst) == 1 {
            *self.0.idle_since.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        }
    }
}

fn ws_session(stream: TcpStream, inner: Arc<Inner>, leftover: Vec<u8>, authed: bool, origin: Option<String>) {
    let conn = Conn::new(inner.cfg.encoding, inner.cfg.max_unacked);
    {
        let mut st = conn.lock();
        st.auto = inner.cfg.auto_encoding;
        st.authed = authed;
    }
    let conn_id = inner.next_conn.fetch_add(1, Ordering::Relaxed);
    inner.clients.fetch_add(1, Ordering::SeqCst);
    let _client = ClientGuard(&inner);
    inner.hub.attach(&conn);
    let Ok(write_half) = stream.try_clone() else { return };
    let w_conn = conn.clone();
    let w_hub = inner.hub.clone();
    let writer = std::thread::Builder::new().name("space-daemon-writer".into()).spawn(move || writer_loop(write_half, w_conn, w_hub));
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
                        if kind == "hello" && v["token"].as_str().is_some_and(|t| token_ok(&inner, origin.as_deref(), t)) {
                            authed = true;
                            conn.lock().authed = true;
                        } else if origin.is_some() && (kind == "hello" || kind == "pair" || kind == "pair.request") {
                            // A page: it may pair. Anything else from it is refused below.
                            if kind == "pair" {
                                match try_pair(&inner, origin.as_deref().unwrap_or(""), v["code"].as_str().unwrap_or("")) {
                                    Ok(token) => {
                                        authed = true;
                                        conn.lock().authed = true;
                                        reply(&conn, &v, json!({"type": "paired", "token": token}));
                                    }
                                    Err((message, retry)) => reply(&conn, &v, json!({"type": "pairFailed", "message": message, "retryInMs": retry})),
                                }
                            } else if kind == "pair.request" {
                                let (dialog, shown) = request_dialog(&inner, origin.as_deref().unwrap_or(""));
                                reply(&conn, &v, json!({"type": "pairPrompt", "dialog": dialog, "shown": shown}));
                            } else {
                                reply(&conn, &v, json!({"type": "needsPairing"}));
                            }
                            continue;
                        } else {
                            conn.lock().ctrl.push(close_frame(1008, "unauthorized"));
                            conn.cv.notify_all();
                            std::thread::sleep(Duration::from_millis(50));
                            break 'outer;
                        }
                    }
                    handle(&inner, &conn, &v, &mut mine, conn_id);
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

pub(super) fn close_one(inner: &Inner, frame: FrameId) {
    match inner.host.remotes.get(frame) {
        Some(r) => {
            inner.host.remotes.unregister(frame);
            r.frame.close();
        }
        None => inner.host.engine.close(frame),
    }
    inner.hub.forget(frame);
    inner.infos.lock().unwrap_or_else(|e| e.into_inner()).remove(&frame);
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

pub(super) fn frame_of(v: &Value) -> Option<FrameId> {
    v["frame"].as_u64().map(|f| f as FrameId)
}

pub(super) fn reply(conn: &Conn, v: &Value, mut body: Value) {
    if let Some(r) = v.get("reqId") {
        body["reqId"] = r.clone();
    }
    conn.send_text(&body.to_string());
}

pub(super) fn fail(conn: &Conn, v: &Value, msg: &str) {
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

fn handle(inner: &Arc<Inner>, conn: &Arc<Conn>, v: &Value, mine: &mut Vec<FrameId>, conn_id: u64) {
    let kind = v["type"].as_str().unwrap_or("");
    match kind {
        "hello" | "config" => {
            let mut s = conn.lock();
            if let Some(e) = v["encoding"].as_str().and_then(Encoding::from_name) {
                s.encoding = e;
                s.auto = false;
            } else if v["encoding"].as_str() == Some("auto") {
                s.auto = true;
            }
            if let Some(n) = v["maxUnacked"].as_u64() {
                s.max_unacked = (n as u32).clamp(1, 64);
            }
            if let Some(n) = v["tile"].as_u64() {
                s.tile = n as u32;
            }
            let body = json!({"type": if kind == "hello" { "welcome" } else { "configured" }, "protocol": PROTOCOL, "version": env!("CARGO_PKG_VERSION"),
                "encoding": if s.auto { "auto".to_string() } else { format!("{:?}", s.encoding).to_lowercase() }, "maxUnacked": s.max_unacked, "tile": s.tile,
                "frames": inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                "frameInfos": frame_infos(inner), "project": project_json(inner), "connId": conn_id,
                "selection": selection_json(inner), "canUndo": inner.session.lock().unwrap_or_else(|e| e.into_inner()).can_undo(), "canRedo": inner.session.lock().unwrap_or_else(|e| e.into_inner()).can_redo()});
            drop(s);
            reply(conn, v, body);
        }
        "openFrame" => {
            let (w, h) = (v["width"].as_u64().unwrap_or(1280) as u32, v["height"].as_u64().unwrap_or(900) as u32);
            let dpr = v["dpr"].as_f64().unwrap_or(1.0);
            let Some(url) = v["url"].as_str() else { return fail(conn, v, "url required") };
            if let Some(id) = v["instance"].as_str() {
                // A frame on another copy of the app: `url` is a path (or a URL whose path is used) on that copy's dev server.
                let Some(inst) = inner.instances.get(id) else { return fail(conn, v, &format!("There is no instance {id}.")) };
                let mobile = v["mobile"].as_bool().unwrap_or(false);
                return match super::instances::open_frame(inner, &inst, url, FrameSpec { url: String::new(), width: w, height: h, scale: dpr, mobile }) {
                    Ok((id, at)) => {
                        inner.hub.dprs.lock().unwrap_or_else(|e| e.into_inner()).insert(id, dpr);
                        inner.infos.lock().unwrap_or_else(|e| e.into_inner()).insert(id, FrameInfo { url: at, width: w, height: h, dpr, mobile, keep: true, state: None });
                        reply(conn, v, json!({"type": "opened", "frame": id, "instance": inst.id, "width": (f64::from(w) * dpr).round() as u32, "height": (f64::from(h) * dpr).round() as u32, "cssWidth": w, "cssHeight": h, "dpr": dpr}));
                        inner.hub.subscribe(conn, id);
                    }
                    Err(e) => fail(conn, v, &e),
                };
            }
            match inner.host.engine.open(FrameSpec { url: url.to_string(), width: w, height: h, scale: dpr, mobile: v["mobile"].as_bool().unwrap_or(false) }) {
                Ok(id) => {
                    let keep = v["keep"].as_bool().unwrap_or(false);
                    if !keep {
                        mine.push(id);
                    }
                    inner.hub.dprs.lock().unwrap_or_else(|e| e.into_inner()).insert(id, dpr);
                    inner.infos.lock().unwrap_or_else(|e| e.into_inner()).insert(id, FrameInfo { url: url.to_string(), width: w, height: h, dpr, mobile: v["mobile"].as_bool().unwrap_or(false), keep, state: None });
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
                if !super::instances::close_instance_frame(inner, f) {
                    close_one(inner, f);
                }
                reply(conn, v, json!({"type": "closed", "frame": f}));
            }
        }
        "resizeFrame" => {
            if let Some(f) = frame_of(v) {
                let (w, h) = (v["width"].as_u64().unwrap_or(1280) as u32, v["height"].as_u64().unwrap_or(900) as u32);
                let dpr = v["dpr"].as_f64().unwrap_or(1.0);
                if inner.host.remotes.contains(f) {
                    return fail(conn, v, "A frame that shows a State has the size it was opened with: show the State again to change it.");
                }
                inner.host.engine.resize(f, w, h, dpr);
                inner.hub.dprs.lock().unwrap_or_else(|e| e.into_inner()).insert(f, dpr);
                if let Some(i) = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&f) {
                    (i.width, i.height, i.dpr) = (w, h, dpr);
                }
                reply(conn, v, json!({"type": "resized", "frame": f, "width": (f64::from(w) * dpr).round() as u32, "height": (f64::from(h) * dpr).round() as u32}));
            }
        }
        "input" => {
            let Some(f) = frame_of(v) else { return };
            let (x, y) = (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
            let (dx, dy) = (v["dx"].as_f64().unwrap_or(0.0), v["dy"].as_f64().unwrap_or(0.0));
            mark_next(conn, &[f], v["tag"].as_u64().unwrap_or(0) as u32);
            let mouse = match v["kind"].as_str().unwrap_or("") {
                "move" => Some(Mouse::Move),
                "down" => Some(Mouse::Down),
                "up" => Some(Mouse::Up),
                "wheel" => Some(Mouse::Wheel),
                "text" => None,
                other => return fail(conn, v, &format!("unknown input kind {other}")),
            };
            let text = v["text"].as_str().unwrap_or("").to_string();
            // A State frame is a page in the fork server: its input goes there.
            if let Some(r) = inner.host.remotes.get(f) {
                let res = match mouse {
                    Some(m) => r.frame.mouse(m, x, y, dx, dy),
                    None => r.frame.text(&text),
                };
                if let Err(e) = res {
                    fail(conn, v, &e);
                }
                return;
            }
            match mouse {
                Some(m) => inner.host.engine.mouse(f, m, x, y, if m == Mouse::Wheel { dx } else { 0.0 }, if m == Mouse::Wheel { dy } else { 0.0 }),
                None => inner.host.engine.text(f, text),
            }
        }
        "hitTest" => {
            let Some(f) = frame_of(v) else { return };
            let t = Instant::now();
            let hit = inner.host.hit_test(f, v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
            let us = t.elapsed().as_micros() as u64;
            let body = match hit {
                Some(h) => {
                    let target = Target::locate(&inner.host, f, &h.path, None).ok().and_then(|t| serde_json::to_value(t).ok());
                    json!({"type": "hit", "frame": f, "us": us, "hit": {"tag": h.tag, "id": h.id, "classes": h.classes, "rect": [h.rect.0, h.rect.1, h.rect.2, h.rect.3], "path": h.path, "source": h.source}, "target": target})
                }
                None => json!({"type": "hit", "frame": f, "us": us, "hit": null}),
            };
            reply(conn, v, body);
        }
        "locate" => {
            let Some(f) = frame_of(v) else { return };
            let path: Vec<u32> = v["path"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
            match Target::locate(&inner.host, f, &path, None) {
                Ok(t) => reply(conn, v, json!({"type": "located", "frame": f, "target": t, "rect": inner.host.rect(f, path).map(|r| [r.0, r.1, r.2, r.3])})),
                Err(e) => fail(conn, v, &e),
            }
        }
        "inspect" => {
            let Some(f) = frame_of(v) else { return };
            let path = node_of(v);
            let t = Instant::now();
            match crate::inspect::inspect(&inner.host, f, &path) {
                Ok(i) => {
                    let target = Target::locate(&inner.host, f, &path, i.component.source.clone()).ok();
                    reply(conn, v, json!({"type": "inspected", "frame": f, "us": t.elapsed().as_micros() as u64, "node": path, "inspection": i, "target": target}));
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "layers" => {
            let Some(f) = frame_of(v) else { return };
            match crate::inspect::layers(&inner.host, f) {
                Ok(l) => reply(conn, v, json!({"type": "layersList", "frame": f, "layers": l, "generation": inner.host.generation(f)})),
                Err(e) => fail(conn, v, &e),
            }
        }
        "select" => {
            let Some(f) = frame_of(v) else { return };
            let path: Option<Vec<u32>> = if v["node"].is_null() && v.get("x").is_none() {
                None
            } else if let (Some(x), Some(y)) = (v["x"].as_f64(), v["y"].as_f64()) {
                match inner.host.hit_test(f, x, y) {
                    Some(h) => Some(h.path),
                    None => None,
                }
            } else {
                Some(node_of(v))
            };
            *inner.selection.lock().unwrap_or_else(|e| e.into_inner()) = path.clone();
            *inner.selection_frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
            let body = selection_json(inner);
            let mut ev = json!({"type": "selectionChanged", "by": conn_id, "frame": f});
            if let (Some(o), Some(sel)) = (ev.as_object_mut(), body.as_object()) {
                for (k, x) in sel {
                    o.insert(k.clone(), x.clone());
                }
            }
            inner.hub.broadcast(&ev.to_string());
            let mut r = ev;
            r["type"] = json!("selected");
            reply(conn, v, r);
        }
        "navigate" => {
            let Some(url) = v["url"].as_str() else { return fail(conn, v, "url required") };
            let frames = match frame_of(v) {
                Some(f) => vec![f],
                None => inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            };
            // A State frame has its route; only the live page navigates.
            let frames: Vec<FrameId> = frames.into_iter().filter(|f| !inner.host.remotes.contains(*f)).collect();
            for f in &frames {
                inner.host.engine.navigate(*f, url.to_string());
                if let Some(i) = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get_mut(f) {
                    i.url = url.to_string();
                }
            }
            if !frames.is_empty() {
                note_visited(inner, url);
            }
            reply(conn, v, json!({"type": "navigated", "frames": frames, "url": url}));
        }
        "subscribe" => {
            let Some(f) = frame_of(v) else { return };
            if inner.live.lock().unwrap_or_else(|e| e.into_inner()).contains(&f) || inner.instances.of_frame(f).is_some() {
                inner.hub.subscribe(conn, f);
                reply(conn, v, json!({"type": "subscribed", "frame": f}));
            } else {
                fail(conn, v, "no such frame");
            }
        }
        "pages.list" => {
            let root = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone());
            let Some(root) = root else { return fail(conn, v, "Open a project first, so Space knows its pages.") };
            let visited = inner.visited.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let (pages, router) = super::pages::routes(&root);
            reply(conn, v, json!({"type": "pages", "pages": pages, "router": router, "visited": visited}));
        }
        "unsubscribe" => {
            let Some(f) = frame_of(v) else { return };
            let was = inner.hub.unsubscribe(conn, f);
            reply(conn, v, json!({"type": "unsubscribed", "frame": f, "was": was}));
        }
        "project.open" => {
            let Some(path) = v["path"].as_str() else { return fail(conn, v, "path required") };
            let root = match std::path::Path::new(path).canonicalize() {
                Ok(r) if r.is_dir() => r,
                _ => return fail(conn, v, &format!("{path} is not a folder")),
            };
            let given = v["devUrl"].as_str().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
            let outcome = open_project(inner, root, given, conn_id);
            reply(conn, v, json!({"type": "project", "project": project_json(inner), "changed": outcome.changed, "discardedEdits": outcome.discarded}));
        }
        "project.get" => reply(conn, v, json!({"type": "project", "project": project_json(inner)})),
        "devServer.get" => reply(conn, v, json!({"type": "devServer", "project": project_json(inner)["root"], "devServer": inner.dev.json(inner)})),
        "devServer.restart" => match super::dev::restart(inner) {
            Ok(()) => reply(conn, v, json!({"type": "devServer", "devServer": inner.dev.json(inner)})),
            Err(e) => fail(conn, v, &e),
        },
        "devServer.stop" => {
            super::dev::stop(inner);
            reply(conn, v, json!({"type": "devServer", "devServer": inner.dev.json(inner)}));
        }
        "devServer.output" => {
            let max = v["max"].as_u64().unwrap_or(200).min(500) as usize;
            let root = project_json(inner)["root"].as_str().map(str::to_string);
            let lines = root.map(|r| inner.dev.servers.output(&r, "", max)).unwrap_or_default();
            reply(conn, v, json!({"type": "devServerOutput", "lines": lines}));
        }
        "devServer.setCommand" => {
            let Some(root) = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone()) else { return fail(conn, v, "Open a project first.") };
            let command = v["command"].as_str().map(str::trim).filter(|c| !c.is_empty());
            super::dev::save_command(&inner.cfg.data_dir, &root, command);
            // Setting a command means "run this": stop what we started, and start it. Clearing goes back to looking.
            super::dev::stop_started(inner);
            server_dev_url_none(inner);
            super::dev::begin(inner, root, command.is_some());
            reply(conn, v, json!({"type": "devServer", "devServer": inner.dev.json(inner), "command": command}));
        }
        "devServer.command" => {
            let Some(root) = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone()) else { return fail(conn, v, "Open a project first.") };
            let saved = super::dev::load_commands(&inner.cfg.data_dir).get(root.to_string_lossy().as_ref()).cloned();
            let plan = super::dev::plan_for(&root, saved.as_deref());
            reply(conn, v, json!({"type": "devServerCommand", "override": saved, "plan": plan.as_ref().ok().map(|p| json!({"command": p.command, "cwd": p.cwd, "source": p.source})), "error": plan.err()}));
        }
        "undo" | "redo" => {
            let tag = v["id"].as_u64().unwrap_or(0) as u32;
            let inst = match instance_of(inner, v) {
                Ok(i) => i,
                Err(e) => return fail(conn, v, &e),
            };
            let frames = frames_of(inner, inst.as_deref());
            mark_next(conn, &frames, tag);
            *inner.last_edit.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            let r = {
                let mut s = session_of(inner, inst.as_deref()).lock().unwrap_or_else(|e| e.into_inner());
                if kind == "undo" { s.undo(&inner.host) } else { s.redo(&inner.host) }
            };
            match r {
                Ok(rep) => {
                    // The state of the session it ran on (an instance's own, or the user's), in the reply too.
                    let (can_undo, can_redo, pending) = {
                        let s = session_of(inner, inst.as_deref()).lock().unwrap_or_else(|e| e.into_inner());
                        (s.can_undo(), s.can_redo(), s.pending().len())
                    };
                    let done = json!({"type": if kind == "undo" { "undone" } else { "redone" }, "id": tag, "frames": rep.frames.iter().map(|(f, ok, miss)| json!([f, ok, miss])).collect::<Vec<_>>(),
                        "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "instance": inst.as_ref().map(|i| i.id.clone())});
                    reply(conn, v, done);
                    if let Some(i) = &inst {
                        super::instances::announce(inner, i);
                        return;
                    }
                    inner.hub.broadcast(&json!({"type": "editApplied", "kind": kind, "by": conn_id, "id": tag, "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "selection": selection_json(inner)}).to_string());
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "commitEdits" if v["instance"].is_string() => commit_instance(inner, conn, v),
        "commitEdits" => {
            let Some(root) = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone()) else {
                return reply(conn, v, json!({"type": "committed", "written": [], "refusals": [], "error": "Open a project first, so Space knows where its source files are."}));
            };
            if inner.committing.swap(true, Ordering::SeqCst) {
                return fail(conn, v, "A save is already running.");
            }
            let (inner2, conn2, v2) = (inner.clone(), conn.clone(), v.clone());
            let timeout = Duration::from_millis(v["timeoutMs"].as_u64().unwrap_or(8000));
            let _ = std::thread::Builder::new().name("space-daemon-commit".into()).spawn(move || {
                let mut opts = crate::writeback::Options::default();
                {
                    let all = inner2.all_scope.lock().unwrap_or_else(|e| e.into_inner());
                    for c in inner2.session.lock().unwrap_or_else(|e| e.into_inner()).pending() {
                        if c.intent.target().and_then(source_key).is_some_and(|k| all.contains(&k)) {
                            opts.choices.insert(c.id, crate::writeback::Choice::AllInstances);
                        }
                    }
                }
                let out = crate::writeback::roundtrip::apply(&inner2.session, &inner2.host, &root, &opts, timeout);
                inner2.committing.store(false, Ordering::SeqCst);
                *inner2.last_edit.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                let rel = |p: &std::path::Path| p.strip_prefix(&root).unwrap_or(p).to_string_lossy().into_owned();
                let (can_undo, can_redo, pending) = session_state(&inner2);
                let refusals: Vec<Value> = out.plan.refusals.iter().map(|r| json!({"change": r.change, "kind": r.kind, "reason": r.reason, "at": r.at})).collect();
                let diffs: Vec<Value> = out.plan.preview().iter().map(|d| json!({"file": rel(&d.file), "diff": d.diff})).collect();
                let written: Vec<String> = out.written.iter().map(|p| rel(p)).collect();
                let summary = if let Some(e) = &out.error {
                    format!("Nothing was saved: {e}")
                } else if written.is_empty() {
                    match out.plan.refusals.first() {
                        Some(r) => format!("Nothing was saved. {}", r.reason),
                        None => "There is nothing to save.".to_string(),
                    }
                } else {
                    format!("Saved to {}.", written.join(", "))
                };
                reply(&conn2, &v2, json!({"type": "committed", "written": written, "refusals": refusals, "diffs": diffs, "notes": out.plan.notes.iter().map(|n| json!({"change": n.change, "text": n.text, "at": n.at})).collect::<Vec<_>>(),
                    "formatter": out.format.tool, "formatError": out.format.error, "hmr": out.hmr, "kept": out.kept, "error": out.error, "summary": summary, "canUndo": can_undo, "canRedo": can_redo, "pending": pending}));
                inner2.hub.broadcast(&json!({"type": "editApplied", "kind": "commit", "by": conn_id, "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "selection": selection_json(&inner2)}).to_string());
                if !out.written.is_empty() {
                    super::states::app_changed(&inner2);
                    inner2.hub.broadcast(&json!({"type": "hmrReloaded", "frames": inner2.live.lock().unwrap_or_else(|e| e.into_inner()).clone(), "hmr": out.hmr, "source": "commit"}).to_string());
                }
            });
        }
        "edit" => {
            let tag = v["id"].as_u64().unwrap_or(0) as u32;
            let intents: Vec<EditIntent> = match serde_json::from_value(v["intents"].clone()) {
                Ok(i) => i,
                Err(e) => return fail(conn, v, &format!("intents: {e}")),
            };
            if v["scope"].as_str() == Some("all") {
                let mut all = inner.all_scope.lock().unwrap_or_else(|e| e.into_inner());
                for i in &intents {
                    if let Some(key) = i.target().and_then(source_key) {
                        all.insert(key);
                    }
                }
            }
            let inst = match instance_of(inner, v) {
                Ok(i) => i,
                Err(e) => return fail(conn, v, &e),
            };
            let frames = frames_of(inner, inst.as_deref());
            mark_next(conn, &frames, tag);
            let t = Instant::now();
            *inner.last_edit.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            let r = {
                let mut s = session_of(inner, inst.as_deref()).lock().unwrap_or_else(|e| e.into_inner());
                // An edit made while Before shows lands on the overrides: they come back on first.
                if s.view() == crate::edit::View::Before {
                    let _ = s.set_view(&inner.host, crate::edit::View::After);
                    inner.hub.broadcast(&json!({"type": "editViewChanged", "by": conn_id, "view": "after"}).to_string());
                }
                s.apply(&inner.host, intents, v["coalesce"].as_bool().unwrap_or(false))
            };
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            match r {
                Ok(rep) => {
                    if let Some(i) = &inst {
                        let s = i.session.lock().unwrap_or_else(|e| e.into_inner());
                        let (can_undo, can_redo, pending) = (s.can_undo(), s.can_redo(), s.pending().len());
                        drop(s);
                        reply(conn, v, json!({"type": "editDone", "id": tag, "ms": ms, "instance": i.id, "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "frames": rep.frames.iter().map(|(f, ok, miss)| json!([f, ok, miss])).collect::<Vec<_>>(), "skipped": rep.skipped.iter().map(|(f, e)| json!([f, e])).collect::<Vec<_>>()}));
                        super::instances::announce(inner, i);
                        return;
                    }
                    let (can_undo, can_redo, pending) = session_state(inner);
                    reply(conn, v, json!({"type": "editDone", "id": tag, "ms": ms, "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "frames": rep.frames.iter().map(|(f, ok, miss)| json!([f, ok, miss])).collect::<Vec<_>>(), "skipped": rep.skipped.iter().map(|(f, e)| json!([f, e])).collect::<Vec<_>>()}));
                    // Everyone else's panels follow; the sender has its own reply.
                    inner.hub.broadcast(&json!({"type": "editApplied", "kind": "edit", "by": conn_id, "id": tag, "intents": v["intents"], "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "selection": selection_json(inner)}).to_string());
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "edits.view" => {
            // Before: every override off in every frame (the page as its source says); After: on. Split is the
            // client's: it shows After and keeps the Before pixels it saw.
            let view = match v["view"].as_str() {
                Some("before") => crate::edit::View::Before,
                Some("after") => crate::edit::View::After,
                Some("split") => crate::edit::View::Split,
                _ => return fail(conn, v, "view: before, after or split"),
            };
            let tag = v["id"].as_u64().unwrap_or(0) as u32;
            let inst = match instance_of(inner, v) {
                Ok(i) => i,
                Err(e) => return fail(conn, v, &e),
            };
            let frames = frames_of(inner, inst.as_deref());
            mark_next(conn, &frames, tag);
            let r = session_of(inner, inst.as_deref()).lock().unwrap_or_else(|e| e.into_inner()).set_view(&inner.host, view);
            match r {
                Ok(rep) => {
                    let name = v["view"].as_str().unwrap_or("after");
                    reply(conn, v, json!({"type": "editView", "id": tag, "view": name, "frames": rep.frames.iter().map(|(f, ok, miss)| json!([f, ok, miss])).collect::<Vec<_>>()}));
                    inner.hub.broadcast(&json!({"type": "editViewChanged", "by": conn_id, "view": name}).to_string());
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "tokens.list" => {
            // The design tokens (custom properties declared on the root, Tailwind v4 `@theme` included) as `frame`
            // (default: the first live frame) shows them, with the file that declares each, relative to the project.
            let f = frame_of(v).or_else(|| inner.live.lock().unwrap_or_else(|e| e.into_inner()).first().copied());
            let Some(f) = f else { return fail(conn, v, "Open a frame first.") };
            let root = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone());
            let r = inner.session.lock().unwrap_or_else(|e| e.into_inner()).tokens(&inner.host, f);
            match r {
                Ok(tokens) => {
                    let list: Vec<Value> = tokens
                        .into_iter()
                        .map(|t| {
                            let file = t.file.map(|p| match &root {
                                Some(r) => Path::new(&p).strip_prefix(r).map(|x| x.to_string_lossy().into_owned()).unwrap_or(p),
                                None => p,
                            });
                            json!({"name": t.name, "group": t.group, "value": t.value, "dark": t.dark, "resolved": t.resolved, "usage": t.usage,
                                "file": file, "line": t.line, "old": t.changed.as_ref().map(|c| c.0.clone()), "new": t.changed.map(|c| c.1)})
                        })
                        .collect();
                    reply(conn, v, json!({"type": "tokens", "frame": f, "tokens": list}));
                }
                Err(e) => fail(conn, v, &e),
            }
        }
        "git.info" | "instances.list" => reply(conn, v, json!({"type": "gitInfo", "git": super::instances::git_info(inner)})),
        "instance.start" => {
            // Only the base branch for now; a variant starts with variant.create / variant.open.
            let idle = v["idleSeconds"].as_u64().map(Duration::from_secs);
            match super::instances::start_base(inner, idle) {
                Ok(i) => reply(conn, v, json!({"type": "instance", "instance": i.json()})),
                Err(e) => fail(conn, v, &e),
            }
        }
        "instance.get" => match v["instance"].as_str().and_then(|id| inner.instances.get(id)) {
            Some(i) => reply(conn, v, json!({"type": "instance", "instance": i.json()})),
            None => reply(conn, v, json!({"type": "instance", "instance": null})),
        },
        "instance.stop" => {
            let Some(id) = v["instance"].as_str() else { return fail(conn, v, "instance required") };
            let (inner2, conn2, v2, id) = (inner.clone(), conn.clone(), v.clone(), id.to_string());
            std::thread::spawn(move || {
                let was = super::instances::stop(&inner2, &id).is_some();
                reply(&conn2, &v2, json!({"type": "instanceStopped", "instance": id, "was": was}));
            });
        }
        "variant.create" | "variant.open" | "variant.keep" | "variant.park" | "variant.discard" => {
            let (inner2, conn2, v2, kind) = (inner.clone(), conn.clone(), v.clone(), kind.to_string());
            let had = session_state(inner).2;
            std::thread::spawn(move || {
                let i = &inner2;
                let r: Result<Value, String> = match kind.as_str() {
                    "variant.create" => super::instances::create_variant(i, v2["name"].as_str().unwrap_or("Variant")).map(|x| json!({"type": "variant", "instance": x.json(), "moved": had})),
                    "variant.open" => super::instances::open_variant(i, v2["branch"].as_str().unwrap_or("")).map(|x| json!({"type": "variant", "instance": x.json()})),
                    "variant.keep" => super::instances::keep(i, v2["branch"].as_str().unwrap_or("")).map(|files| json!({"type": "variantKept", "branch": v2["branch"], "files": files})),
                    "variant.park" => {
                        super::instances::park(i, v2["branch"].as_str().unwrap_or(""));
                        Ok(json!({"type": "variantParked", "branch": v2["branch"]}))
                    }
                    _ => super::instances::discard(i, v2["branch"].as_str().unwrap_or("")).map(|()| json!({"type": "variantDiscarded", "branch": v2["branch"]})),
                };
                match r {
                    Ok(body) => {
                        if kind == "variant.create" && had > 0 {
                            let (can_undo, can_redo, pending) = session_state(i);
                            i.hub.broadcast(&json!({"type": "editApplied", "kind": "moved", "by": conn_id, "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "selection": selection_json(i)}).to_string());
                        }
                        reply(&conn2, &v2, body);
                        i.hub.broadcast(&json!({"type": "variantsChanged", "git": super::instances::git_info(i)}).to_string());
                    }
                    Err(e) => fail(&conn2, &v2, &e),
                }
            });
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
        k if k.starts_with("states.") => super::states::handle(inner, conn, v),
        other => fail(conn, v, &format!("unknown message type {other:?}")),
    }
}

/// The instance a message names with `instance` (`None`: the user's own app).
fn instance_of(inner: &Inner, v: &Value) -> Result<Option<Arc<super::instances::Instance>>, String> {
    match v["instance"].as_str() {
        None => Ok(None),
        Some(id) => inner.instances.get(id).map(Some).ok_or_else(|| format!("There is no instance {id}.")),
    }
}

fn frames_of(inner: &Inner, inst: Option<&super::instances::Instance>) -> Vec<FrameId> {
    match inst {
        Some(i) => i.frames.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        None => inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }
}

fn session_of<'a>(inner: &'a Inner, inst: Option<&'a super::instances::Instance>) -> &'a Mutex<EditSession> {
    match inst {
        Some(i) => &i.session,
        None => &inner.session,
    }
}

/// Save in a variant's frames: write into its worktree, then commit what was written on the variant branch.
fn commit_instance(inner: &Arc<Inner>, conn: &Arc<Conn>, v: &Value) {
    let inst = match instance_of(inner, v) {
        Ok(Some(i)) => i,
        Ok(None) | Err(_) => return fail(conn, v, "There is no such instance."),
    };
    if inst.kind != "variant" {
        return fail(conn, v, "Only a variant's edits can be saved; the base branch is read-only.");
    }
    if inst.committing.swap(true, Ordering::SeqCst) {
        return fail(conn, v, "A save is already running.");
    }
    let (inner2, conn2, v2) = (inner.clone(), conn.clone(), v.clone());
    let timeout = Duration::from_millis(v["timeoutMs"].as_u64().unwrap_or(8000));
    let _ = std::thread::Builder::new().name("space-daemon-commit-variant".into()).spawn(move || {
        let out = crate::writeback::roundtrip::apply(&inst.session, &inner2.host, &inst.dir, &crate::writeback::Options::default(), timeout);
        let rel = |p: &std::path::Path| p.strip_prefix(&inst.dir).unwrap_or(p).to_string_lossy().into_owned();
        let written: Vec<String> = out.written.iter().map(|p| rel(p)).collect();
        let refusals: Vec<Value> = out.plan.refusals.iter().map(|r| json!({"change": r.change, "kind": r.kind, "reason": r.reason, "at": r.at})).collect();
        let commit = super::instances::commit_saved(&inst, &out.written, &format!("Edit {}", written.join(", ")));
        let mut error = out.error.clone();
        let mut summary = match (&commit, &out.error) {
            (Ok(Some(_)), _) => format!("Saved to {} on {}.", written.join(", "), inst.branch),
            (_, Some(e)) => format!("Nothing was saved: {e}"),
            _ if written.is_empty() => out.plan.refusals.first().map(|r| format!("Nothing was saved. {}", r.reason)).unwrap_or_else(|| "There is nothing to save.".into()),
            _ => format!("Saved to {} on {}.", written.join(", "), inst.branch),
        };
        if let Err(e) = &commit {
            summary = format!("{summary} The commit on {} failed: {e}", inst.branch);
        }
        // An edit whose file was written and committed is saved: it leaves the session and is counted once, in the
        // commit. One the page did not confirm (it showed another value, or did not take the new source in time) goes
        // too, its override with it, so the frames show what was committed; the reply says what differed.
        let written_ids = out.plan.written();
        let unconfirmed: Vec<u64> = out.kept.iter().copied().filter(|id| written_ids.contains(id)).collect();
        if matches!(commit, Ok(Some(_))) && !unconfirmed.is_empty() {
            {
                let mut s = inst.session.lock().unwrap_or_else(|e| e.into_inner());
                let _ = s.release(&inner2.host, &unconfirmed);
                s.forget(&unconfirmed);
            }
            for x in out.verified.iter().filter(|x| !x.ok) {
                summary.push_str(&format!(" The page shows {} where the edit set {}.", x.actual.as_deref().unwrap_or("nothing"), x.expected.as_deref().unwrap_or("nothing")));
            }
            if !out.hmr {
                let frames = inst.frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
                crate::writeback::roundtrip::reload_frames(&inner2.host, &frames, timeout);
                error = Some("The page did not take the new source in time, so the variant's frames were reloaded to show what was committed.".into());
                summary.push_str(" The page did not take the new source in time, so the frames were reloaded.");
            }
        }
        inst.committing.store(false, Ordering::SeqCst);
        let s = inst.session.lock().unwrap_or_else(|e| e.into_inner());
        let (can_undo, can_redo, pending) = (s.can_undo(), s.can_redo(), s.pending().len());
        drop(s);
        let verified: Vec<Value> = out.verified.iter().map(|x| json!({"change": x.change, "ok": x.ok, "expected": x.expected, "actual": x.actual})).collect();
        reply(&conn2, &v2, json!({"type": "committed", "instance": inst.id, "written": written, "refusals": refusals, "commit": commit.ok().flatten(), "error": error, "summary": summary,
            "canUndo": can_undo, "canRedo": can_redo, "pending": pending, "hmr": out.hmr, "verified": verified, "unconfirmed": unconfirmed}));
        super::instances::announce(&inner2, &inst);
    });
}

fn node_of(v: &Value) -> Vec<u32> {
    let a = if v["node"].is_array() { &v["node"] } else { &v["path"] };
    a.as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default()
}

pub(super) fn session_state(inner: &Inner) -> (bool, bool, usize) {
    let s = inner.session.lock().unwrap_or_else(|e| e.into_inner());
    (s.can_undo(), s.can_redo(), s.pending().len())
}

struct Opened {
    changed: bool,
    discarded: usize,
}

fn dev_urls_path(dir: &Path) -> PathBuf {
    dir.join("projects.json")
}

fn load_dev_urls(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(dev_urls_path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_dev_urls(dir: &Path, urls: &HashMap<String, String>) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dev_urls_path(dir)) {
        let _ = f.write_all(serde_json::to_string(urls).unwrap_or_default().as_bytes());
    }
}

/// Opens `root` as the project (`project.open`). The dev URL is the one given; else the one the open
/// project already has; else the one remembered for this folder (`<data-dir>/projects.json`) if it still answers.
/// With none of them, the service finds a running dev server for the folder or starts one (`dev.rs`): the reply
/// has no `devUrl` yet and `devServer` events follow.
///
/// Asking for what is already open changes nothing, so a page may send it on every connect. A real
/// change (another folder, or another dev URL) starts the project over: what the service started for the
/// old project is stopped, the old project's States and the frames that show them go, the edit session
/// (undo, redo, unsaved edits) and the selection are cleared, and the live frames load the new dev URL, or
/// close when there is none yet. Clients are told with `projectChanged`, and, when there was something to clear,
/// `editApplied` (kind `reset`) and `selectionChanged`, and `framesChanged` when the frames closed.
fn open_project(inner: &Arc<Inner>, root: PathBuf, given: Option<String>, conn_id: u64) -> Opened {
    let dir = &inner.cfg.data_dir;
    let mut remembered = load_dev_urls(dir);
    let key = root.to_string_lossy().into_owned();
    let current = inner.project.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let kept = current.as_ref().filter(|c| c.root == root).and_then(|c| c.dev_url.clone());
    let from_memory = || remembered.get(&key).filter(|u| super::dev::url_alive(u)).cloned();
    let dev_url = given.clone().or(kept).or_else(from_memory);
    if let Some(u) = &given {
        if remembered.get(&key) != Some(u) {
            remembered.insert(key, u.clone());
            save_dev_urls(dir, &remembered);
        }
    }
    if current.as_ref().is_some_and(|c| c.root == root && c.dev_url == dev_url) {
        if given.is_some() {
            inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&super::dev::DevState { status: "ready", url: dev_url, how: Some("manual"), ..Default::default() });
        }
        return Opened { changed: false, discarded: 0 };
    }
    if current.as_ref().is_some_and(|c| c.root != root) {
        super::instances::stop_all(inner);
    }
    *inner.project.lock().unwrap_or_else(|e| e.into_inner()) = Some(Project { root: root.clone(), dev_url: dev_url.clone() });
    super::states::project_changed(inner);
    let live: Vec<FrameId> = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (discarded, had_history) = {
        let mut s = inner.session.lock().unwrap_or_else(|e| e.into_inner());
        let n = s.pending().len();
        let had = s.can_undo() || s.can_redo() || n > 0;
        *s = EditSession::new(live.clone());
        (n, had)
    };
    let had_selection = inner.selection.lock().unwrap_or_else(|e| e.into_inner()).take().is_some();
    match &dev_url {
        Some(url) => {
            // Whatever the service started for the old project goes (in the background: the reply does not wait for it).
            let i = inner.clone();
            std::thread::spawn(move || super::dev::stop_started(&i));
            let how = if given.is_some() { "manual" } else { "found" };
            inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&super::dev::DevState { status: "ready", url: Some(url.clone()), how: Some(how), ..Default::default() });
            for f in &live {
                inner.host.engine.navigate(*f, url.clone());
                if let Some(i) = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get_mut(f) {
                    i.url = url.clone();
                }
            }
        }
        None => {
            for f in &live {
                close_one(inner, *f);
            }
        }
    }
    inner.hub.broadcast(&json!({"type": "projectChanged", "project": project_json(inner), "discardedEdits": discarded}).to_string());
    if had_history {
        inner.hub.broadcast(&json!({"type": "editApplied", "kind": "reset", "by": conn_id, "canUndo": false, "canRedo": false, "pending": 0, "selection": {"path": null}}).to_string());
    }
    if had_selection {
        inner.hub.broadcast(&json!({"type": "selectionChanged", "by": conn_id, "path": null}).to_string());
    }
    if dev_url.is_none() {
        inner.hub.broadcast(&json!({"type": "framesChanged", "frameInfos": frame_infos(inner), "replaced": []}).to_string());
        super::dev::begin(inner, root, false);
    }
    Opened { changed: true, discarded }
}

/// The dev server is known (found, or started by the service): the project uses it and its live frames load it.
pub(super) fn set_dev_url(inner: &Arc<Inner>, url: String) {
    {
        let mut p = inner.project.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p) = p.as_mut() else { return };
        if p.dev_url.as_deref() == Some(url.as_str()) {
            return;
        }
        p.dev_url = Some(url.clone());
    }
    // The project's States may have been set up while the address was still unknown.
    if let Some(c) = inner.states.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        c.set_app_url(Some(&url));
    }
    let live: Vec<FrameId> = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for f in &live {
        inner.host.engine.navigate(*f, url.clone());
        if let Some(i) = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get_mut(f) {
            i.url = url.clone();
        }
    }
    inner.hub.broadcast(&json!({"type": "projectChanged", "project": project_json(inner), "discardedEdits": 0}).to_string());
}

/// The dev server is gone (stopped, failed): the project has no URL. Frames stay as they are.
pub(super) fn set_dev_url_none(inner: &Arc<Inner>) {
    server_dev_url_none(inner);
    inner.hub.broadcast(&json!({"type": "projectChanged", "project": project_json(inner), "discardedEdits": 0}).to_string());
}

fn server_dev_url_none(inner: &Inner) {
    if let Some(p) = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        p.dev_url = None;
    }
    if let Some(c) = inner.states.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        c.set_app_url(None);
    }
}

pub(super) fn project_json(inner: &Inner) -> Value {
    let p = inner.project.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match p {
        Some(p) => json!({"root": p.root, "devUrl": p.dev_url, "devServer": inner.dev.json(inner)}),
        None => Value::Null,
    }
}

/// The device class of a frame's CSS width, as the Design page labels its columns.
pub(super) fn device_of(css_width: u32) -> &'static str {
    match css_width {
        0..=480 => "phone",
        481..=900 => "tablet",
        _ => "desktop",
    }
}

pub(super) fn frame_infos(inner: &Inner) -> Vec<Value> {
    let live = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let infos = inner.infos.lock().unwrap_or_else(|e| e.into_inner());
    live.iter()
        .filter_map(|f| infos.get(f).map(|i| json!({"frame": f, "url": i.url, "cssWidth": i.width, "cssHeight": i.height, "dpr": i.dpr, "mobile": i.mobile, "width": (f64::from(i.width) * i.dpr).round() as u32, "height": (f64::from(i.height) * i.dpr).round() as u32, "keep": i.keep, "state": i.state, "device": device_of(i.width)})))
        .collect()
}

/// The selection as clients draw it: the path, the target of an edit, where the element is in
/// every frame (CSS px `[x, y, w, h]` of that frame's viewport), and what the inspector says of it.
pub(super) fn selection_json(inner: &Inner) -> Value {
    let Some(path) = inner.selection.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return json!({"path": null}) };
    // A selection made in an instance's frame (a variant) is that instance's: its rects are in its frames.
    let at = *inner.selection_frame.lock().unwrap_or_else(|e| e.into_inner());
    let inst = at.and_then(|f| inner.instances.of_frame(f));
    let mut frames = frames_of(inner, inst.as_deref());
    if let (Some(f), Some(_)) = (at, inst.as_ref()) {
        // The frame it was made in first, so the target is read where the user clicked.
        frames.retain(|x| *x != f);
        frames.insert(0, f);
    }
    let instance = inst.as_ref().map(|i| i.id.clone());
    let mut rects = serde_json::Map::new();
    for f in &frames {
        if let Some(r) = inner.host.rect(*f, path.clone()) {
            rects.insert(f.to_string(), json!([r.0, r.1, r.2, r.3]));
        }
    }
    let target = frames.first().and_then(|f| {
        let src = crate::inspect::inspect(&inner.host, *f, &path).ok().and_then(|i| i.component.source);
        Target::locate(&inner.host, *f, &path, src).ok()
    });
    if target.is_none() {
        return json!({"path": null});
    }
    json!({"path": path, "target": target, "rects": rects, "instance": instance})
}

/// The page in `frame` changed: when it is on another address now (a link, the app's router), the
/// frame's `url` follows and everyone hears `frameNavigated {frame, url}`. Live frames only (a State has its route).
fn track_url(inner: &Inner, frame: FrameId) {
    let showing_state = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get(&frame).map(|i| i.state.is_some());
    if showing_state != Some(false) {
        return;
    }
    let Ok(href) = inner.host.query(frame, "location.href".into()) else { return };
    let Ok(url) = serde_json::from_str::<String>(&href) else { return };
    let moved = {
        let mut infos = inner.infos.lock().unwrap_or_else(|e| e.into_inner());
        match infos.get_mut(&frame) {
            Some(i) if i.url != url && url.starts_with("http") => {
                i.url = url.clone();
                true
            }
            _ => false,
        }
    };
    if moved {
        note_visited(inner, &url);
        inner.hub.broadcast(&json!({"type": "frameNavigated", "frame": frame, "url": url}).to_string());
    }
}

/// `file:line:column` of where an edit target is written, when known.
fn source_key(t: &crate::edit::Target) -> Option<String> {
    t.source.as_ref().map(|s| format!("{}:{}:{}", s.file, s.line, s.column))
}

/// Remembers the path of `url` for `pages.list` (at most 50, newest last).
pub(super) fn note_visited(inner: &Inner, url: &str) {
    let path = super::pages::path_of(url);
    let mut v = inner.visited.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|p| *p != path);
    v.push(path);
    if v.len() > 50 {
        v.remove(0);
    }
}

/// Watches the pages: a change of a frame's generation that no edit of ours explains is the dev
/// server's HMR (or a reload); clients are told so they refetch layers and the selection.
fn monitor_loop(inner: Arc<Inner>) {
    let mut last: HashMap<FrameId, u64> = HashMap::new();
    let mut lost = HashMap::new();
    let mut tick = 0u32;
    while !inner.stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(250));
        tick = tick.wrapping_add(1);
        super::instances::maintain(&inner, &mut lost);
        if let Some(limit) = inner.cfg.idle_exit {
            if inner.clients.load(Ordering::SeqCst) == 0 && inner.idle_since.lock().unwrap_or_else(|e| e.into_inner()).elapsed() >= limit {
                inner.idle_expired.store(true, Ordering::SeqCst);
            }
        }
        if tick % 8 == 0 {
            // States changed on disk (git, an agent): the core tells its listener, which tells the clients.
            super::states::rescan(&inner);
        }
        if inner.committing.load(Ordering::SeqCst) {
            continue;
        }
        let frames = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        last.retain(|f, _| frames.contains(f));
        let mut changed = Vec::new();
        for f in frames {
            let Some(g) = inner.host.generation(f) else { continue };
            if last.insert(f, g).is_some_and(|old| old != g) {
                changed.push(f);
            }
        }
        for f in &changed {
            track_url(&inner, *f);
        }
        if changed.is_empty() || inner.last_edit.lock().unwrap_or_else(|e| e.into_inner()).elapsed() < Duration::from_millis(900) {
            continue;
        }
        let hub = inner.hub.clone();
        hub.broadcast(&json!({"type": "hmrReloaded", "frames": changed, "source": "page"}).to_string());
        for f in &changed {
            hub.broadcast(&json!({"type": "layersChanged", "frame": f}).to_string());
        }
        // The selected element may have moved or gone.
        let had = inner.selection.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if had {
            let sel = selection_json(&inner);
            if sel["path"].is_null() {
                *inner.selection.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            let mut ev = json!({"type": "selectionChanged", "by": 0, "refreshed": true});
            if let (Some(o), Some(b)) = (ev.as_object_mut(), sel.as_object()) {
                for (k, x) in b {
                    o.insert(k.clone(), x.clone());
                }
            }
            hub.broadcast(&ev.to_string());
        }
    }
}
