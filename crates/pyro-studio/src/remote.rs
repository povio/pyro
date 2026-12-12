//! Frames of forked pages, out of process.
//!
//! A State is a fork-mode profile of a `pyro serve --fork` server ([`Server`]): the app booted
//! once in a template process, and every frame of it a `fork()` of that template. A fork is a
//! whole process, so its pixels cross a process boundary: each [`RemoteFrame`] is one CDP
//! connection to `?profile=<id>` and one file mapped by both sides. The fork writes each frame
//! into the file (`Page.startScreencast {format: "rgba", shm}`), names it with a small
//! `Pyro.screencastFrame` event and waits for the ack; the frame's reader thread hands the mapped
//! pixels to the same [`Sink`] as in-process frames and acks. Input and edits go the other way
//! as CDP commands.
//!
//! The CDP client here is blocking and minimal: a WebSocket over a `TcpStream` (text frames
//! only; the pixels never travel on it), one reader thread per connection.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::engine::{FrameId, FrameSpec, FrameUpdate, Mouse, Sink, StatsBook};

/// The fork's `copyMs` of each frame's latest event (`FrameUpdate::raster_ms` has it folded in).
static LAST_COPY_MS: std::sync::LazyLock<Mutex<HashMap<FrameId, f64>>> = std::sync::LazyLock::new(Mutex::default);

/// The time the fork spent copying `frame`'s latest update into the shared file; call it from
/// `Sink::frame`, which runs right after it is recorded.
pub fn last_copy_ms(frame: FrameId) -> f64 {
    LAST_COPY_MS.lock().unwrap().get(&frame).copied().unwrap_or(0.0)
}

/// The shared file's header (`crates/pyro-cdp/src/engine/screencast.rs`, `SHM_MAGIC`).
const SHM_MAGIC: &[u8; 4] = b"PYSF";
const SHM_HEADER: usize = 64;
/// How long a command may take to answer.
/// The largest frame file made when a page lays out larger than the viewport.
const MAX_FRAME_BYTES: u64 = 512 * 1024 * 1024;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a command may take to change its frame's pixels and still count as their cause.
const CAUSE_EXPIRES: Duration = Duration::from_millis(100);

/// When the oldest command that should change a frame's pixels ran, until a frame answers it.
type Cause = (Mutex<Option<Instant>>, Condvar);

type OnEvent = Box<dyn FnMut(&Conn, &Value) + Send>;

/// A CDP connection: commands from any thread, replies and events read on a thread of its own.
pub struct Conn {
    out: Mutex<TcpStream>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, Sender<Value>>>,
    mask: AtomicU64,
}

impl Conn {
    /// Connects to `ws://127.0.0.1:<port><path>`; `on_event` runs on the reader thread.
    pub fn connect(port: u16, path: &str, mut on_event: OnEvent) -> Result<Arc<Conn>, String> {
        let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect: {e}"))?;
        let _ = stream.set_nodelay(true);
        let mut out = stream.try_clone().map_err(|e| e.to_string())?;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: cHlyby1zdHVkaW8tZnJhbQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        out.write_all(request.as_bytes()).map_err(|e| format!("handshake: {e}"))?;
        let mut reader = BufReader::with_capacity(64 * 1024, stream);
        let mut status = String::new();
        reader.read_line(&mut status).map_err(|e| format!("handshake: {e}"))?;
        if !status.contains(" 101") {
            return Err(format!("handshake refused: {}", status.trim()));
        }
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).map_err(|e| format!("handshake: {e}"))?;
            if n == 0 || line == "\r\n" {
                break;
            }
        }
        let conn = Arc::new(Conn {
            out: Mutex::new(out),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            mask: AtomicU64::new(0x9e37_79b9_7f4a_7c15),
        });
        let weak = Arc::downgrade(&conn);
        std::thread::Builder::new()
            .name("pyro-studio-cdp".into())
            .spawn(move || {
                while let Some(text) = read_message(&mut reader, &weak) {
                    let Some(conn) = weak.upgrade() else { break };
                    let Ok(message) = serde_json::from_slice::<Value>(&text) else { continue };
                    match message["id"].as_u64() {
                        Some(id) => {
                            if let Some(reply) = conn.pending.lock().unwrap().remove(&id) {
                                let _ = reply.send(message);
                            }
                        }
                        None => on_event(&conn, &message),
                    }
                }
                // Whoever waits for a reply learns the connection is gone.
                if let Some(conn) = weak.upgrade() {
                    conn.pending.lock().unwrap().clear();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(conn)
    }

    fn write_frame(&self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        // A client's frames are masked; any key does.
        let key = self.mask.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).to_le_bytes();
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        match payload.len() {
            n if n < 126 => frame.push(0x80 | n as u8),
            n if n < 65536 => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(&key[..4]);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i & 3]));
        self.out.lock().unwrap().write_all(&frame).map_err(|e| format!("connection closed: {e}"))
    }

    /// Sends a command without waiting for its reply (an ack).
    pub fn send(&self, method: &str, params: Value, session: Option<&str>) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = match session {
            Some(s) => json!({ "id": id, "method": method, "params": params, "sessionId": s }),
            None => json!({ "id": id, "method": method, "params": params }),
        };
        self.write_frame(1, message.to_string().as_bytes())
    }

    /// Sends a command and waits for its result.
    pub fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let message = match session {
            Some(s) => json!({ "id": id, "method": method, "params": params, "sessionId": s }),
            None => json!({ "id": id, "method": method, "params": params }),
        };
        self.write_frame(1, message.to_string().as_bytes())?;
        let mut reply = rx.recv_timeout(CALL_TIMEOUT).map_err(|_| format!("{method}: no reply"))?;
        if let Some(e) = reply.get("error") {
            return Err(format!("{method}: {}", e["message"].as_str().unwrap_or("error")));
        }
        Ok(reply["result"].take())
    }

    fn close(&self) {
        let _ = self.out.lock().unwrap().shutdown(Shutdown::Both);
    }
}

