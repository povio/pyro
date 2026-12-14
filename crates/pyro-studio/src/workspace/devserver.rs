//! Dev servers: one process group per workspace, on its own port. A thread per server installs
//! dependencies when they are missing, starts the command, watches for the port to accept
//! connections, keeps the last lines of output, and tells the listener about each change.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use super::{DevServer, DevServerStatus, WorkspaceListener};

pub(crate) type ListenerSlot = Arc<RwLock<Option<Arc<dyn WorkspaceListener>>>>;

/// Lines of output kept per server.
const KEEP_LINES: usize = 500;
/// How long a dev server may take to open its port.
const START_TIMEOUT: Duration = Duration::from_secs(180);
const TICK: Duration = Duration::from_millis(100);

/// What to run for one workspace.
pub(crate) struct Launch {
    pub dir: PathBuf,
    /// Run first, when dependencies are missing.
    pub install: Option<String>,
    /// A shell command; `{port}` is replaced by the port, which is also in `PORT`.
    pub command: String,
    pub path: OsString,
    /// Extra environment (a Robodev project's `DATABASE_URL`).
    pub env: Vec<(String, String)>,
    /// Do not pick a port: read the URL from the output, or from what the process tree listens on.
    pub discover: bool,
    /// Start from an empty environment plus `env` (a captured login-shell environment) instead of the daemon's own.
    pub clean_env: bool,
}

struct Inner {
    status: DevServerStatus,
    port: Option<u16>,
    /// The URL a discovering server printed or opened (with its path), once known.
    url: Option<String>,
    /// Local URLs seen in the output that `supervise` has not looked at yet (discover mode).
    seen_urls: Vec<String>,
    discover: bool,
    pid: Option<u32>,
    message: Option<String>,
    command: String,
    output: VecDeque<String>,
    /// Lines the listener has not been told about yet.
    pending: Vec<String>,
}

struct Server {
    project: String,
    workspace: String,
    inner: Mutex<Inner>,
    stop: AtomicBool,
}

impl Server {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snapshot(&self) -> DevServer {
        let i = self.lock();
        DevServer {
            status: i.status,
            port: i.port,
            url: i.port.filter(|_| matches!(i.status, DevServerStatus::Starting | DevServerStatus::Running)).map(|p| i.url.clone().unwrap_or_else(|| format!("http://localhost:{p}/"))),
            pid: i.pid,
            message: i.message.clone(),
            command: Some(i.command.clone()),
        }
    }

    fn push_line(&self, line: String) {
        let line = strip_ansi(&line);
        let mut i = self.lock();
        if i.discover {
            if let Some(u) = local_url(&line) {
                i.seen_urls.push(u);
            }
        }
        if i.output.len() == KEEP_LINES {
            i.output.pop_front();
        }
        i.output.push_back(line.clone());
        i.pending.push(line);
    }

    fn finished(&self) -> bool {
        matches!(self.lock().status, DevServerStatus::Stopped | DevServerStatus::Failed)
    }
}

