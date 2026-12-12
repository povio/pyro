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
}

struct Inner {
    status: DevServerStatus,
    port: Option<u16>,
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
            url: i.port.filter(|_| matches!(i.status, DevServerStatus::Starting | DevServerStatus::Running)).map(|p| format!("http://localhost:{p}/")),
            pid: i.pid,
            message: i.message.clone(),
            command: Some(i.command.clone()),
        }
    }

    fn push_line(&self, line: String) {
        let mut i = self.lock();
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
    let Some(port) = free_port() else {
        return set(server, listeners, DevServerStatus::Failed, Some("No free port for the dev server.".into()));
    };
    let command = launch.command.replace("{port}", &port.to_string());
    {
        let mut i = server.lock();
        i.port = Some(port);
        i.command = command.clone();
    }
    set(server, listeners, DevServerStatus::Starting, None);
    server.push_line(format!("$ {command}"));
    match supervise(server, launch, &command, Some(port), listeners) {
        End::Stopped => set(server, listeners, DevServerStatus::Stopped, None),
        End::Exited(code) => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server stopped by itself (exit code {}). See the output.", code.map_or("unknown".into(), |c| c.to_string())))),
        End::TimedOut => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server did not open port {port} in {} seconds. Does its command take --port or PORT?", START_TIMEOUT.as_secs()))),
        End::NotStarted(e) => set(server, listeners, DevServerStatus::Failed, Some(format!("The dev server could not start: {e}"))),
    }
}

/// Runs `command` in its own process group until it exits or stop is asked for. With `port`,
/// the server becomes `Running` when the port accepts a connection.
fn supervise(server: &Arc<Server>, launch: &Launch, command: &str, port: Option<u16>, listeners: &ListenerSlot) -> End {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command).current_dir(&launch.dir).env("PATH", &launch.path).env("FORCE_COLOR", "0").env("BROWSER", "none").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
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
    let mut ready = port.is_none();
    let end = loop {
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
        if let Some(port) = port.filter(|_| !ready) {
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
fn port_open(port: u16) -> bool {
    let v4: SocketAddr = ([127, 0, 0, 1], port).into();
    let v6: SocketAddr = (std::net::Ipv6Addr::LOCALHOST, port).into();
    [v4, v6].iter().any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(200)).is_ok())
}