/// The next text message (continuations joined); `None` when the connection ended.
fn read_message(reader: &mut BufReader<TcpStream>, conn: &std::sync::Weak<Conn>) -> Option<Vec<u8>> {
    let mut message = Vec::new();
    loop {
        let mut head = [0u8; 2];
        reader.read_exact(&mut head).ok()?;
        let (fin, opcode) = (head[0] & 0x80 != 0, head[0] & 0x0f);
        let mut len = u64::from(head[1] & 0x7f);
        if len == 126 {
            let mut b = [0u8; 2];
            reader.read_exact(&mut b).ok()?;
            len = u64::from(u16::from_be_bytes(b));
        } else if len == 127 {
            let mut b = [0u8; 8];
            reader.read_exact(&mut b).ok()?;
            len = u64::from_be_bytes(b);
        }
        let mut key = [0u8; 4];
        let masked = head[1] & 0x80 != 0;
        if masked {
            reader.read_exact(&mut key).ok()?;
        }
        let at = message.len();
        let payload_at = if opcode >= 8 { 0 } else { at };
        let mut control = Vec::new();
        let buf = if opcode >= 8 { &mut control } else { &mut message };
        buf.resize(payload_at + usize::try_from(len).ok()?, 0);
        reader.read_exact(&mut buf[payload_at..]).ok()?;
        if masked {
            buf[payload_at..].iter_mut().enumerate().for_each(|(i, b)| *b ^= key[i & 3]);
        }
        match opcode {
            8 => return None,
            9 => {
                conn.upgrade()?.write_frame(10, &control).ok()?;
            }
            10 => {}
            _ if fin => return Some(message),
            _ => {}
        }
    }
}

/// A server's recent stderr lines.
pub type LogBuf = Arc<Mutex<std::collections::VecDeque<String>>>;

/// A `pyro serve --fork` server and the States registered on it.
pub struct Server {
    child: Mutex<Child>,
    pid: u32,
    port: u16,
    control: Arc<Conn>,
    next_frame: AtomicU64,
}

impl Server {
    /// Starts `bin serve --fork` on a free port and connects to it.
    pub fn spawn(bin: &Path) -> Result<Server, String> {
        Server::spawn_logged(bin, None)
    }