fn listener(slot: &ListenerSlot) -> Option<Arc<dyn WorkspaceListener>> {
    slot.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Every dev server Studio runs, by (project, workspace).
pub(crate) struct DevServers {
    servers: Mutex<HashMap<(String, String), Arc<Server>>>,
    listeners: ListenerSlot,
}

impl DevServers {
    pub fn new(listeners: ListenerSlot) -> Self {
        DevServers { servers: Mutex::new(HashMap::new()), listeners }
    }

    fn get(&self, project: &str, workspace: &str) -> Option<Arc<Server>> {
        self.servers.lock().unwrap_or_else(|e| e.into_inner()).get(&(project.to_string(), workspace.to_string())).cloned()
    }

    /// The server's state now; a server that was never started is `Stopped`.
    pub fn state(&self, project: &str, workspace: &str) -> DevServer {
        self.get(project, workspace).map(|s| s.snapshot()).unwrap_or_default()
    }

    /// The last `max` lines the server (and the install before it) printed.
    pub fn output(&self, project: &str, workspace: &str, max: usize) -> Vec<String> {
        let Some(server) = self.get(project, workspace) else { return Vec::new() };
        let i = server.lock();
        i.output.iter().skip(i.output.len().saturating_sub(max)).cloned().collect()
    }

    /// Starts the server unless it is already installing, starting or running. Returns at once:
    /// the listener hears about `Running` or `Failed`.
    pub fn start(&self, project: &str, workspace: &str, launch: Launch) -> DevServer {
        let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        let key = (project.to_string(), workspace.to_string());
        if let Some(existing) = servers.get(&key) {
            if !existing.finished() {
                return existing.snapshot();
            }
        }
        let server = Arc::new(Server {
            project: key.0.clone(),
            workspace: key.1.clone(),
            inner: Mutex::new(Inner {
                status: if launch.install.is_some() { DevServerStatus::Installing } else { DevServerStatus::Starting },
                port: None,
                url: None,
                seen_urls: Vec::new(),
                discover: launch.discover,
                pid: None,
                message: None,
                command: launch.command.clone(),
                output: VecDeque::new(),
                pending: Vec::new(),
            }),
            stop: AtomicBool::new(false),
        });
        servers.insert(key, server.clone());
        drop(servers);
        let snapshot = server.snapshot();
        let listeners = self.listeners.clone();
        let spawned = std::thread::Builder::new().name("studio-dev-server".into()).spawn({
            let server = server.clone();
            move || run(&server, &launch, &listeners)
        });
        if let Err(e) = spawned {
            set(&server, &self.listeners, DevServerStatus::Failed, Some(format!("The dev server could not be started: {e}")));
            return server.snapshot();
        }
        snapshot
    }

    /// Stops the server and everything it started; returns once it is gone.
    pub fn stop(&self, project: &str, workspace: &str) -> DevServer {
        let Some(server) = self.get(project, workspace) else { return DevServer::default() };
        server.stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !server.finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        server.snapshot()
    }

    /// Stops every server of a project (all projects when `project` is None).
    pub fn stop_all(&self, project: Option<&str>) {
        let all: Vec<Arc<Server>> = self.servers.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|s| project.is_none_or(|p| s.project == p)).cloned().collect();
        for s in &all {
            s.stop.store(true, Ordering::SeqCst);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while all.iter().any(|s| !s.finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for DevServers {
    fn drop(&mut self) {
        self.stop_all(None);
    }
}

fn set(server: &Server, listeners: &ListenerSlot, status: DevServerStatus, message: Option<String>) {
    {
        let mut i = server.lock();
        i.status = status;
        i.message = message;
        if matches!(status, DevServerStatus::Stopped | DevServerStatus::Failed) {
            i.pid = None;
        }
    }
    if let Some(l) = listener(listeners) {
        l.dev_server_changed(server.project.clone(), server.workspace.clone(), server.snapshot());
    }
}

fn flush(server: &Server, listeners: &ListenerSlot) {
    let lines = std::mem::take(&mut server.lock().pending);
    if lines.is_empty() {
        return;
    }
    if let Some(l) = listener(listeners) {
        l.dev_server_output(server.project.clone(), server.workspace.clone(), lines);
    }
}

enum End {
    /// Stop was asked for; the process group is gone.
    Stopped,
    Exited(Option<i32>),
    TimedOut,
    NotStarted(String),
}

fn run(server: &Arc<Server>, launch: &Launch, listeners: &ListenerSlot) {
    if let Some(install) = &launch.install {
        set(server, listeners, DevServerStatus::Installing, Some(format!("Installing dependencies ({install})")));
        server.push_line(format!("$ {install}"));
        match supervise(server, launch, install, None, listeners) {
            End::Exited(Some(0)) => {}
            End::Stopped => return set(server, listeners, DevServerStatus::Stopped, None),
            End::Exited(code) => return set(server, listeners, DevServerStatus::Failed, Some(format!("Installing dependencies failed ({install}, exit code {}). See the output.", code.map_or("unknown".into(), |c| c.to_string())))),
            End::TimedOut => return set(server, listeners, DevServerStatus::Failed, Some("Installing dependencies took too long.".into())),
            End::NotStarted(e) => return set(server, listeners, DevServerStatus::Failed, Some(format!("Installing dependencies could not start: {e}"))),
        }
    }
    let (port, command) = if launch.discover {
        (None, launch.command.clone())
    } else {
        let Some(port) = free_port() else {
            return set(server, listeners, DevServerStatus::Failed, Some("No free port for the dev server.".into()));
        };
        (Some(port), launch.command.replace("{port}", &port.to_string()))
    };
    {
        let mut i = server.lock();
        i.port = port;
        i.command = command.clone();
    }
    set(server, listeners, DevServerStatus::Starting, None);
    server.push_line(format!("$ {command}"));
    let watch = if launch.discover { Watch::Discover } else { Watch::Port(port.unwrap_or(0)) };
    match supervise_watch(server, launch, &command, watch, listeners) {
        End::Stopped => set(server, listeners, DevServerStatus::Stopped, None),
        End::Exited(code) => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server stopped by itself (exit code {}). See the output.", code.map_or("unknown".into(), |c| c.to_string())))),
        End::TimedOut if launch.discover => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server printed no address that answered in {} seconds.", START_TIMEOUT.as_secs()))),
        End::TimedOut => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server did not open port {} in {} seconds. Does its command take --port or PORT?", port.unwrap_or(0), START_TIMEOUT.as_secs()))),
        End::NotStarted(e) => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server could not start: {e}"))),
    }
}

/// Runs `command` in its own process group until it exits or stop is asked for. With `port`,
/// the server becomes `Running` when the port accepts a connection.
fn supervise(server: &Arc<Server>, launch: &Launch, command: &str, port: Option<u16>, listeners: &ListenerSlot) -> End {
    supervise_watch(server, launch, command, port.map_or(Watch::None, Watch::Port), listeners)
}

/// What `supervise` waits for before calling the server `Running`.
#[derive(Clone, Copy)]
enum Watch {
    None,
    Port(u16),
    /// A local URL in the output that answers, or a port the process tree listens on.
    Discover,
}

fn supervise_watch(server: &Arc<Server>, launch: &Launch, command: &str, watch: Watch, listeners: &ListenerSlot) -> End {
    let port = if let Watch::Port(p) = watch { Some(p) } else { None };
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command).current_dir(&launch.dir);
    if launch.clean_env {
        cmd.env_clear();
    }
    cmd.env("PATH", &launch.path).env("FORCE_COLOR", "0").env("BROWSER", "none").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }
    if let Some(port) = port {
        cmd.env("PORT", port.to_string());
    }
    super::git::default_signals(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return End::NotStarted(e.to_string()),
    };
    server.lock().pid = Some(child.id());
    let readers = [child.stdout.take().map(|o| read_lines(server.clone(), o)), child.stderr.take().map(|e| read_lines(server.clone(), e))];
    let started = Instant::now();
    let mut ready = matches!(watch, Watch::None);
    let mut candidates: Vec<String> = Vec::new();
    let mut ticks = 0u32;
    let end = loop {
        ticks += 1;
        if server.stop.load(Ordering::SeqCst) {
            kill_group(&mut child);
            break End::Stopped;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // Anything it left running in its group goes with it.
                signal_group(child.id(), libc::SIGKILL);
                break End::Exited(status.code());
            }
            Ok(None) => {}
            Err(_) => break End::Exited(None),
        }
        if matches!(watch, Watch::Discover) && !ready {
            candidates.append(&mut std::mem::take(&mut server.lock().seen_urls));
            // An address from the output counts when it answers and, where `lsof` can tell, the process tree is what listens on it
            // (another server on the same port, on the other address family, must not be taken for ours).
            let mut found = None;
            let answering = candidates.iter().find(|u| url_port(u).is_some_and(port_open)).cloned();
            if let Some(url) = answering {
                let mine = tree_listen_ports(child.id());
                if mine.is_empty() && started.elapsed() < Duration::from_secs(20) {
                    // The listener may not show yet; look again next tick (after 20 s `lsof` is taken to be unable to tell).
                } else if mine.is_empty() || url_port(&url).is_some_and(|p| mine.contains(&p)) {
                    found = Some(url);
                } else {
                    candidates.retain(|u| *u != url);
                }
            }
            if found.is_none() && ticks % 10 == 0 {
                found = tree_listen_ports(child.id()).into_iter().filter(|p| port_open(*p)).map(|p| format!("http://localhost:{p}/")).next();
            }
            if let Some(url) = found {
                ready = true;
                {
                    let mut i = server.lock();
                    i.port = url_port(&url);
                    i.url = Some(url);
                }
                set(server, listeners, DevServerStatus::Running, None);
            } else if started.elapsed() > START_TIMEOUT {
                kill_group(&mut child);
                break End::TimedOut;
            }
        } else if let Some(port) = port.filter(|_| !ready) {
            if port_open(port) {
                ready = true;
                set(server, listeners, DevServerStatus::Running, None);
            } else if started.elapsed() > START_TIMEOUT {
                kill_group(&mut child);
                break End::TimedOut;
            }
        }
        flush(server, listeners);
        std::thread::sleep(TICK);
    };
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    flush(server, listeners);
    end
}

/// `text` without ANSI escape sequences (colours, cursor moves).
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    // CSI: parameters, then a final byte in @..~
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ESC \
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

/// The first `http(s)://` address in `line` that points at this machine (`localhost`, `127.0.0.1`, `[::1]`, `0.0.0.0`) and has a port,
/// with `localhost` for the wildcard hosts. Vite's `Local:   http://localhost:5173/`, Next's `- Local: http://localhost:3000`, ...
pub(crate) fn local_url(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(at) = rest.find("http") {
        let tail = &rest[at..];
        rest = &rest[at + 4..];
        let (scheme, after) = if let Some(a) = tail.strip_prefix("https://") {
            ("https", a)
        } else if let Some(a) = tail.strip_prefix("http://") {
            ("http", a)
        } else {
            continue;
        };
        let end = after.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | '<' | ',' | '`')).unwrap_or(after.len());
        let token = &after[..end];
        let (hostport, path) = token.split_once('/').map_or((token, ""), |(h, p)| (h, p));
        let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
            let (h, p) = v6.split_once("]:")?;
            (format!("[{h}]"), p)
        } else {
            let (h, p) = hostport.rsplit_once(':')?;
            (h.to_string(), p)
        };
        let Ok(port) = port.parse::<u16>() else { continue };
        let host = match host.as_str() {
            "localhost" | "127.0.0.1" | "[::1]" => host.clone(),
            "0.0.0.0" | "[::]" => "localhost".to_string(),
            _ => continue,
        };
        let path: String = path.chars().take_while(|c| !c.is_control()).collect();
        return Some(format!("{scheme}://{host}:{port}/{path}"));
    }
    None
}