    /// As [`Server::spawn`], with the server's stderr lines kept in `log` (newest last, 500 at
    /// most) and the server in a process group of its own, so that the whole tree (templates
    /// and forks) can be signalled at once. The server also watches this process
    /// (`PYRO_PARENT_PID`) and leaves when it dies.
    pub fn spawn_logged(bin: &Path, log: Option<LogBuf>) -> Result<Server, String> {
        use std::os::unix::process::CommandExt;
        let port = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_err(|e| format!("no free port: {e}"))?
            .port();
        let mut command = Command::new(bin);
        command
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string(), "--fork", "--cdp-max-connections", "64"])
            // The server leaves with this process, also when it is killed.
            .env("PYRO_PARENT_PID", std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(if log.is_some() {
                Stdio::piped()
            } else if std::env::var_os("PYRO_STUDIO_SERVER_STDERR").is_some() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .process_group(0);
        let mut child = command.spawn().map_err(|e| format!("cannot start {}: {e}", bin.display()))?;
        if let (Some(log), Some(stderr)) = (log, child.stderr.take()) {
            let _ = std::thread::Builder::new().name("pyro-studio-server-log".into()).spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut l = log.lock().unwrap();
                    if l.len() >= 500 {
                        l.pop_front();
                    }
                    l.push_back(line);
                }
            });
        }
        let mut server_child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(15);
        let control = loop {
            match Conn::connect(port, "/", Box::new(|_, _| {})) {
                Ok(conn) => break conn,
                Err(e) => {
                    let exited = server_child.as_mut().and_then(|c| c.try_wait().ok()).flatten().is_some();
                    if exited || Instant::now() > deadline {
                        if let Some(mut c) = server_child.take() {
                            let _ = c.kill();
                        }
                        return Err(format!("pyro serve did not start: {e}"));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        let child = server_child.take().ok_or("no server")?;
        let caps = control.call("Pyro.capabilities", json!({}), None)?;
        if caps["fork"] != json!(true) {
            return Err("the pyro binary has no fork mode".into());
        }
        let pid = child.id();
        Ok(Server { child: Mutex::new(child), pid, port, control, next_frame: AtomicU64::new(1) })
    }

    /// Registers a State as a profile and waits until it is ready: the app at `url` booted at
    /// `viewport` (CSS px), or `base`'s snapshot, with the `Pyro.run` steps of `setup` on top.
    pub fn register_state(
        &self,
        url: &str,
        viewport: (u32, u32),
        base: Option<u64>,
        setup: Value,
    ) -> Result<u64, String> {
        let id = self.register_profile(url, viewport, base, setup, &[])?;
        self.wait_profile(id, Duration::from_secs(90))?;
        Ok(id)
    }

    /// Registers a profile and returns at once: it boots in the template ([`Server::wait_profile`]
    /// says when). `init_scripts` run before the document's own scripts in every page.
    pub fn register_profile(
        &self,
        url: &str,
        viewport: (u32, u32),
        base: Option<u64>,
        setup: Value,
        init_scripts: &[String],
    ) -> Result<u64, String> {
        let mut profile = json!({ "url": url, "viewport": { "width": viewport.0, "height": viewport.1 } });
        if let Some(base) = base {
            profile["base"] = json!(base);
        }
        if setup.as_array().is_some_and(|s| !s.is_empty()) {
            profile["setup"] = setup;
        }
        if !init_scripts.is_empty() {
            profile["initScripts"] = json!(init_scripts);
        }
        let registered = self.control.call("Pyro.registerPreparedPage", profile, None)?;
        registered["profileId"].as_u64().ok_or_else(|| "no profileId".to_owned())
    }

    /// Waits until profile `id` is ready; the error of a failed one is the server's text
    /// (`setup step <i> (<step>): <reason>`).
    pub fn wait_profile(&self, id: u64, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.control.call("Pyro.preparedProfileStatus", json!({ "profileId": id }), None)?;
            match status["state"].as_str() {
                Some("ready") => return Ok(()),
                Some("failed") => return Err(status["error"].as_str().unwrap_or("failed").to_owned()),
                _ if Instant::now() > deadline => return Err(format!("profile {id} is still booting")),
                _ => std::thread::sleep(Duration::from_millis(3)),
            }
        }
    }

    /// Retires a profile. `Err` when it is the base of one that is still registered (retire that
    /// one first, then try again) or the server does not answer; `Ok(false)`: it was gone already.
    pub fn unregister_profile(&self, id: u64) -> Result<bool, String> {
        let r = self.control.call("Pyro.unregisterPreparedPage", json!({ "profileId": id }), None)?;
        Ok(r["removed"].as_bool().unwrap_or(true))
    }

    /// Whether the server process still runs.
    pub fn alive(&self) -> bool {
        matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }

    /// The server's CDP endpoint (a client opens a profile's fork as `<this>?profile=<id>`).
    pub fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{}/", self.port)
    }

    /// The server's process id (and its process group's).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Opens a frame of `state` at `spec`'s size (its `url` is the State's): a fork of the
    /// State's snapshot whose pixels go to `sink` as `frame`, the first at once.
    /// `min_interval_ms` caps the frames (0: as fast as they are acked).
    pub fn open(
        &self,
        state: u64,
        frame: FrameId,
        spec: &FrameSpec,
        min_interval_ms: f64,
        sink: Box<dyn Sink>,
    ) -> Result<RemoteFrame, String> {
        self.open_with_capacity(state, frame, spec, min_interval_ms, sink, None)
    }

    /// As [`Server::open`], with the shared file sized for `capacity_px` pixels instead of the
    /// viewport's (a test of the file growing: a page can lay out larger than its viewport).
    pub fn open_with_capacity(
        &self,
        state: u64,
        frame: FrameId,
        spec: &FrameSpec,
        min_interval_ms: f64,
        sink: Box<dyn Sink>,
        capacity_px: Option<usize>,
    ) -> Result<RemoteFrame, String> {
        let (width, height) = (
            (f64::from(spec.width) * spec.scale).round() as usize,
            (f64::from(spec.height) * spec.scale).round() as usize,
        );
        let n = self.next_frame.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pyro-studio-{}-{n}.frame", std::process::id()));
        let map = Arc::new(Mutex::new(Arc::new(Map::create(&path, SHM_HEADER + capacity_px.unwrap_or(width * height) * 4)?)));
        let cause: Arc<Cause> = Arc::default();
        let stats = Arc::new(StatsBook::default());
        let (reader_map, reader_cause, reader_stats) = (map.clone(), cause.clone(), stats.clone());
        let mut grown = 0u32;
        let on_event: OnEvent = Box::new(move |conn, message| {
            let p = &message["params"];
            match message["method"].as_str() {
                Some("Pyro.screencastFrame") => {
                    let current = reader_map.lock().unwrap().clone();
                    if let Some((update, pixels)) = current.frame(frame, p) {
                        LAST_COPY_MS.lock().unwrap().insert(frame, p["copyMs"].as_f64().unwrap_or(0.0));
                        let since = reader_cause.0.lock().unwrap().take().map(|t| t.elapsed());
                        let since_cause_ms = since.filter(|d| *d <= CAUSE_EXPIRES).map(|d| d.as_secs_f64() * 1000.0);
                        let update = FrameUpdate { since_cause_ms, ..update };
                        reader_stats.record(&update);
                        sink.frame(&update, pixels);
                        // A question that waited for this frame to be painted may go on.
                        reader_cause.1.notify_all();
                    }
                    // The fork writes the next frame only now.
                    let _ = conn.send("Page.screencastFrameAck", json!({ "sessionId": p["sessionId"] }), message["sessionId"].as_str());
                }
                Some("Pyro.screencastError") => {
                    let message_text = p["message"].as_str().unwrap_or("screencast error");
                    // The page laid out larger than the shared file: make a bigger one, point the
                    // screencast at it and start it again (the first frame of the new one is whole).
                    // Sends only: this runs on the thread that reads the replies.
                    match p["needed"].as_u64() {
                        Some(needed) if grown < 4 && needed <= MAX_FRAME_BYTES => {
                            grown += 1;
                            let bigger = std::env::temp_dir().join(format!("pyro-studio-{}-{n}-g{grown}.frame", std::process::id()));
                            let len = (needed as usize + needed as usize / 4).min(MAX_FRAME_BYTES as usize);
                            match Map::create(&bigger, len) {
                                Ok(m) => {
                                    *reader_map.lock().unwrap() = Arc::new(m);
                                    let s = message["sessionId"].as_str();
                                    let _ = conn.send("Page.stopScreencast", json!({}), s);
                                    let _ = conn.send(
                                        "Page.startScreencast",
                                        json!({ "format": "rgba", "shm": bigger.to_string_lossy(), "minInterval": min_interval_ms }),
                                        s,
                                    );
                                }
                                Err(e) => {
                                    eprintln!("pyro-studio: frame {frame}: {message_text}; cannot grow it: {e}");
                                    sink.loaded(frame, false);
                                }
                            }
                        }
                        Some(_) => {
                            eprintln!("pyro-studio: frame {frame}: {message_text}; too large to show");
                            sink.loaded(frame, false);
                        }
                        None => eprintln!("pyro-studio: frame {frame}: {message_text}"),
                    }
                }
                _ => {}
            }
        });
        let trace = std::env::var_os("PYRO_STUDIO_TRACE").is_some();
        let (t, mut marks) = (Instant::now(), Vec::new());
        let conn = Conn::connect(self.port, &format!("/?profile={state}"), on_event)?;
        marks.push(("connect", t.elapsed()));
        let page = conn.call("Pyro.acquirePreparedPage", json!({ "profileId": state, "attach": true }), None)?;
        let session = page["sessionId"].as_str().ok_or("the State's page has no session")?.to_owned();
        let s = Some(session.as_str());
        marks.push(("acquire", t.elapsed()));
        conn.call(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": spec.width, "height": spec.height, "deviceScaleFactor": spec.scale, "mobile": spec.mobile }),
            s,
        )?;
        marks.push(("metrics", t.elapsed()));
        conn.call(
            "Page.startScreencast",
            json!({ "format": "rgba", "shm": path.to_string_lossy(), "minInterval": min_interval_ms }),
            s,
        )?;
        if trace {
            marks.push(("screencast", t.elapsed()));
            eprintln!("pyro-studio: frame {frame} of State {state}: {marks:?}");
        }
        Ok(RemoteFrame { conn, session, cause, stats, frame, _map: map })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.control.close();
        // SAFETY: a signal to our own child. SIGTERM: the server ends its templates and forks.
        unsafe {
            libc::kill(self.pid as libc::pid_t, libc::SIGTERM);
        }
        // `killpg` below reaches what the server left behind (it is a group leader).
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if matches!(self.child.get_mut().unwrap().try_wait(), Ok(Some(_))) {
                // SAFETY: the group this server led; stragglers (forks) end with it.
                unsafe {
                    libc::killpg(self.pid as libc::pid_t, libc::SIGKILL);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: the group is the one this server leads.
        unsafe {
            libc::killpg(self.pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = self.child.get_mut().unwrap().kill();
        let _ = self.child.get_mut().unwrap().wait();
    }
}

/// A frame's file, made and sized here and mapped to read; the fork maps the same file to write.
struct Map {
    ptr: *const u8,
    len: usize,
    path: PathBuf,
}

// SAFETY: the mapping is read-only here and lives until the struct drops; the fork writes it
// only between an ack and the next event, the reader reads it only between an event and its ack.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

impl Map {
    fn create(path: &Path, len: usize) -> Result<Map, String> {
        use std::os::fd::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        file.set_len(len as u64).map_err(|e| format!("cannot size {}: {e}", path.display()))?;
        // SAFETY: a valid descriptor and its length.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            let _ = std::fs::remove_file(path);
            return Err(format!("cannot map {}: {}", path.display(), std::io::Error::last_os_error()));
        }
        Ok(Map { ptr: ptr.cast(), len, path: path.to_owned() })
    }

    /// The frame a `Pyro.screencastFrame` event names, when the file holds it.
    fn frame(&self, frame: FrameId, p: &Value) -> Option<(FrameUpdate, &[u8])> {
        // SAFETY: `ptr` maps `len` readable bytes until drop.
        let bytes = unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
        let u32_at = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let seq = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        if &bytes[..4] != SHM_MAGIC || Some(seq) != p["seq"].as_u64() {
            return None;
        }
        let (width, height, stride, flags) = (u32_at(16), u32_at(20), u32_at(24), u32_at(28));
        let offset = u32_at(48) as usize;
        let len = stride as usize * height as usize;
        if stride != width * 4 || offset + len > self.len {
            return None;
        }
        let update = FrameUpdate {
            frame,
            seq,
            width,
            height,
            damage: (u32_at(32), u32_at(36), u32_at(40), u32_at(44)),
            full: flags & 1 != 0,
            paint_ms: p["paintMs"].as_f64().unwrap_or(0.0),
            raster_ms: p["rasterMs"].as_f64().unwrap_or(0.0) + p["copyMs"].as_f64().unwrap_or(0.0),
            since_cause_ms: None,
        };
        Some((update, &bytes[offset..offset + len]))
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `create`.
        unsafe {
            libc::munmap(self.ptr.cast_mut().cast(), self.len);
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A frame of a State: a fork of its snapshot. Dropped: the connection closes and the fork ends.
pub struct RemoteFrame {
    conn: Arc<Conn>,
    session: String,
    cause: Arc<Cause>,
    stats: Arc<StatsBook>,
    frame: FrameId,
    _map: Arc<Mutex<Arc<Map>>>,
}

impl RemoteFrame {
    fn caused(&self) {
        *self.cause.0.lock().unwrap() = Some(Instant::now());
    }

    /// Waits until the frame a command caused has been delivered (at most until the command stops
    /// counting as its cause). A question about the layout asked before that makes the fork's
    /// paint a full one instead of a dirty tile, as in-process frames paint pending changes first.
    pub fn flush(&self) {
        let mut g = self.cause.0.lock().unwrap();
        while let Some(t) = *g {
            let age = t.elapsed();
            if age >= CAUSE_EXPIRES {
                *g = None;
                return;
            }
            g = self.cause.1.wait_timeout(g, CAUSE_EXPIRES - age).unwrap().0;
        }
    }

    /// How this fork's frames went so far.
    pub fn stats(&self) -> crate::engine::RenderStats {
        self.stats.get(self.frame).unwrap_or_default()
    }

    /// A pointer event at `(x, y)` CSS px of the viewport (`dx`, `dy`: a wheel's deltas).
    pub fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        let (kind, button) = match kind {
            Mouse::Move => ("mouseMoved", "none"),
            Mouse::Down => ("mousePressed", "left"),
            Mouse::Up => ("mouseReleased", "left"),
            Mouse::Wheel => ("mouseWheel", "none"),
        };
        self.caused();
        let params = json!({ "type": kind, "x": x, "y": y, "button": button, "clickCount": 1, "deltaX": dx, "deltaY": dy });
        self.conn.call("Input.dispatchMouseEvent", params, Some(&self.session)).map(|_| ())
    }

    /// `prefers-color-scheme` (and `light-dark()`) of the page: dark or the default light.
    pub fn set_scheme(&self, dark: bool) -> Result<(), String> {
        self.caused();
        let value = if dark { "dark" } else { "light" };
        let params = json!({ "media": "", "features": [{ "name": "prefers-color-scheme", "value": value }] });
        self.conn.call("Emulation.setEmulatedMedia", params, Some(&self.session)).map(|_| ())
    }

    /// Types `text` into the focused element.
    pub fn insert_text(&self, text: &str) -> Result<(), String> {
        self.caused();
        self.conn.call("Input.insertText", json!({ "text": text }), Some(&self.session)).map(|_| ())
    }

    /// Runs `Pyro.run` steps in the page (`{"keyboard": {"press": "Enter"}}`, ...); the result.
    pub fn run(&self, steps: Value) -> Result<Value, String> {
        self.caused();
        self.conn.call("Pyro.run", json!({ "steps": steps, "timeout": 5000 }), Some(&self.session))
    }

    /// A key or chord (`Enter`, `Shift+Tab`) at the focused element.
    pub fn press(&self, key: &str) -> Result<(), String> {
        self.run(json!([{ "keyboard": { "press": key, "settle": false } }])).map(|_| ())
    }

    /// Evaluates `expression` in the page; its value, by value.
    pub fn eval(&self, expression: &str) -> Result<Value, String> {
        self.caused();
        self.evaluate(expression)
    }

    /// As [`RemoteFrame::eval`] for a read: the script is not the cause of a frame.
    pub fn query(&self, expression: &str) -> Result<Value, String> {
        self.evaluate(expression)
    }

    /// The same script's value as the in-process engine gives it: JSON text, `undefined` when it has none.
    pub fn evaluate_json(&self, expression: &str, causes: bool) -> Result<String, String> {
        if causes {
            self.caused();
        }
        let params = json!({ "expression": expression, "returnByValue": true });
        let mut r = self.conn.call("Runtime.evaluate", params, Some(&self.session))?;
        if let Some(e) = r.get("exceptionDetails") {
            return Err(format!("the script threw: {}", e["exception"]["description"].as_str().unwrap_or("")));
        }
        let result = &mut r["result"];
        if result["type"] == "undefined" {
            return Ok("undefined".into());
        }
        Ok(result["value"].take().to_string())
    }

    fn evaluate(&self, expression: &str) -> Result<Value, String> {
        let params = json!({ "expression": expression, "returnByValue": true });
        let mut r = self.conn.call("Runtime.evaluate", params, Some(&self.session))?;
        if let Some(e) = r.get("exceptionDetails") {
            return Err(format!("the script threw: {}", e["exception"]["description"].as_str().unwrap_or("")));
        }
        Ok(r["result"]["value"].take())
    }
}

impl Drop for RemoteFrame {
    fn drop(&mut self) {
        self.conn.close();
    }
}