pub(crate) fn url_port(url: &str) -> Option<u16> {
    let after = url.split_once("://")?.1;
    let hostport = after.split('/').next()?;
    hostport.rsplit_once(':')?.1.parse().ok()
}

/// One process of `ps`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
}

pub(crate) fn process_table() -> Vec<Proc> {
    let Ok(out) = Command::new("ps").args(["-axo", "pid=,ppid=,pgid="]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace().map(|x| x.parse::<u32>().ok());
            Some(Proc { pid: f.next()??, ppid: f.next()??, pgid: f.next()?? })
        })
        .collect()
}

/// A listening TCP socket on this machine's loopback (or all interfaces).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listener {
    pub pid: u32,
    /// `127.0.0.1`, `[::1]` or `localhost` (wildcard binds).
    pub host: String,
    pub port: u16,
}

/// Every TCP listener the user can see on loopback, from `lsof`. `pids`: only these processes (None: all).
pub(crate) fn tcp_listeners(pids: Option<&[u32]>) -> Vec<Listener> {
    let mut cmd = Command::new("lsof");
    cmd.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpn"]);
    if let Some(pids) = pids {
        if pids.is_empty() {
            return Vec::new();
        }
        cmd.arg("-a").arg("-p").arg(pids.iter().map(u32::to_string).collect::<Vec<_>>().join(","));
    }
    let Ok(out) = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    let mut pid = 0u32;
    let mut res: Vec<Listener> = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if let Some(n) = line.strip_prefix('n') {
            let Some((host, port)) = n.rsplit_once(':') else { continue };
            let Ok(port) = port.parse::<u16>() else { continue };
            let host = match host {
                "127.0.0.1" => "127.0.0.1",
                "[::1]" => "[::1]",
                "*" | "[::]" | "localhost" => "localhost",
                _ => continue,
            };
            let l = Listener { pid, host: host.to_string(), port };
            if pid != 0 && !res.contains(&l) {
                res.push(l);
            }
        }
    }
    res
}

/// Ports that the processes in group `pgid`, and anything they started elsewhere, listen on.
fn tree_listen_ports(pgid: u32) -> Vec<u16> {
    let table = process_table();
    let mut pids: Vec<u32> = table.iter().filter(|p| p.pgid == pgid).map(|p| p.pid).collect();
    loop {
        let before = pids.len();
        for p in &table {
            if pids.contains(&p.ppid) && !pids.contains(&p.pid) {
                pids.push(p.pid);
            }
        }
        if pids.len() == before {
            break;
        }
    }
    let mut ports: Vec<u16> = tcp_listeners(Some(&pids)).into_iter().map(|l| l.port).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn read_lines(server: Arc<Server>, pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => server.push_line(String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_string()),
            }
        }
    })
}

fn signal_group(pid: u32, signal: libc::c_int) {
    // SAFETY: `kill` with a negative pid signals the process group the child leads
    // (`process_group(0)` made its pgid equal its pid); it touches no memory.
    unsafe {
        libc::kill(-(pid as libc::pid_t), signal);
    }
}

/// Asks the group to stop, waits up to three seconds, then kills it.
fn kill_group(child: &mut Child) {
    signal_group(child.id(), libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    signal_group(child.id(), libc::SIGKILL);
    let _ = child.wait();
}

fn free_port() -> Option<u16> {
    TcpListener::bind(("127.0.0.1", 0)).ok()?.local_addr().ok().map(|a| a.port())
}

/// Dev servers listen on `localhost`, which is IPv4 for some and IPv6 for others.
pub(crate) fn port_open(port: u16) -> bool {
    let v4: SocketAddr = ([127, 0, 0, 1], port).into();
    let v6: SocketAddr = (std::net::Ipv6Addr::LOCALHOST, port).into();
    [v4, v6].iter().any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(200)).is_ok())
}
