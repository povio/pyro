//! `serve --fork`: copy-on-write page snapshots.
//!
//! A booted app costs its startup (parsing and running its JavaScript) once
//! per page. In fork mode a template process boots a profile's page once,
//! and every CDP connection is served by a `fork()` of it: the connection
//! starts with that page already booted, sharing its memory with the
//! template copy-on-write, and exits when the connection closes.
//!
//! The root template boots `--prepare`'s profiles before it listens. A
//! profile registered at run time boots in a template process of its own,
//! forked from the root as it is then: profiles boot side by side, one that
//! is booting holds up no other profile's forks, and the root stays as small
//! as it started, whatever is registered. A profile with a `base` is forked
//! the same way from the template that holds its base, with its base's page.
//!
//! The server process accepts and upgrades sockets as usual, then hands each
//! one to the template over a Unix socket (`SCM_RIGHTS`), together with the
//! write end of a pipe the connection's process keeps open until it exits:
//! the server holds the connection slot until that pipe reports EOF.
//! Profiles registered at run time (`Pyro.registerPreparedPage`)
//! travel the same way, from the connection's process to the template.
//!
//! `fork()` keeps only the calling thread, so the template forks only with
//! no other thread alive: network I/O threads are stopped and JavaScriptCore
//! parks its helper threads first (patched JavaScriptCore, see
//! `crates/pyro-jsc-sys/webkit/patches/0002-fork-support.patch`), and both
//! restart afterwards in the parent and in the child.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use serde_json::Value;

use crate::engine::EngineHost;
use crate::outbox::{Outbound, OutboundRx, Outbox, DEFAULT_OUTBOUND_BUDGET};
use crate::serve::ServeOptions;
use crate::server::ServerConfig;
use crate::target::{Browser, ForkProfiles, Host, NamedProfile, PreparedProfile, ProfileRelease, ProfileStatus};
use crate::ws::OutFrame;

/// A loaded page with no request or navigation in flight counts as quiet
/// after this long, for its setup and its forks: polling apps keep timers
/// due. Counted from when the page loaded (again after its setup), never
/// from when a connection arrived: a setup that runs before the app has
/// settled loses to the app's own landing redirect, in every fork.
const QUIET_WAIT: Duration = Duration::from_secs(2);

/// A page that has not loaded by then is forked as it is.
const LOAD_WAIT: Duration = Duration::from_secs(30);

/// A profile's setup steps must finish within this.
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);

/// A derived profile's template is forked off its base's once that one is
/// up (and set up): connections for it, and profiles derived from it, wait
/// at most this long for it.
const DERIVE_WAIT: Duration = Duration::from_secs(90);

/// Forked children each template keeps waiting for a connection
/// (`PYRO_FORK_SPARES`), so that a connection does not wait for its
/// fork.
fn spares_wanted() -> usize {
    std::env::var("PYRO_FORK_SPARES").ok().and_then(|v| v.parse().ok()).unwrap_or(2)
}

/// What the root template does with the module scripts of the static roots
/// before its first page (`PYRO_FORK_PRECOMPILE`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Precompile {
    /// `off`: nothing; every process parses and compiles what it loads.
    Off,
    /// `modules` (the default): each module is parsed and its top-level code
    /// compiled; its functions are compiled at their first call, in the
    /// process that calls.
    Modules,
    /// `functions`: the code of every function too. Measured on the ToS suite
    /// it saves a page 2% more instructions than `modules` and costs it a
    /// third more page faults and 50 MB: a page calls a few hundred of the
    /// 70,000 functions, each on a page of memory it then touches.
    Functions,
}

fn precompile_mode() -> Precompile {
    match std::env::var("PYRO_FORK_PRECOMPILE").as_deref() {
        Ok("off" | "0") => Precompile::Off,
        Ok("functions") => Precompile::Functions,
        _ => Precompile::Modules,
    }
}

/// Source bytes of module scripts the root template precompiles at most.
const PRECOMPILE_BUDGET: usize = 64 * 1024 * 1024;

/// Parses and compiles the static roots' module scripts in the root
/// template's VM before its first page (`Engine::precompile_module`). The
/// template and every process forked from it, at any depth, then load those
/// modules without parsing or compiling them: the code is part of the heap
/// they share. A file that does not parse as a module is skipped.
fn precompile_static_modules(engine: &pyro_js::Engine, files: &pyro_net::StaticFiles) {
    let mode = precompile_mode();
    if mode == Precompile::Off || files.is_empty() || !pyro_js::Engine::has_module_precompile() {
        return;
    }
    let stats = crate::fork_stats::init();
    let started = stats.then(Instant::now);
    let (mut tried, mut kept, mut bytes) = (0usize, 0usize, 0usize);
    for (url, file) in files.memory_files() {
        // `.cjs` has the JavaScript MIME type and is never a module.
        let module = file.content_type.starts_with("text/javascript")
            && file.path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("cjs"));
        if !module || bytes + file.body.len() > PRECOMPILE_BUDGET {
            continue;
        }
        tried += 1;
        // The text a page's fetch of the file hands to the engine.
        let source = pyro_webapi::module_script::utf8_decode_cow(&file.body);
        if engine.precompile_module(&source, url.as_str(), mode == Precompile::Functions) {
            kept += 1;
            bytes += file.body.len();
        }
    }
    if let Some(started) = started {
        crate::fork_stats::precompiled(tried, kept, bytes, engine.module_precompile_stats().functions, started.elapsed());
    }
}

/// Whether a template or a forked connection's process leaves its teardown
/// to the exit (`PYRO_FORK_FAST_EXIT=0` tears down as a shared process does).
fn fast_exit() -> bool {
    std::env::var("PYRO_FORK_FAST_EXIT").map_or(true, |v| v != "0")
}

/// Ends a forked child that is done. With the fast exit, without the C
/// library's exit handlers and destructors: nothing in it is needed any more.
fn exit_child(code: i32) -> ! {
    if let Some(cache) = pyro_js::bytecode_cache::default() {
        cache.flush(Duration::from_millis(500));
    }
    if fast_exit() {
        // `_exit` skips the profile runtime's exit hook.
        #[cfg(pyro_pgo_training)]
        crate::pgo_training::write();
        // SAFETY: ends the process at once; its files close with it.
        unsafe { libc::_exit(code) }
    }
    std::process::exit(code)
}

/// Ends a template whose server or forker is gone. With the fast exit,
/// without dropping its pages and engine: disposing realms, sweeping the heap
/// and freeing every allocation writes to memory this process shares
/// copy-on-write with the template it was forked from, so each template
/// first copied much of what it shared (6 templates of one base profile:
/// 80 to 320 MB more for a quarter of a second) to hand it all back a moment
/// later.
/// Nothing a template holds outlives it otherwise: it writes its bytecode
/// cache entries as it compiles, the templates forked from it and its spares
/// see its descriptors close and end themselves, and the server kills the
/// root template without any of this anyway.
fn end_template(t: TemplateProcess) {
    if fast_exit() {
        crate::fork_stats::template_exit(false);
        // What `std::process::exit` writes out before it ends the process.
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        exit_child(0);
    }
    drop(t);
    crate::fork_stats::template_exit(true);
}

/// Most file descriptors one message carries.
const MAX_FDS: usize = 4;

/// Whether this JavaScriptCore can fork (patched build).
pub fn supported() -> bool {
    pyro_js::Capabilities::detect().fork
}

/// A message to the template.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Message {
    /// Serve a connection, from the snapshot of `profile` if given (else the
    /// root's): fds are the upgraded socket and the pipe's write end.
    Connect {
        buffered: Vec<u8>,
        profile: Option<usize>,
    },
    /// Boot a profile for later connections, in a template of its own (root
    /// only); replies `Registered`. With a name, `lease` holds the profile
    /// under that name.
    Register {
        profile: PreparedProfile,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        lease: Option<u64>,
    },
    /// Hold the profile registered as `name` (root only); replies `Adopted`.
    Adopt {
        name: String,
        lease: u64,
    },
    /// Drop `lease`'s hold on `name` (root only); replies `Released`.
    Release {
        name: String,
        lease: u64,
    },
    /// Open a lease (root only); replies `Leased`. The connection's process
    /// keeps this stream open while it lives: its holds end with it.
    Lease,
    /// List the named profiles (root only); replies `Listed`.
    Profiles,
    /// How far profile `profile_id` is (root only); replies `Status`.
    Status {
        profile_id: usize,
    },
    /// A profile's template's own profile is set up (no `error`) or failed:
    /// to the root, which keeps every profile's status. No reply.
    Outcome {
        profile_id: usize,
        #[serde(default)]
        error: Option<String>,
    },
    Unregister {
        profile_id: usize,
    },
    RetireDerived {
        profile_id: usize,
    },
    /// Fork a template for profile `id` off this one's snapshot of `base`,
    /// listening on `socket` (root to the template holding `base`).
    Derive {
        base: usize,
        id: usize,
        profile: PreparedProfile,
        socket: PathBuf,
    },
    /// A derived template bound its sockets: wakes the root to dispatch
    /// queued forwards and pending derives.
    Listening,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registered {
    profile_id: Option<usize>,
    error: Option<String>,
    /// How far the profile is (a `Derive`'s reply has none).
    #[serde(default)]
    status: Option<ProfileStatus>,
}

#[derive(Serialize, Deserialize)]
struct Unregistered {
    removed: bool,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Adopted {
    profile_id: Option<usize>,
    profile: Option<PreparedProfile>,
    error: Option<String>,
    #[serde(default)]
    status: Option<ProfileStatus>,
}

#[derive(Serialize, Deserialize)]
struct StatusReply {
    status: Option<ProfileStatus>,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Released {
    release: Option<ProfileRelease>,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Leased {
    lease: u64,
}

#[derive(Serialize, Deserialize)]
struct Listed {
    profiles: Vec<NamedProfile>,
}

// ---- Server side ---------------------------------------------------------

/// The template process of a `serve --fork` server; killed (and its socket
/// removed) when dropped.
pub struct Template {
    pid: libc::pid_t,
    /// The write end of the template's stdin (see below). Never written to.
    _stdin: OwnedFd,
    /// Read end of the readiness pipe (`ready_w` writes 1 byte after binding).
    ready_r: std::sync::Mutex<Option<OwnedFd>>,
    /// Its exit status once reaped: it is not to be signalled or waited for again.
    exited: std::sync::Mutex<Option<std::process::ExitStatus>>,
    socket: PathBuf,
    /// Whether it came to listen: asked once, by whoever needs it first.
    ready: std::sync::OnceLock<Result<(), String>>,
}

// The template's stdin is a pipe from the server, which only the server
// writes to: EOF there means the server is gone (even killed), and the
// template exits too.

/// JavaScriptCore options the template starts with unless the environment
/// sets them. JSC reads them once, before the template's first VM, and its
/// forks inherit them. A fork serves one short connection:
///
/// - `useDFGJIT=false`: code it tiers up to the DFG (and FTL) is compiled on
///   helper threads that compete with the other forks for cores, and the
///   connection usually ends before that code pays for itself. Baseline JIT
///   and LLInt stay on. `JSC_useDFGJIT=true` gets the default tiers back.
/// - `jitMemoryReservationSize` 12 MB instead of 512 MB: macOS's `fork()`
///   walks the whole `MAP_JIT` reservation and copies the code in it, so a
///   smaller reservation measurably reduces `fork()` time while patched JSC
///   decouples `ExecutableAllocator` memory-pressure throttling when at least
///   4 MB of pool headroom remains. `JSC_jitMemoryReservationSize` overrides it.
/// - `heapGrowthMaxIncrease=3` (JavaScriptCore's own default; other
///   processes run at 1, see `pyro_js::configure_process`): a fork may
///   allocate about three times the template's live heap before it collects
///   instead of once, so pages collect less often (a mid-size SPA's page
///   still collects 5 times). A collection in a fork marks memory it shares
///   with the template (copying the pages it writes) for a process that
///   exits seconds later: pages of a mid-size SPA ran 2.5% fewer
///   instructions for 9 MB more memory each on average. The template still
///   settles (one full collection) before it forks.
const FORK_JSC_DEFAULTS: [(&str, &str); 3] =
    [("JSC_useDFGJIT", "false"), ("JSC_jitMemoryReservationSize", "12582912"), ("JSC_heapGrowthMaxIncrease", "3")];

impl Template {
    /// Starts the template process: a fork of this one, which goes on as
    /// `serve --template <socket>` would with the same options. Not a second
    /// launch of the executable: loading it and its libraries again is 8 to
    /// 15 ms of a fork-mode start. It listens some tens of milliseconds
    /// later: [`Template::wait_ready`].
    ///
    /// # Safety
    /// This process has one thread and has not started JavaScriptCore.
    pub unsafe fn spawn(options: &ServeOptions) -> std::io::Result<Template> {
        // No look for socket files left behind here (a scan of the temporary
        // directory, milliseconds when it is full): the template replaces
        // any file where it binds, and `remove_stale_sockets` runs later.
        let socket = socket_path(std::process::id());
        let (stdin, ours) = pipe()?;
        let (ready_r, ready_w) = pipe()?;
        // SAFETY: the caller's contract; the child continues on this thread.
        // A bare `fork()`: there is no JIT code yet (`fork_call`).
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if pid == 0 {
            #[cfg(pyro_pgo_training)]
            crate::pgo_training::forked();
            drop(ours);
            drop(ready_r);
            // SAFETY: both descriptors are ours.
            unsafe { libc::dup2(stdin.as_raw_fd(), 0) };
            drop(stdin);
            // The template ends with this server (its stdin), not with our parent.
            std::env::remove_var(crate::serve::PARENT_PID_ENV);
            // Unless the user set them (this process's own defaults do not count).
            for (name, value) in FORK_JSC_DEFAULTS {
                if std::env::var_os(name).is_none() || pyro_js::is_process_default(name) {
                    std::env::set_var(name, value);
                }
            }
            let options =
                ServeOptions { fork: false, parent_pid: None, template: Some(socket.clone()), ..options.clone() };
            let code = match run_template_with_ready(&options, &socket, Some(ready_w)) {
                Ok(()) => 0,
                // The server reports what is wrong with the options itself.
                Err(TemplateError::Options(_)) => 2,
                Err(TemplateError::Other(e)) => {
                    eprintln!("pyro serve --fork: template: {e}");
                    1
                }
            };
            std::process::exit(code);
        }
        drop(stdin);
        drop(ready_w);
        TEMPLATE_PID.store(pid, std::sync::atomic::Ordering::Relaxed);
        Ok(Template {
            pid,
            _stdin: ours,
            ready_r: std::sync::Mutex::new(Some(ready_r)),
            exited: std::sync::Mutex::new(None),
            socket,
            ready: std::sync::OnceLock::new(),
        })
    }

    /// Waits for the template to exit once its readiness pipe reached EOF.
    fn wait_exit(&self) -> std::io::Result<std::process::ExitStatus> {
        use std::os::unix::process::ExitStatusExt;
        let mut exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(status) = *exited {
            return Ok(status);
        }
        let mut status = 0;
        let pid = retry_interrupted(|| {
            // SAFETY: our own child, not reaped yet.
            let pid = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if pid < 0 { Err(std::io::Error::last_os_error()) } else { Ok(pid) }
        })?;
        debug_assert_eq!(pid, self.pid);
        let status = std::process::ExitStatus::from_raw(status);
        *exited = Some(status);
        Ok(status)
    }

    /// Waits until the template listens (once: later calls answer the same,
    /// concurrent ones wait together).
    pub fn wait_ready(&self) -> std::io::Result<()> {
        let ready = self.ready.get_or_init(|| {
            let Some(ready_r) = self.ready_r.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Err("template readiness pipe already consumed".into());
            };
            let mut reader = std::fs::File::from(ready_r);
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("template process did not start".into());
                }
                let timeout_ms = i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX);
                let mut pfd = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: valid pollfd on an open descriptor owned by `reader`.
                let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(err.to_string());
                }
                if n == 0 {
                    return Err("template process did not start".into());
                }
                let mut byte = [0u8; 1];
                match retry_interrupted(|| reader.read(&mut byte)) {
                    Ok(1) => return Ok(()),
                    Ok(0) => {
                        return match self.wait_exit() {
                            Ok(status) => Err(format!("template process exited: {status}")),
                            Err(e) => Err(e.to_string()),
                        };
                    }
                    Ok(_) => unreachable!(),
                    Err(e) => return Err(e.to_string()),
                }
            }
        });
        ready.clone().map_err(std::io::Error::other)
    }

    /// The template's control socket, once it listens.
    pub fn socket(&self) -> std::io::Result<&Path> {
        self.wait_ready()?;
        Ok(&self.socket)
    }

    /// Hands an upgraded connection to the template; the receiver resolves once
    /// the process serving it has exited.
    pub fn connect(
        &self,
        socket: std::net::TcpStream,
        buffered: Vec<u8>,
        profile: Option<usize>,
    ) -> std::io::Result<tokio::sync::oneshot::Receiver<()>> {
        self.socket().and_then(|template| connect(template, socket, buffered, profile))
    }
}

impl Drop for Template {
    fn drop(&mut self) {
        TEMPLATE_PID.store(0, std::sync::atomic::Ordering::Relaxed);
        if self.exited.get_mut().unwrap_or_else(|e| e.into_inner()).is_none() {
            // SAFETY: our own child, not reaped yet.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                libc::waitpid(self.pid, std::ptr::null_mut(), 0);
            }
        }
        // Derived templates' sockets too (`<socket>.<id>`, `.conn`).
        remove_socket_files(std::process::id());
    }
}

/// The template process of this server, for [`cleanup_for_exit`].
static TEMPLATE_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// For a server process that exits without dropping its [`Template`] (a
/// signal, or the process it runs for exited): ends the template (the
/// templates derived from it and their spares follow) and removes every
/// socket file of this server. Callable from any thread.
pub fn cleanup_for_exit() {
    let pid = TEMPLATE_PID.swap(0, std::sync::atomic::Ordering::Relaxed);
    // A training build lets the template end by itself (it does when this
    // server's exit closes its stdin), so that it writes its profile.
    if pid > 0 && !cfg!(pyro_pgo_training) {
        // SAFETY: our own child, not reaped yet (only the Template reaps it).
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    remove_socket_files(std::process::id());
}

/// The root template's control socket of the server with pid `server`.
/// Derived templates listen beside it on `<socket>.<id>`, and every
/// template's connection socket is `<control>.conn`.
fn socket_path(server: u32) -> PathBuf {
    std::env::temp_dir().join(format!("pyro-{server}.sock"))
}

/// The server pid in a socket file name of [`socket_path`]'s form.
fn socket_server(name: &str) -> Option<u32> {
    let (pid, rest) = name.strip_prefix("pyro-")?.split_once(".sock")?;
    (rest.is_empty() || rest.starts_with('.')).then_some(())?;
    pid.parse().ok()
}

/// Socket files (by name) in the temporary directory.
fn socket_files() -> impl Iterator<Item = (String, PathBuf)> {
    use std::os::unix::fs::FileTypeExt;
    std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten().filter_map(|entry| {
        let socket = entry.file_type().is_ok_and(|t| t.is_socket());
        let name = entry.file_name().into_string().ok()?;
        socket.then(|| (name, entry.path()))
    })
}

/// Removes every socket file of the server with pid `server`.
fn remove_socket_files(server: u32) {
    for (name, path) in socket_files() {
        if socket_server(&name) == Some(server) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Removes the socket files of servers that are gone (killed before they
/// could remove them). Never this server's own: its template may be binding.
pub(crate) fn remove_stale_sockets() {
    for (name, path) in socket_files() {
        let Some(pid) = socket_server(&name).and_then(|p| libc::pid_t::try_from(p).ok()) else { continue };
        // SAFETY: signal 0 only checks that the process exists.
        let gone =
            unsafe { libc::kill(pid, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Hands an upgraded connection to the template; the receiver resolves once
/// the process serving it has exited.
pub fn connect(
    template: &Path,
    socket: std::net::TcpStream,
    buffered: Vec<u8>,
    profile: Option<usize>,
) -> std::io::Result<tokio::sync::oneshot::Receiver<()>> {
    let (read_end, write_end) = pipe()?;
    // A derived snapshot's template takes its connections directly; anything
    // else goes to the root's (which forwards what is not up yet).
    // The root also takes one whose derived template is not listening
    // (yet): its socket file can exist a moment before it does, and a
    // connect then is refused.
    let mut stream = match profile.map(|id| UnixStream::connect(format!("{}.{id}.conn", template.display()))) {
        Some(Ok(stream)) => stream,
        _ => UnixStream::connect(conn_socket(template))?,
    };
    send_connect(&mut stream, &buffered, profile, &[socket.as_raw_fd(), write_end.as_raw_fd()])?;
    drop(write_end);
    let (mut tx, rx) = tokio::sync::oneshot::channel();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        set_nonblocking(read_end.as_raw_fd())?;
        // SAFETY: `read_end` is an OwnedFd exclusively owned by the AsyncFd and stays open until dropped.
        let async_fd = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(read_end, tokio::io::Interest::READABLE)
        }?;
        handle.spawn(async move {
            // Kept open until the connection ends: closing it now lets the next
            // connection reuse its descriptor number while this one's task is
            // still winding down in the server.
            let _socket = socket;
            let mut buf = [0u8; 64];
            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    ready = async_fd.readable() => {
                        let Ok(mut guard) = ready else { break };
                        loop {
                            match retry_interrupted(|| read_fd(async_fd.get_ref().as_raw_fd(), &mut buf)) {
                                Ok(0) => {
                                    let _ = tx.send(());
                                    return;
                                }
                                Ok(_) => continue,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    guard.clear_ready();
                                    break;
                                }
                                Err(_) => {
                                    let _ = tx.send(());
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            let _ = tx.send(());
        });
    } else {
        std::thread::Builder::new().name("pyro-fork-wait".into()).spawn(move || {
            // Kept open until the connection ends: closing it now lets the next
            // connection reuse its descriptor number while this one's task is
            // still winding down in the server.
            let _socket = socket;
            let mut read_end = std::fs::File::from(read_end);
            let mut byte = [0u8; 1];
            // EOF once the connection's process (the only holder of the write end) has exited.
            while matches!(read_end.read(&mut byte), Ok(n) if n > 0) {}
            let _ = tx.send(());
        })?;
    }
    Ok(rx)
}

/// Where a template (or one of its spares) accepts connections, beside its
/// control socket.
fn conn_socket(control: &Path) -> PathBuf {
    PathBuf::from(format!("{}.conn", control.display()))
}

// ---- Template side -------------------------------------------------------

/// What the template boots and forks: the protocol state of a connection
/// that has no socket yet, with one prepared page per profile.
struct Snapshot {
    browser: Browser<EngineHost>,
    outbox: Outbox,
    outbound: OutboundRx,
    /// Indexed by profile id.
    profiles: Vec<ProfileState>,
    /// Bumped whenever the pages change (a profile booted or set up): spares
    /// forked before are out of date.
    generation: u64,
}

struct ProfileState {
    /// When its page started booting (again when its setup ran).
    started: Instant,
    /// Since when its page has been loaded, as last seen (reset with `started`).
    loaded_at: Option<Instant>,
    /// Settled (one full collection) since it loaded or ran its setup.
    settled: bool,
    /// Its setup steps ran (or it has none).
    set_up: bool,
    /// A derived profile whose page is still labelled with its base's id:
    /// its setup turns that page into its own.
    derive_from: Option<usize>,
    /// Booting until its page is loaded and set up, or its setup failed.
    /// The root keeps every profile's (their templates report theirs).
    status: ProfileStatus,
    /// Its final status was passed on ([`TemplateProcess::report_statuses`]).
    reported: bool,
}

impl ProfileState {
    fn new(profile: &PreparedProfile) -> Self {
        ProfileState {
            started: Instant::now(),
            loaded_at: None,
            settled: false,
            set_up: profile.setup.is_empty(),
            derive_from: None,
            status: ProfileStatus::Booting,
            reported: false,
        }
    }
}

type Waiting = VecDeque<(Vec<u8>, Vec<OwnedFd>, Option<usize>, Instant)>;

/// A connection for another template: its socket, bytes, profile, fds and
/// when it arrived.
type Forward = (PathBuf, Vec<u8>, Option<usize>, Vec<OwnedFd>, Instant);

/// A snapshot to fork off as a template of its own: for a profile derived
/// from `base`, whose page becomes its own once its setup ran; without one
/// (root only), for a profile whose page that template boots.
#[derive(Clone)]
struct Derive {
    base: Option<usize>,
    id: usize,
    profile: PreparedProfile,
    socket: PathBuf,
}

/// A profile shared under a name (root only).
struct Named {
    id: usize,
    /// Leases holding it. None while profiles derived from it keep it.
    holders: HashSet<u64>,
}

/// One template process: the root (spawned by the server), or a profile's
/// (forked from the root, or from the template holding its base profile).
struct TemplateProcess {
    snapshot: Snapshot,
    /// The root's socket: registrations go there.
    root: PathBuf,
    /// This template's control socket (registrations, derives).
    socket: PathBuf,
    listener: UnixListener,
    /// Connections for this template's snapshot: accepted by its spares, or
    /// by the template itself when none is waiting.
    conns: UnixListener,
    watch: std::rc::Rc<pyro_runtime::FdWatch>,
    /// Connections to fork from here.
    waiting: Waiting,
    /// Root only: connections for derived snapshots, until their template listens.
    forwards: VecDeque<Forward>,
    /// Templates to fork off once the pages are ready.
    derives: VecDeque<Derive>,
    /// Root only: where each profile's snapshot is served (`None`: here, as
    /// `--prepare`'s are, and every failed profile).
    holders: Vec<Option<PathBuf>>,
    derived_pids: HashMap<usize, libc::pid_t>,
    /// The write ends of the pipes the templates forked here watch, by
    /// profile: a template whose forker is gone, however it ended, reads EOF
    /// and exits. (A retired template may be killed before it has read that
    /// one forked from it is retired too.)
    lifelines: HashMap<usize, OwnedFd>,
    /// A forked template's end of its forker's pipe.
    forker: Option<OwnedFd>,
    /// Retired derived templates told to exit, not reaped yet, with when
    /// they get SIGKILL instead. Nothing waits for them: a large process can
    /// take a while to exit, and this loop serves every other profile.
    terminating: Vec<(libc::pid_t, Instant, bool)>,
    is_root: bool,
    /// A profile's template's own profile (whose status it reports to the root).
    own: Option<usize>,
    /// Root only: profiles shared by name, retired with their last holder.
    names: HashMap<String, Named>,
    /// Root only: profiles registered without a name (and `--prepare`'s),
    /// kept until unregistered by id.
    pinned: HashSet<usize>,
    /// Root only: open leases, the streams that connections' processes keep
    /// open while they live.
    leases: HashMap<u64, UnixStream>,
    next_lease: u64,
    /// Root only: derives for a base whose template is not listening yet
    /// (it is forked once its own base is ready), with where and since when.
    pending_derives: VecDeque<(PathBuf, Derive, Instant)>,
    /// Forked children waiting for a connection (accepting on `conns`), as
    /// our end of a pair: the spare closes its end once it has taken one,
    /// and we close ours to drop it. Forked at `spares_generation`.
    spares: VecDeque<UnixStream>,
    spares_generation: u64,
    /// Non-blocking pipe spares write 1 byte to when they accept a connection.
    spare_taken_read: Option<OwnedFd>,
    spare_taken_write: Option<OwnedFd>,
    /// Non-blocking self-pipe `child_notification` writes 1 byte to on `SIGCHLD`.
    sigchld_read: Option<OwnedFd>,
    sigchld_write: Option<OwnedFd>,
    /// Earliest time to retry `ForkSession::begin` after a failed `prepare_for_fork`.
    fork_retry_at: Option<Instant>,
}

/// Entry point of a template process launched as `serve --template <socket>`
/// (the server forks its own instead: [`Template::spawn`]).
pub fn template_main(options: &ServeOptions, socket: &Path) -> ExitCode {
    match run_template(options, socket) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let (TemplateError::Options(e) | TemplateError::Other(e)) = e;
            eprintln!("pyro serve --fork: template: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Why the template could not start.
enum TemplateError {
    /// The options do not make a browser profile (the server finds the same).
    Options(String),
    Other(String),
}

impl From<String> for TemplateError {
    fn from(e: String) -> Self {
        TemplateError::Other(e)
    }
}

fn signal_ready(ready_w: OwnedFd) {
    let _ = retry_interrupted(|| {
        // SAFETY: one byte from a valid buffer to an owned pipe write end.
        let n = unsafe { libc::write(ready_w.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
        if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n) }
    });
    drop(ready_w);
}

fn run_template(options: &ServeOptions, socket: &Path) -> Result<(), TemplateError> {
    run_template_with_ready(options, socket, None)
}

fn run_template_with_ready(
    options: &ServeOptions,
    socket: &Path,
    ready_w: Option<OwnedFd>,
) -> Result<(), TemplateError> {
    // A fork needs every other thread gone: a page's workers wait for the child.
    pyro_webapi::hold_for_fork();
    // Before profile preload, VM and network threads, and every template fork.
    pyro_js::prepare_process_for_fork();
    // What the template compiles goes to the bytecode cache before it goes
    // on: a writer thread would be alive at a fork, and the template has the
    // time. The processes forked for connections write on a thread again.
    if let Some(cache) = pyro_js::bytecode_cache::default() {
        cache.set_write_mode(pyro_js::bytecode_cache::WriteMode::Inline);
    }
    crate::fork_stats::init();
    let profile = crate::serve::browser_profile(options).map_err(TemplateError::Options)?;
    if !supported() {
        return Err("this JavaScriptCore cannot fork (build the patched one: scripts/jsc/build.sh)".to_string().into());
    }
    // Fonts without CoreText, loaded before any fork (children inherit
    // them): see pyro_render::use_fork_safe_fonts. On a thread of their own
    // while this one creates the engine (and static files preload concurrently).
    #[cfg(feature = "render")]
    let fonts = {
        crate::engine::set_fork_template(true);
        pyro_render::load_fork_safe_fonts()
    };
    // JavaScriptCore's table of time zones, which a VM no longer builds: here
    // once, beside the engine, instead of in every page that formats a date.
    let time_zones = pyro_js::prepare_time_zones();

    let thread = EngineHost::prepare_thread_with(&profile, true);
    let mut thread = match thread {
        Ok(thread) => thread,
        Err(e) => {
            if let Some(time_zones) = time_zones {
                let _ = time_zones.join();
            }
            #[cfg(feature = "render")]
            if let Some(fonts) = fonts {
                let _ = fonts.join();
            }
            let _ = profile.net.static_files.join_preload();
            return Err(e.message.into());
        }
    };
    profile.net.static_files.join_preload().map_err(|_| "preloading static files panicked".to_string())?;
    precompile_static_modules(&thread.browser.engine, &profile.net.static_files);
    // Whatever happened: no thread of ours may be left when this process forks.
    if let Some(time_zones) = time_zones {
        time_zones.join().map_err(|_| "building the time zone table panicked".to_string())?;
    }
    #[cfg(feature = "render")]
    if let Some(fonts) = fonts {
        fonts.join().map_err(|_| "loading the system fonts panicked".to_string())?;
    }
    let profiles: Vec<PreparedProfile> = profile.prepared.iter().map(one_page).collect();
    let pages = EngineHost::preboot(&mut thread, &profiles);
    let (outbox, outbound) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
    let mut host = EngineHost::with_thread(thread, outbox.clone(), EngineHost::body_budget()).map_err(|e| e.message)?;
    host.adopt_prebooted(pages);
    let states = profiles.iter().map(ProfileState::new).collect();
    let holders = vec![None; profiles.len()];
    // `--prepare`'s profiles stay for the server's lifetime.
    let pinned = (0..profiles.len()).collect();
    let browser = Browser::with_prepared(host, profiles);
    let snapshot = Snapshot { browser, outbox, outbound, profiles: states, generation: 0 };

    // The connection socket first: the server takes the control socket (and readiness pipe) as the sign that both listen.
    let conns = bind_nonblocking(&conn_socket(socket))?;
    let listener = bind_nonblocking(socket)?;
    let (spare_taken_read, spare_taken_write) = nonblocking_pipe().map_err(|e| e.to_string())?;
    let (sigchld_read, sigchld_write) = nonblocking_pipe().map_err(|e| e.to_string())?;
    SIGCHLD_WAKE_FD.store(sigchld_write.as_raw_fd(), std::sync::atomic::Ordering::Relaxed);
    if let Some(ready_w) = ready_w {
        signal_ready(ready_w);
    }
    let watch = pyro_runtime::FdWatch::new(listener.as_raw_fd());
    let mut t = TemplateProcess {
        snapshot,
        root: socket.to_path_buf(),
        socket: socket.to_path_buf(),
        listener,
        conns,
        watch,
        waiting: VecDeque::new(),
        forwards: VecDeque::new(),
        derives: VecDeque::new(),
        holders,
        derived_pids: HashMap::new(),
        lifelines: HashMap::new(),
        forker: None,
        terminating: Vec::new(),
        is_root: true,
        own: None,
        names: HashMap::new(),
        pinned,
        leases: HashMap::new(),
        next_lease: 1,
        pending_derives: VecDeque::new(),
        spares: VecDeque::new(),
        spares_generation: 0,
        spare_taken_read: Some(spare_taken_read),
        spare_taken_write: Some(spare_taken_write),
        sigchld_read: Some(sigchld_read),
        sigchld_write: Some(sigchld_write),
        fork_retry_at: None,
    };
    t.reset_watch();

    install_child_notifications();
    'serve: loop {
        t.drain_spare_taken();
        t.drain_sigchld();
        t.reap_children();
        t.accept_all();
        t.end_leases();
        // Spares that took a connection have closed their end.
        t.spares.retain(|spare| !readable(spare.as_raw_fd()));
        if t.spares.is_empty() {
            t.accept_conns();
        }
        t.forward_waiting();
        t.deliver_pending_derives();
        let ready = ready_to_fork(&mut t.snapshot);
        // Before any fork: a child must not report what this process did.
        t.report_statuses();
        if ready {
            if t.spares_generation != t.snapshot.generation {
                t.spares.clear(); // their pages are out of date: they exit
                t.spares_generation = t.snapshot.generation;
            }
            t.derives.retain(|derive| {
                !derive.base.is_some_and(|base| t.snapshot.browser.prepared_profile_failure(base).is_some())
            });
            if (!t.derives.is_empty() || !t.waiting.is_empty() || t.spares.len() < spares_wanted())
                && t.fork_retry_at.is_none_or(|at| Instant::now() >= at)
            {
                if let Some(mut session) = ForkSession::begin(&t.snapshot) {
                    t.fork_retry_at = None;
                    let mut forked_derived = false;
                    let mut attempted_derive = false;
                    while let Some(derive) = t.derives.pop_front() {
                        attempted_derive = true;
                        let id = derive.id;
                        if t.fork_template(&mut session, derive) {
                            continue 'serve; // this process is now that profile's template
                        }
                        if t.derived_pids.contains_key(&id) {
                            forked_derived = true;
                        }
                    }
                    if t.is_root && attempted_derive {
                        t.forward_waiting();
                        t.deliver_pending_derives();
                    } else if !t.is_root && forked_derived {
                        notify(&t.root, &Message::Listening);
                    }
                    if t.waiting.len() == 1 {
                        if let Some((buffered, fds, profile, _)) = t.waiting.pop_front() {
                            if let Some(child) = t.fork_connection(&mut session, &options.server, buffered, fds, profile) {
                                // Only the forked child gets here, and it is done.
                                exit_child(child);
                            }
                        }
                    } else if t.waiting.len() > 1 {
                        let mut pending: Vec<(libc::pid_t, Option<RawFd>, Vec<u8>, Vec<OwnedFd>, Option<usize>)> =
                            Vec::with_capacity(t.waiting.len());
                        while let Some((buffered, fds, profile, _)) = t.waiting.pop_front() {
                            let (forked, read) = session.fork_pipelined(&t.snapshot, "conn");
                            match forked {
                                Forked::Child => {
                                    drop(pending);
                                    t.leave_template();
                                    t.spare_taken_write = None;
                                    unsafe { libc::close(t.conns.as_raw_fd()) };
                                    crate::fork_stats::mark("taken");
                                    exit_child(t.serve_child(&options.server, buffered, fds, "conn", profile));
                                }
                                Forked::Parent(pid) => pending.push((pid, read, buffered, fds, profile)),
                                Forked::Failed => {}
                            }
                        }
                        for (pid, read, buffered, fds, profile) in pending {
                            if !session.finish_pipelined(pid, read) {
                                if let Some(child) =
                                    t.fork_connection(&mut session, &options.server, buffered, fds, profile)
                                {
                                    exit_child(child);
                                }
                            }
                        }
                    }
                    if let Some(child) = t.refill_spares(&mut session, &options.server) {
                        exit_child(child);
                    }
                    session.finish(&t.snapshot);
                } else {
                    t.fork_retry_at = Some(Instant::now() + Duration::from_millis(100));
                }
            }
        }
        // Boot what is booting; wake for the next message, connection, taken
        // spare, or exact transition deadline.
        if !ready && t.snapshot.browser.host().has_pending_events() {
            t.snapshot.browser.host_mut().flush();
            t.snapshot.drain();
            continue 'serve;
        }
        let boot_until = (!ready).then(|| boot_deadline(&t.snapshot)).flatten();
        let derive_until = earliest_derive_deadline(&t.forwards, &t.pending_derives);
        let term_until = earliest_terminating_deadline(&t.terminating);
        let deadline = [boot_until, derive_until, term_until, t.fork_retry_at].into_iter().flatten().min();
        t.watch_listener();
        let watch = &t.watch;
        let _ = watch.take_ready();
        let outcome = if ready {
            // Once booted, the root template must remain frozen: pumping its
            // page event loop while waiting for fork requests would fire live
            // page timers (e.g. 5-minute SPA GC timers) and stall forks.
            pyro_runtime::RunOutcome::Idle
        } else if !pyro_browser::clock::virtual_time() {
            let booting = collect_boot_watches(&t.snapshot);
            let host = t.snapshot.browser.host_mut();
            host.thread.event_loop.run_until(&mut host.thread.browser, deadline, false, |b| {
                if watch.take_ready() {
                    return true;
                }
                let now = Instant::now();
                booting.iter().any(|w| boot_transitioned(b, w, now))
            })
        } else {
            t.snapshot.browser.host_mut().run_until_work(deadline, || watch.take_ready())
        };
        if !ready {
            t.snapshot.browser.host_mut().flush();
            t.snapshot.drain();
        }
        if matches!(outcome, pyro_runtime::RunOutcome::Idle) {
            let mut fds = vec![t.listener.as_raw_fd(), 0];
            if t.spares.is_empty() {
                fds.push(t.conns.as_raw_fd());
            }
            fds.extend(t.spare_taken_read.iter().map(|f| f.as_raw_fd()));
            fds.extend(t.sigchld_read.iter().map(|f| f.as_raw_fd()));
            fds.extend(t.spares.iter().map(|s| s.as_raw_fd()));
            fds.extend(t.leases.values().map(|s| s.as_raw_fd()));
            fds.extend(t.forker.iter().map(|f| f.as_raw_fd()));
            let timeout_ms = match deadline {
                Some(d) => {
                    let rem = d.saturating_duration_since(Instant::now());
                    i32::try_from(rem.as_millis() + u128::from(rem.subsec_nanos() % 1_000_000 != 0))
                        .unwrap_or(i32::MAX)
                }
                None => -1,
            };
            poll_readable(&fds, timeout_ms);
        }
        // The write end is closed: only the forker held it.
        let forker_gone = t.forker.as_ref().is_some_and(|f| readable(f.as_raw_fd()));
        if server_gone() || forker_gone {
            let _ = std::fs::remove_file(&t.socket);
            let _ = std::fs::remove_file(conn_socket(&t.socket));
            end_template(t);
            return Ok(());
        }
    }
}

impl TemplateProcess {
    fn reset_watch(&mut self) {
        self.watch = pyro_runtime::FdWatch::new(self.listener.as_raw_fd());
        self.watch.set_interest(true, false);
        self.snapshot.browser.host_mut().thread.event_loop.watch_fd(Some(self.watch.clone()));
        self.watch_listener();
    }

    /// Wakes the loop for control messages, pipe events, and connections while
    /// no spare is there to take them.
    fn watch_listener(&self) {
        // The server (every template has its stdin) or this template's forker
        // gone: the template ends now, not at its next look.
        let forker = self.forker.as_ref().map_or(-1, |f| f.as_raw_fd());
        let spare_taken = self.spare_taken_read.as_ref().map_or(-1, |f| f.as_raw_fd());
        let conns = if self.spares.is_empty() { self.conns.as_raw_fd() } else { -1 };
        let sigchld = self.sigchld_read.as_ref().map_or(-1, |f| f.as_raw_fd());
        self.watch.also_wake_for([0, forker, spare_taken, conns, sigchld]);
    }

    fn drain_spare_taken(&self) {
        if let Some(fd) = &self.spare_taken_read {
            drain_pipe(fd.as_raw_fd());
        }
    }

    fn drain_sigchld(&self) {
        if let Some(fd) = &self.sigchld_read {
            drain_pipe(fd.as_raw_fd());
        }
    }

    /// Reads every pending message: registrations are handled now,
    /// connections and derived templates wait until the pages are ready.
    fn accept_all(&mut self) {
        while let Ok((mut stream, _)) = self.listener.accept() {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let Ok((message, fds)) = recv_message(&mut stream) else { continue };
            match message {
                Message::Connect { buffered, profile } if fds.len() == 2 => {
                    self.take_connection(buffered, profile, fds)
                }
                Message::Connect { .. } => {}
                Message::Register { profile, name, lease } => {
                    let reply = match self.register(profile, name, lease) {
                        Ok(id) => Registered { profile_id: Some(id), error: None, status: Some(self.status_of(id)) },
                        Err(e) => Registered { profile_id: None, error: Some(e), status: None },
                    };
                    let _ = send(&mut stream, &reply, &[]);
                }
                Message::Adopt { name, lease } => {
                    let reply = match self.adopt(&name, lease) {
                        Ok((id, profile)) => Adopted {
                            profile_id: Some(id),
                            profile: Some(profile),
                            error: None,
                            status: Some(self.status_of(id)),
                        },
                        Err(e) => Adopted { profile_id: None, profile: None, error: Some(e), status: None },
                    };
                    let _ = send(&mut stream, &reply, &[]);
                }
                Message::Status { profile_id } => {
                    let reply = if !self.is_root {
                        StatusReply { status: None, error: Some("status queries go to the root template".into()) }
                    } else if self.snapshot.browser.prepared_profile_active(profile_id) {
                        StatusReply { status: Some(self.status_of(profile_id)), error: None }
                    } else {
                        StatusReply { status: None, error: Some(format!("no profile {profile_id}")) }
                    };
                    let _ = send(&mut stream, &reply, &[]);
                }
                Message::Outcome { profile_id, error } => self.outcome(profile_id, error),
                Message::Release { name, lease } => {
                    let reply = match self.release(&name, lease) {
                        Ok(release) => Released { release: Some(release), error: None },
                        Err(e) => Released { release: None, error: Some(e) },
                    };
                    let _ = send(&mut stream, &reply, &[]);
                }
                Message::Lease if self.is_root => {
                    let lease = self.next_lease;
                    self.next_lease += 1;
                    if send(&mut stream, &Leased { lease }, &[]).is_ok() && stream.set_nonblocking(true).is_ok() {
                        self.leases.insert(lease, stream);
                    }
                }
                Message::Lease => {}
                Message::Profiles => {
                    let _ = send(&mut stream, &Listed { profiles: self.named_profiles() }, &[]);
                }
                Message::Unregister { profile_id } | Message::RetireDerived { profile_id } => {
                    let result = if matches!(message, Message::Unregister { .. }) {
                        self.unregister(profile_id)
                    } else {
                        self.retire_derived(profile_id)
                    };
                    let reply = match result {
                        Ok(removed) => Unregistered { removed, error: None },
                        Err(error) => Unregistered { removed: false, error: Some(error) },
                    };
                    let _ = send(&mut stream, &reply, &[]);
                }
                Message::Listening => {}
                Message::Derive { base, id, profile, socket } => {
                    self.derives.push_back(Derive { base: Some(base), id, profile, socket });
                    let _ = send(&mut stream, &Registered { profile_id: Some(id), error: None, status: None }, &[]);
                }
            }
        }
    }

    /// Takes the connections no spare took.
    fn accept_conns(&mut self) {
        while let Ok((mut stream, _)) = self.conns.accept() {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            if let Ok((Message::Connect { buffered, profile }, fds)) = recv_message(&mut stream) {
                if fds.len() == 2 {
                    self.take_connection(buffered, profile, fds);
                }
            }
        }
    }

    /// Forks for a connection here, or passes it to the template holding
    /// the snapshot it asked for.
    fn take_connection(&mut self, buffered: Vec<u8>, profile: Option<usize>, fds: Vec<OwnedFd>) {
        if profile.is_some_and(|id| !self.snapshot.browser.prepared_profile_active(id)) {
            return;
        }
        // A failed profile's template may never listen: a fork from here
        // tells the connection why (its acquisition fails with the error).
        let failed = profile.is_some_and(|id| self.snapshot.browser.prepared_profile_failure(id).is_some());
        match profile.and_then(|id| self.holders.get(id).cloned().flatten()).filter(|_| !failed) {
            Some(path) => self.forwards.push_back((path, buffered, profile, fds, Instant::now())),
            None => self.waiting.push_back((buffered, fds, profile, Instant::now())),
        }
    }

    /// Passes connections on to the templates of derived snapshots (they
    /// start listening once forked, so a connection may wait a little).
    fn forward_waiting(&mut self) {
        for _ in 0..self.forwards.len() {
            let Some((path, buffered, profile, fds, since)) = self.forwards.pop_front() else { break };
            if profile.is_some_and(|id| !self.snapshot.browser.prepared_profile_active(id)) {
                continue; // retired meanwhile: dropping it closes the connection
            }
            if profile.is_some_and(|id| self.snapshot.browser.prepared_profile_failure(id).is_some()) {
                // Failed meanwhile: its template may never listen.
                self.waiting.push_back((buffered, fds, profile, since));
                continue;
            }
            let raw = [fds[0].as_raw_fd(), fds[1].as_raw_fd()];
            let sent = UnixStream::connect(conn_socket(&path))
                .and_then(|mut s| send_connect(&mut s, &buffered, profile, &raw));
            if sent.is_err() && since.elapsed() < DERIVE_WAIT {
                self.forwards.push_back((path, buffered, profile, fds, since));
            }
        }
    }

    /// Passes on derives whose base's template has started listening.
    fn deliver_pending_derives(&mut self) {
        for _ in 0..self.pending_derives.len() {
            let Some((holder, derive, since)) = self.pending_derives.pop_front() else { break };
            if !self.snapshot.browser.prepared_profile_active(derive.id) {
                continue; // retired meanwhile
            }
            // Only derives for another template wait here: they have a base.
            let Some(base) = derive.base else { continue };
            if deliver_derive(&holder, base, &derive) {
                continue;
            }
            if since.elapsed() < DERIVE_WAIT {
                self.pending_derives.push_back((holder, derive, since));
            } else {
                let error = format!("the template of its base profile {} did not start", self.label(base));
                self.report_failure(derive.id, error);
            }
        }
    }

    /// Adds a profile, or finds the same one. With a name, `lease` holds it
    /// under that name, which every connection shares: registering the same
    /// definition again (from any client) finds the profile booted. One whose
    /// setup failed is not found: the same definition boots again, and under
    /// a name the name moves to that new attempt, its holders with it.
    fn register(
        &mut self,
        profile: PreparedProfile,
        name: Option<String>,
        lease: Option<u64>,
    ) -> Result<usize, String> {
        if !self.is_root {
            return Err("registrations go to the root template".into());
        }
        let profile = self.inherit_from_base(one_page(&profile))?;
        let Some(name) = name else {
            let id = self.boot(profile)?;
            self.pinned.insert(id);
            return Ok(id);
        };
        let lease = self.live_lease(lease)?;
        if let Some(named) = self.names.get_mut(&name) {
            let failed = self.snapshot.browser.prepared_profile_failure(named.id).is_some();
            let same = self.snapshot.browser.prepared_profiles()[named.id] == profile;
            if same && !failed {
                named.holders.insert(lease);
                return Ok(named.id);
            }
            if !same && !named.holders.is_empty() {
                return Err(format!("profile {name} is registered with a different definition (release it first)"));
            }
        }
        let id = self.boot(profile)?;
        // Nobody holds the name (profiles derived from it keep the old
        // profile), or its setup failed: it moves to the new profile.
        let mut holders = HashSet::from([lease]);
        if let Some(old) = self.names.remove(&name) {
            holders.extend(old.holders);
            if old.id != id {
                self.retire_unused(old.id);
            }
        }
        self.names.insert(name, Named { id, holders });
        Ok(id)
    }

    /// A derived profile's page is its base's, in its base's browser context:
    /// it has its base's `userAgent` and proxy. Given again they must be the
    /// same, and left out they are filled in (one definition either way).
    fn inherit_from_base(&self, mut profile: PreparedProfile) -> Result<PreparedProfile, String> {
        let browser = &self.snapshot.browser;
        let Some(base) = profile.base.filter(|&b| browser.prepared_profile_active(b)) else {
            return Ok(profile); // `boot` reports a missing base
        };
        let of_base = &browser.prepared_profiles()[base];
        let differs = |own: &Option<String>, base: &Option<String>| own.is_some() && own != base;
        if differs(&profile.user_agent, &of_base.user_agent)
            || differs(&profile.proxy_server, &of_base.proxy_server)
            || differs(&profile.proxy_bypass_list, &of_base.proxy_bypass_list)
            || differs(&profile.locale, &of_base.locale)
            || differs(&profile.timezone_id, &of_base.timezone_id)
        {
            return Err(format!(
                "a profile with a base has its base's userAgent, proxyServer, proxyBypassList, locale and \
                 timezoneId (profile {}): leave them out",
                self.label(base)
            ));
        }
        profile.user_agent.clone_from(&of_base.user_agent);
        profile.proxy_server.clone_from(&of_base.proxy_server);
        profile.proxy_bypass_list.clone_from(&of_base.proxy_bypass_list);
        profile.locale.clone_from(&of_base.locale);
        profile.timezone_id.clone_from(&of_base.timezone_id);
        Ok(profile)
    }

    /// How far profile `id` is.
    fn status_of(&self, id: usize) -> ProfileStatus {
        match self.snapshot.browser.prepared_profile_failure(id) {
            Some(error) => ProfileStatus::Failed { error: error.to_owned() },
            None => self.snapshot.profiles.get(id).map_or(ProfileStatus::Booting, |s| s.status.clone()),
        }
    }

    /// A profile in messages: its name (the first, when several name it), else its id.
    fn label(&self, id: usize) -> String {
        let mut names: Vec<&String> = self.names.iter().filter(|(_, n)| n.id == id).map(|(name, _)| name).collect();
        names.sort();
        names.first().map_or_else(|| id.to_string(), |name| (*name).clone())
    }

    /// Passes on what became of the profiles once it is final: a derived
    /// template tells the root about its own profile; the root fails what
    /// was built on a profile that failed.
    fn report_statuses(&mut self) {
        for id in 0..self.snapshot.profiles.len() {
            let state = &mut self.snapshot.profiles[id];
            if state.reported || !state.status.is_final() {
                continue;
            }
            state.reported = true;
            let error = match &state.status {
                ProfileStatus::Failed { error } => Some(error.clone()),
                _ => None,
            };
            if self.is_root {
                if let Some(error) = error {
                    self.record_failure(id, error);
                }
            } else if self.own == Some(id) {
                notify(&self.root, &Message::Outcome { profile_id: id, error });
            }
        }
    }

    /// A profile's template's report on its own profile (root only).
    fn outcome(&mut self, id: usize, error: Option<String>) {
        if !self.is_root || !self.snapshot.browser.prepared_profile_active(id) {
            return;
        }
        match error {
            Some(error) => self.record_failure(id, error),
            None => {
                let state = &mut self.snapshot.profiles[id];
                if !state.status.is_final() {
                    state.status = ProfileStatus::Ready;
                    state.reported = true;
                }
            }
        }
    }

    /// Profile `id` failed (root only): no page of it is handed out from now
    /// on, whatever is still to be built on it is not, and the profiles
    /// derived from it fail with it. It stays registered until it is retired
    /// as usual, so that its holders and adopters learn why.
    fn record_failure(&mut self, id: usize, error: String) {
        let browser = &mut self.snapshot.browser;
        if !browser.prepared_profile_active(id) {
            return;
        }
        browser.fail_prepared_profile(id, error);
        let error = browser.prepared_profile_failure(id).unwrap_or_default().to_owned();
        let state = &mut self.snapshot.profiles[id];
        state.status = ProfileStatus::Failed { error: error.clone() };
        state.reported = true;
        self.derives.retain(|d| d.id != id);
        self.pending_derives.retain(|(_, d, _)| d.id != id);
        // Spares have it as it was; connections for it are served from here.
        self.snapshot.generation += 1;
        self.spares.clear();
        let browser = &self.snapshot.browser;
        let derived: Vec<usize> = (0..browser.prepared_profiles().len())
            .filter(|&c| browser.prepared_profile_active(c) && browser.prepared_profiles()[c].base == Some(id))
            .filter(|&c| browser.prepared_profile_failure(c).is_none())
            .collect();
        let label = self.label(id);
        for child in derived {
            let error = format!("base profile {label} failed: {error}");
            eprintln!("pyro: template: profile {child}: {error}");
            self.record_failure(child, error);
        }
    }

    /// A failure found here: recorded (root) or reported to the root.
    fn report_failure(&mut self, id: usize, error: String) {
        eprintln!("pyro: template: profile {id}: {error}");
        if self.is_root {
            self.record_failure(id, error);
        } else {
            notify(&self.root, &Message::Outcome { profile_id: id, error: Some(error) });
        }
    }

    /// The active profile with this definition, else a new one, in a
    /// template of its own: a plain one is forked off this template, which
    /// boots nothing itself, and a derived one off the template holding its
    /// base. Not one whose setup failed: that is tried again.
    fn boot(&mut self, profile: PreparedProfile) -> Result<usize, String> {
        let browser = &self.snapshot.browser;
        if let Some(id) = browser.prepared_profiles().iter().enumerate().find_map(|(id, p)| {
            let usable = browser.prepared_profile_active(id) && browser.prepared_profile_failure(id).is_none();
            (usable && *p == profile).then_some(id)
        }) {
            return Ok(id);
        }
        if let Some(base) = profile.base {
            if !self.snapshot.browser.prepared_profile_active(base) {
                return Err(format!("no profile {base} to start from"));
            }
        }
        let active =
            browser.prepared_profiles().iter().enumerate().filter(|(id, _)| browser.prepared_profile_active(*id));
        if let Some(conflict) = profile.timezone_conflict(active.map(|(_, p)| p)) {
            return Err(conflict);
        }
        self.snapshot.profiles.push(ProfileState::new(&profile));
        // Its page is never here, so the pages here stay as they are, and so
        // do the spares: they pass on connections for ids they do not know.
        let id = self.snapshot.browser.add_unbooted_profile(profile.clone());
        self.holders.resize(id + 1, None);
        let base = profile.base;
        if let Some((base, error)) = base.and_then(|b| Some((b, self.snapshot.browser.prepared_profile_failure(b)?))) {
            // Built on a profile that failed: it fails with it.
            let error = format!("base profile {} failed: {error}", self.label(base));
            self.report_failure(id, error);
            return Ok(id);
        }
        let socket = PathBuf::from(format!("{}.{id}", self.root.display()));
        let _ = std::fs::remove_file(&socket);
        self.holders[id] = Some(socket.clone());
        let derive = Derive { base, id, profile, socket };
        match base.and_then(|base| Some((base, self.holders[base].clone()?))) {
            // Off this template: its own profile, or one built on a page here.
            None => self.derives.push_back(derive),
            // That template may not be listening yet: it is forked once its
            // own base is ready, and only then can it take derives.
            Some((base, holder)) => {
                if !deliver_derive(&holder, base, &derive) {
                    self.pending_derives.push_back((holder, derive, Instant::now()));
                }
            }
        }
        Ok(id)
    }

    /// `lease` if it is open (its connection has not ended).
    fn live_lease(&self, lease: Option<u64>) -> Result<u64, String> {
        lease.filter(|l| self.leases.contains_key(l)).ok_or_else(|| "the connection's lease has ended".to_owned())
    }

    /// Holds the profile registered as `name`: its id and definition. One
    /// whose setup failed is not held (its status says why).
    fn adopt(&mut self, name: &str, lease: u64) -> Result<(usize, PreparedProfile), String> {
        if !self.is_root {
            return Err("adoptions go to the root template".into());
        }
        let lease = self.live_lease(Some(lease))?;
        let named = self.names.get_mut(name).ok_or_else(|| format!("no profile {name}"))?;
        if self.snapshot.browser.prepared_profile_failure(named.id).is_none() {
            named.holders.insert(lease);
        }
        Ok((named.id, self.snapshot.browser.prepared_profiles()[named.id].clone()))
    }

    /// Drops `lease`'s hold on `name`; the profile is retired once nothing uses it.
    fn release(&mut self, name: &str, lease: u64) -> Result<ProfileRelease, String> {
        if !self.is_root {
            return Err("releases go to the root template".into());
        }
        let Some(named) = self.names.get_mut(name) else { return Ok(ProfileRelease::default()) };
        if !named.holders.remove(&lease) {
            return Ok(ProfileRelease::default());
        }
        let id = named.id;
        Ok(ProfileRelease { released: true, retired: self.retire_unused(id) })
    }

    /// Ends the holds of connections whose process has exited: their lease
    /// stream reads EOF (however the process ended).
    fn end_leases(&mut self) {
        let ended: Vec<u64> = self.leases.iter().filter(|(_, s)| lease_ended(s)).map(|(l, _)| *l).collect();
        for lease in ended {
            self.leases.remove(&lease);
            let held: Vec<String> =
                self.names.iter().filter(|(_, n)| n.holders.contains(&lease)).map(|(name, _)| name.clone()).collect();
            for name in held {
                let _ = self.release(&name, lease);
            }
        }
    }

    /// Retires profile `id` once nothing uses it: no connection holds it by
    /// name, it was not registered without one, and no profile derives from
    /// it. Its base is checked next. Whether it was retired.
    fn retire_unused(&mut self, id: usize) -> bool {
        let browser = &self.snapshot.browser;
        if !browser.prepared_profile_active(id) || self.pinned.contains(&id) {
            return false;
        }
        if self.names.values().any(|n| n.id == id && !n.holders.is_empty()) {
            return false;
        }
        if !matches!(browser.check_profile_retirement(id), Ok(true)) {
            return false; // a profile still derives from it
        }
        let base = browser.prepared_profiles()[id].base;
        match self.retire(id) {
            Ok(true) => {
                self.names.retain(|_, n| n.id != id);
                if let Some(base) = base {
                    self.retire_unused(base);
                }
                true
            }
            Ok(false) => false,
            Err(e) => {
                eprintln!("pyro: template: retiring profile {id}: {e}");
                false
            }
        }
    }

    /// The named profiles, by name.
    fn named_profiles(&self) -> Vec<NamedProfile> {
        let profiles = self.snapshot.browser.prepared_profiles();
        let mut list: Vec<NamedProfile> = self
            .names
            .iter()
            .map(|(name, n)| NamedProfile {
                name: name.clone(),
                profile_id: n.id,
                holders: n.holders.len(),
                url: profiles[n.id].url.clone(),
                base: profiles[n.id].base,
                status: self.status_of(n.id),
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    fn reap_children(&mut self) {
        loop {
            let mut status = 0;
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            let pid = unsafe { libc::wait4(-1, &mut status, libc::WNOHANG, &mut usage) };
            if pid < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if pid <= 0 {
                break;
            }
            crate::fork_stats::reaped(pid, &usage);
            // A derived template exits only when it is retired (no longer
            // in `derived_pids` then): its profile has no snapshot any more.
            let lost = self.derived_pids.iter().find(|(_, child)| **child == pid).map(|(id, _)| *id);
            self.derived_pids.retain(|_, child| *child != pid);
            if let Some(id) = lost {
                self.lifelines.remove(&id);
            }
            self.terminating.retain(|(child, _, _)| *child != pid);
            if let Some(id) = lost {
                use std::os::unix::process::ExitStatusExt;
                let status = std::process::ExitStatus::from_raw(status);
                self.report_failure(id, format!("its template process exited ({status})"));
            }
        }
        let now = Instant::now();
        for (pid, deadline, killed) in &mut self.terminating {
            if !*killed && now >= *deadline {
                // SAFETY: our child, not reaped yet (reaping removes it from this list).
                unsafe { libc::kill(*pid, libc::SIGKILL) };
                *killed = true;
            }
        }
    }

    fn retire_derived(&mut self, id: usize) -> Result<bool, String> {
        let before = self.derives.len();
        self.derives.retain(|derive| derive.id != id);
        let mut removed = self.derives.len() != before;
        self.lifelines.remove(&id);
        if let Some(pid) = self.derived_pids.remove(&id) {
            // SAFETY: our child, not reaped yet (reaping removes it from derived_pids).
            unsafe { libc::kill(pid, libc::SIGTERM) };
            self.terminating.push((pid, Instant::now() + Duration::from_millis(500), false));
            removed = true;
        }
        let path = PathBuf::from(format!("{}.{id}", self.root.display()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(conn_socket(&path));
        Ok(removed)
    }

    /// Retires profile `id` by id (`unregisterPreparedPage {profileId}`): a
    /// profile some connection still holds by name stays until it is released.
    fn unregister(&mut self, id: usize) -> Result<bool, String> {
        if !self.is_root {
            return Err("profile retirement goes to the root template".into());
        }
        self.pinned.remove(&id);
        if self.names.values().any(|n| n.id == id) {
            return Ok(self.retire_unused(id));
        }
        let base = self.snapshot.browser.prepared_profiles().get(id).and_then(|p| p.base);
        let retired = self.retire(id)?;
        if let (true, Some(base)) = (retired, base) {
            self.retire_unused(base);
        }
        Ok(retired)
    }

    /// Retires profile `id` (its own template too) unless profiles derive from it.
    fn retire(&mut self, id: usize) -> Result<bool, String> {
        if !self.snapshot.browser.check_profile_retirement(id).map_err(|e| e.message)? {
            return Ok(false);
        }
        let base = self.snapshot.browser.prepared_profiles()[id].base;
        // `--prepare`'s page is here; any other profile's is in its own template.
        let here = base.is_none() && self.holders[id].is_none();
        if !here {
            let pending = self.pending_derives.len();
            self.pending_derives.retain(|(_, derive, _)| derive.id != id);
            if self.pending_derives.len() == pending {
                // Its template was forked by the one holding its base, else by this one.
                match base.and_then(|base| self.holders.get(base).cloned().flatten()) {
                    // Not waiting for that template: it may be running a setup.
                    Some(holder) => notify(&holder, &Message::RetireDerived { profile_id: id }),
                    None => {
                        self.retire_derived(id)?;
                    }
                }
            }
        }
        self.snapshot.browser.unregister_prepared_profile(id).map_err(|e| e.message)?;
        self.holders[id] = None;
        if here {
            // Spares still have its page. (They pass connections for any
            // other profile on to this template, which refuses a retired one.)
            self.snapshot.generation += 1;
            self.spares.clear();
        }
        Ok(true)
    }

    /// Forks a profile's template: the child continues as the template of
    /// `derive.id`, listening on its own socket, and starts booting that
    /// profile's page unless it has its base's. Whether this process is now
    /// that child.
    fn fork_template(&mut self, session: &mut ForkSession, derive: Derive) -> bool {
        let (conns, listener) = match bind_nonblocking(&conn_socket(&derive.socket))
            .and_then(|c| bind_nonblocking(&derive.socket).map(|l| (c, l)))
        {
            Ok(both) => both,
            Err(e) => {
                self.report_failure(derive.id, format!("its template could not listen: {e}"));
                return false;
            }
        };
        let (forker, lifeline) = match pipe() {
            Ok(ends) => ends,
            Err(e) => {
                self.report_failure(derive.id, format!("its template could not be forked: {e}"));
                return false;
            }
        };
        let (spare_taken_read, spare_taken_write) = match nonblocking_pipe() {
            Ok(ends) => ends,
            Err(e) => {
                self.report_failure(derive.id, format!("its template could not be forked: {e}"));
                return false;
            }
        };
        let (sigchld_read, sigchld_write) = match nonblocking_pipe() {
            Ok(ends) => ends,
            Err(e) => {
                self.report_failure(derive.id, format!("its template could not be forked: {e}"));
                return false;
            }
        };
        match session.fork_checked(&self.snapshot, "template") {
            Forked::Parent(pid) => {
                self.derived_pids.insert(derive.id, pid);
                self.lifelines.insert(derive.id, lifeline);
                false
            }
            Forked::Failed => {
                self.report_failure(derive.id, "its template could not be forked".into());
                false
            }
            Forked::Child => {
                SIGCHLD_WAKE_FD.store(sigchld_write.as_raw_fd(), std::sync::atomic::Ordering::Relaxed);
                self.sigchld_read = Some(sigchld_read);
                self.sigchld_write = Some(sigchld_write);
                self.listener = listener; // closes this child's copies of the parent's
                self.conns = conns;
                self.spare_taken_read = Some(spare_taken_read);
                self.spare_taken_write = Some(spare_taken_write);
                self.socket = derive.socket;
                self.is_root = false;
                self.own = Some(derive.id);
                self.holders.clear();
                self.derived_pids.clear();
                // Our copies of the pipes of the forker's other templates,
                // and of this one's write end: only the forker holds them.
                self.lifelines.clear();
                drop(lifeline);
                self.forker = Some(forker);
                self.terminating.clear();
                self.waiting.clear();
                self.forwards.clear();
                self.derives.clear();
                self.spares.clear(); // the parent's: closing our copies lets them see the parent go
                self.names.clear();
                self.pinned.clear();
                self.leases.clear(); // the root's ends: only the root watches them
                self.pending_derives.clear();
                self.fork_retry_at = None;
                self.reset_watch();
                let profiles = &mut self.snapshot.profiles;
                while profiles.len() <= derive.id {
                    profiles.push(ProfileState { set_up: true, ..ProfileState::new(&derive.profile) });
                }
                let state = ProfileState::new(&derive.profile);
                profiles[derive.id] = match derive.base {
                    Some(base) => ProfileState { set_up: false, derive_from: Some(base), ..state },
                    None => state,
                };
                let url = derive.profile.url.clone();
                self.snapshot.browser.set_prepared_profile(derive.id, derive.profile);
                if derive.base.is_none() && !self.snapshot.browser.boot_prepared_profile(derive.id) {
                    self.snapshot.fail(derive.id, format!("cannot boot a page at {url}"));
                }
                true
            }
        }
    }

    /// Forks a process for one connection. Returns in the parent with
    /// `None`; in the child, serves the connection and returns its exit code.
    fn fork_connection(
        &mut self,
        session: &mut ForkSession,
        config: &ServerConfig,
        buffered: Vec<u8>,
        fds: Vec<OwnedFd>,
        profile: Option<usize>,
    ) -> Option<i32> {
        match session.fork_checked(&self.snapshot, "conn") {
            Forked::Parent(_) | Forked::Failed => None, // the parent's copies of the fds close here
            Forked::Child => {
                self.leave_template();
                self.spare_taken_write = None;
                unsafe { libc::close(self.conns.as_raw_fd()) };
                crate::fork_stats::mark("taken");
                Some(self.serve_child(config, buffered, fds, "conn", profile))
            }
        }
    }

    /// Forks spares up to the wanted count. Returns in the parent with
    /// `None`; in a spare, once it has served its connection, its exit code.
    fn refill_spares(&mut self, session: &mut ForkSession, config: &ServerConfig) -> Option<i32> {
        if self.spares_generation != self.snapshot.generation {
            self.spares.clear(); // their pages are out of date: they exit
            self.spares_generation = self.snapshot.generation;
        }
        while self.spares.len() < spares_wanted() {
            let Ok((ours, theirs)) = UnixStream::pair() else { return None };
            match session.fork_spare(&self.snapshot, "spare") {
                Forked::Failed => return None,
                Forked::Parent(_) => self.spares.push_back(ours),
                Forked::Child => {
                    drop(ours);
                    self.leave_template();
                    return Some(self.wait_as_spare(config, theirs));
                }
            }
        }
        None
    }

    /// A spare takes the next connection from its template's connection
    /// socket itself, so that a test never waits on the template (which may
    /// be forking). Sleeps directly in `poll(2)` with zero CPU or COW faults
    /// until a connection arrives or `to_template` signals EOF (template
    /// dropped this spare or died).
    fn wait_as_spare(&mut self, config: &ServerConfig, to_template: UnixStream) -> i32 {
        let spare_taken_write = self.spare_taken_write.take();
        let watch_fds = [self.conns.as_raw_fd(), to_template.as_raw_fd()];
        loop {
            if readable(to_template.as_raw_fd()) {
                crate::fork_stats::child_done("spare-unused", None);
                return 0;
            }
            let mut stream = match self.conns.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    poll_readable(&watch_fds, -1);
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    poll_readable(&watch_fds, -1);
                    continue;
                }
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let Ok((Message::Connect { buffered, profile }, fds)) = recv_message(&mut stream) else { continue };
            if fds.len() != 2 {
                continue;
            }
            // This spare cannot serve the connection when it is out of date (the
            // template dropped it for a newer profile while it was accepting;
            // its pages miss that profile) or when the profile is a derived
            // snapshot that was not up when the server looked. The template
            // gets it instead, and queues it until that snapshot's template
            // listens if need be.
            let stale = readable(to_template.as_raw_fd());
            let unknown = profile.is_some_and(|id| !self.snapshot.browser.prepared_profile_active(id));
            // A failed profile is served here: acquiring its page fails with why.
            let failed = profile.is_some_and(|id| self.snapshot.browser.prepared_profile_failure(id).is_some());
            let elsewhere = profile.is_some_and(|id| self.holders.get(id).is_some_and(|h| h.is_some()));
            if stale || unknown || (elsewhere && !failed) {
                let raw = [fds[0].as_raw_fd(), fds[1].as_raw_fd()];
                if let Ok(mut s) = UnixStream::connect(&self.socket) {
                    let _ = send_connect(&mut s, &buffered, profile, &raw);
                }
                if stale {
                    crate::fork_stats::child_done("spare-unused", None);
                    return 0;
                }
                continue;
            }
            drop(to_template); // this spare is gone from the template's list
            if let Some(write) = spare_taken_write {
                notify_pipe(write.as_raw_fd()); // and it wakes to fork a replacement
            }
            unsafe { libc::close(self.conns.as_raw_fd()) };
            crate::fork_stats::mark("taken");
            return self.serve_child(config, buffered, fds, "spare", profile);
        }
    }

    /// In a forked child, right after the fork: lets go of everything that
    /// belongs to the template. Other connections' sockets and pipes, and the
    /// other spares, would stay open while this process holds them.
    fn leave_template(&mut self) {
        #[cfg(feature = "render")]
        crate::engine::set_fork_template(false);
        if let Some(cache) = pyro_js::bytecode_cache::default() {
            cache.set_write_mode(pyro_js::bytecode_cache::WriteMode::Background);
        }
        self.snapshot.browser.host_mut().thread.event_loop.watch_fd(None);
        SIGCHLD_WAKE_FD.store(-1, std::sync::atomic::Ordering::Relaxed);
        self.sigchld_read = None;
        self.sigchld_write = None;
        self.spare_taken_read = None;
        self.waiting.clear();
        self.forwards.clear();
        self.spares.clear();
        self.derives.clear();
        self.leases.clear();
        self.pending_derives.clear();
        self.terminating.clear();
        // Held by the template alone: its templates exit when it is gone.
        self.lifelines.clear();
        self.forker = None;
        // `holders` stays: a spare of the root passes on connections for derived snapshots.
        unsafe { libc::close(self.listener.as_raw_fd()) };
    }

    /// In a forked child (after `leave_template`): serves one connection with
    /// the snapshot; the exit code.
    fn serve_child(
        &mut self,
        config: &ServerConfig,
        buffered: Vec<u8>,
        mut fds: Vec<OwnedFd>,
        kind: &str,
        profile: Option<usize>,
    ) -> i32 {
        let finished = fds.pop().expect("two fds");
        let socket = std::net::TcpStream::from(fds.pop().expect("two fds"));
        let root = self.root.clone();
        // The child owns the template's protocol state from here; the
        // template's copy is never touched again in this process.
        let (mut browser, outbox, outbound) = unsafe {
            (
                std::ptr::read(&self.snapshot.browser),
                std::ptr::read(&self.snapshot.outbox),
                std::ptr::read(&self.snapshot.outbound),
            )
        };
        browser.set_fork_child(Box::new(RootRegistry { root, lease: RefCell::new(None) }));
        pyro_webapi::release_after_fork();
        if let Some(profile) = profile {
            browser.retain_prepared_snapshot(profile);
        }
        let after = if fast_exit() { crate::serve::AfterServe::Exit } else { crate::serve::AfterServe::TearDown };
        crate::serve::serve_browser(browser, outbox, outbound, socket, &buffered, config.clone(), after, None);
        crate::fork_stats::mark("dropped");
        crate::fork_stats::child_done(kind, profile);
        drop(finished);
        0
    }
}

enum Forked {
    Parent(libc::pid_t),
    Child,
    Failed,
}

/// Holds JavaScriptCore, `pyro-net`, signals, and the `fork_call` verdict
/// pipe suspended/prepared across a batch of forks in one loop turn.
struct ForkSession {
    call: Option<crate::fork_call::Batch>,
}

impl ForkSession {
    fn begin(snapshot: &Snapshot) -> Option<Self> {
        let engine = &snapshot.browser.host().thread.browser.engine;
        pyro_render::shutdown_for_fork();
        pyro_net::client::suspend_for_fork();
        if let Err(e) = engine.prepare_for_fork() {
            eprintln!("pyro: template: {e}");
            let _ = pyro_net::client::resume_after_fork();
            return None;
        }
        // JSC's VMTraps queue thread (it fires watchdog timers) is the one expected
        // survivor: JSPrepareForFork holds it where it has no lock (patch 0026),
        // and JSDidFork starts a new one in the child. On Linux `/proc/.../comm`
        // truncates thread names to 15 bytes ("JSC VMTraps Signal Sender" -> "s Signal Sender").
        let unexpected_threads = || -> Vec<String> {
            other_threads()
                .into_iter()
                .filter(|n| n != "JSC VMTraps Signal Sender" && n != "s Signal Sender")
                .collect()
        };
        let mut others = unexpected_threads();
        if !others.is_empty() {
            let deadline = Instant::now() + Duration::from_millis(50);
            while !others.is_empty() && Instant::now() < deadline {
                if others.iter().any(|n| n == "pyro-net-io") {
                    pyro_net::client::suspend_for_fork();
                }
                std::thread::sleep(Duration::from_millis(1));
                others = unexpected_threads();
            }
        }
        if !others.is_empty() {
            eprintln!("pyro: template: threads alive at fork: {others:?}");
        }
        // SAFETY: only this thread is alive (checked above, best effort), and
        // each process continues on it after JSC and the network are told.
        let call = unsafe { crate::fork_call::Batch::begin() };
        Some(ForkSession { call: Some(call) })
    }

    fn fork_checked(&mut self, snapshot: &Snapshot, kind: &str) -> Forked {
        self.fork_with(snapshot, kind, |call| unsafe { call.fork_checked() })
    }

    fn fork_spare(&mut self, snapshot: &Snapshot, kind: &str) -> Forked {
        self.fork_with(snapshot, kind, |call| unsafe { call.fork_spare() })
    }

    fn fork_pipelined(&mut self, snapshot: &Snapshot, kind: &str) -> (Forked, Option<RawFd>) {
        let mut read_fd = None;
        let forked = self.fork_with(snapshot, kind, |call| {
            let (pid, read) = unsafe { call.fork_pipelined() };
            read_fd = read;
            pid
        });
        (forked, read_fd)
    }

    fn finish_pipelined(&mut self, pid: libc::pid_t, read: Option<RawFd>) -> bool {
        let call = self.call.as_mut().expect("active fork session");
        unsafe { call.finish_pipelined(pid, read) }
    }

    fn fork_with(
        &mut self,
        snapshot: &Snapshot,
        kind: &str,
        f: impl FnOnce(&mut crate::fork_call::Batch) -> libc::pid_t,
    ) -> Forked {
        let call = self.call.as_mut().expect("active fork session");
        let stats = crate::fork_stats::init();
        let forking = stats.then(Instant::now);
        let pid = f(call);
        let fork_us = forking.map_or(0, |t| t.elapsed().as_micros() as u64);
        if pid == 0 {
            self.call.take();
            #[cfg(pyro_pgo_training)]
            crate::pgo_training::forked();
            if stats {
                crate::fork_stats::child_started();
            }
            // SAFETY: the network is stopped and this is the sole surviving thread.
            // Keep inherited handles, but isolate their pipe from sibling readers.
            if let Err(e) = unsafe { snapshot.browser.host().thread.event_loop.reset_after_fork() } {
                eprintln!("pyro: child wake pipe reset failed: {e}");
                exit_child(1);
            }
            let engine = &snapshot.browser.host().thread.browser.engine;
            engine.did_fork(true);
            if stats {
                crate::fork_stats::child_modules(engine.module_precompile_stats());
            }
            if let Err(e) = pyro_net::client::resume_after_fork() {
                eprintln!("pyro: network restart failed: {e}");
                exit_child(1);
            }
            return Forked::Child;
        }
        if pid > 0 {
            if stats {
                crate::fork_stats::forked(kind, pid, fork_us);
            }
            return Forked::Parent(pid);
        }
        eprintln!("pyro: template: fork failed: {}", std::io::Error::last_os_error());
        Forked::Failed
    }

    fn finish(mut self, snapshot: &Snapshot) {
        let Some(mut call) = self.call.take() else { return };
        // SAFETY: parent restores signals and closes the batch verdict pipe once.
        unsafe { call.finish_parent() };
        snapshot.browser.host().thread.browser.engine.did_fork(false);
        if let Err(e) = pyro_net::client::resume_after_fork() {
            eprintln!("pyro: network restart failed: {e}");
        }
    }
}

impl Drop for ForkSession {
    fn drop(&mut self) {
        if let Some(mut call) = self.call.take() {
            // SAFETY: only reachable in parent if `finish` was skipped.
            unsafe { call.finish_parent() };
        }
    }
}

impl Snapshot {
    /// Drops what the template's protocol state wrote: no client reads it.
    fn drain(&mut self) {
        while let Some(Outbound::Frame(_)) = self.outbound.try_recv() {}
    }

    /// Runs one CDP command on the template's protocol state and waits for
    /// its reply (`Pyro.run` replies once its steps are done).
    fn command(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value, String> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut message = serde_json::json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let mut sink: Vec<OutFrame> = Vec::new();
        self.browser.handle_text(&message.to_string(), &mut sink);
        let deadline = Instant::now() + SETUP_TIMEOUT;
        loop {
            self.browser.host_mut().flush();
            // Synchronous replies come through the sink, later ones through the outbox.
            let mut frames: Vec<Value> = sink.drain(..).filter_map(|f| frame_json(f.finish_text().as_ref())).collect();
            while let Some(item) = self.outbound.try_recv() {
                match item {
                    Outbound::Frame(f) => frames.extend(frame_json(f.as_ref())),
                    Outbound::Exceeded => return Err(format!("{method}: outbound budget exceeded")),
                }
            }
            if let Some(reply) = frames.into_iter().find(|v| v["id"] == serde_json::json!(id)) {
                return match reply.get("error") {
                    Some(e) => Err(e["message"].as_str().unwrap_or("failed").to_owned()),
                    None => Ok(reply["result"].clone()),
                };
            }
            if Instant::now() >= deadline {
                return Err(format!("{method} timed out"));
            }
            let outbound = &self.outbound;
            self.browser.host_mut().run_until_work(Some(deadline), || outbound.has_pending());
        }
    }

    /// Runs profile `id`'s setup steps on the waiting page of profile
    /// `page_of` (itself, or the base of a derived profile), then hands the
    /// page back to the pool, as profile `id`'s, so that forks get it in that
    /// state.
    fn set_up(&mut self, id: usize, page_of: usize) -> Result<(), String> {
        self.generation += 1;
        let steps = self.browser.prepared_profiles()[id].setup.clone();
        let page = self.command(
            None,
            "Pyro.acquirePreparedPage",
            serde_json::json!({ "profileId": page_of, "attach": true }),
        )?;
        let (Some(target), Some(session)) = (page["targetId"].as_str(), page["sessionId"].as_str()) else {
            return Err("acquirePreparedPage: no target".into());
        };
        let (target, session) = (target.to_owned(), session.to_owned());
        let run = self.command(Some(&session), "Pyro.run", serde_json::json!({ "steps": steps }));
        self.browser.return_to_prepared(&target).map_err(|e| e.message)?;
        if page_of != id {
            self.browser.relabel_prepared(page_of, id);
        }
        self.drain();
        run.map(|_| ())
    }

    /// Profile `id` failed here (its setup, or its page did not load): its
    /// page goes, half set up as it is, and acquiring one fails with `error`
    /// in every connection forked from now on.
    fn fail(&mut self, id: usize, error: String) {
        eprintln!("pyro: template: profile {id}: {error}");
        self.browser.fail_prepared_profile(id, error.clone());
        self.profiles[id].status = ProfileStatus::Failed { error };
        self.generation += 1;
    }
}

/// A setup's error as clients see it: `setup step 2 (click …): timed out
/// after 5000 ms: …` when a step failed (`Pyro.run`'s `step N (…): …`).
fn setup_error(error: &str) -> String {
    if error.starts_with("step ") {
        format!("setup {error}")
    } else {
        format!("setup: {error}")
    }
}

/// The JSON payload of an outgoing (unmasked) WebSocket text frame.
fn frame_json(frame: &[u8]) -> Option<Value> {
    if frame.len() < 2 || frame[0] & 0x0f != 1 {
        return None;
    }
    let start = match frame[1] & 0x7f {
        126 => 4,
        127 => 10,
        _ => 2,
    };
    serde_json::from_slice(frame.get(start..)?).ok()
}

/// The server closed our stdin (see [`Template`]).
fn server_gone() -> bool {
    let mut pfd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    if unsafe { libc::poll(&mut pfd, 1, 0) } <= 0 {
        return false;
    }
    let mut byte = 0u8;
    unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) == 0 }
}

/// A profile as the template boots it: one page, which every fork copies.
fn one_page(p: &PreparedProfile) -> PreparedProfile {
    PreparedProfile { pool: 1, refill_after_close: false, ..p.clone() }
}

fn page_is_quiet(work: &Option<pyro_browser::PageWork>, timeouts: usize, loaded_for: Duration) -> bool {
    work.as_ref().is_none_or(|w| w.quiet()) && timeouts == 0
        || work.as_ref().is_some_and(|w| w.tasks == 0 && w.requests == 0 && w.navigations == 0)
            && loaded_for >= QUIET_WAIT
        || loaded_for >= LOAD_WAIT
}

/// Earliest `QUIET_WAIT` / `LOAD_WAIT` transition deadline across booting pages.
fn boot_deadline(snapshot: &Snapshot) -> Option<Instant> {
    let mut earliest: Option<Instant> = None;
    for (id, page) in snapshot.browser.prepared_pages() {
        let host = snapshot.browser.host();
        let loaded = host.page_loaded(page);
        let work = host.page_work(page);
        let timeouts = host.page_timeouts_due(page, QUIET_WAIT);
        let state = &snapshot.profiles[id];
        let loaded_for = state.loaded_at.map_or(Duration::ZERO, |t| t.elapsed());
        let quiet = page_is_quiet(&work, timeouts, loaded_for);
        let waited = state.started.elapsed();
        if loaded && quiet || !loaded && waited >= LOAD_WAIT {
            continue;
        }
        let at = if !loaded {
            state.started + LOAD_WAIT
        } else if work.as_ref().is_some_and(|w| w.tasks == 0 && w.requests == 0 && w.navigations == 0) {
            state.loaded_at.map_or(state.started + LOAD_WAIT, |t| t + QUIET_WAIT)
        } else {
            state.loaded_at.map_or(state.started + LOAD_WAIT, |t| t + LOAD_WAIT)
        };
        earliest = Some(earliest.map_or(at, |e| e.min(at)));
    }
    earliest
}

fn earliest_derive_deadline(
    forwards: &VecDeque<Forward>,
    pending_derives: &VecDeque<(PathBuf, Derive, Instant)>,
) -> Option<Instant> {
    forwards
        .iter()
        .map(|(_, _, _, _, since)| *since + DERIVE_WAIT)
        .chain(pending_derives.iter().map(|(_, _, since)| *since + DERIVE_WAIT))
        .min()
}

fn earliest_terminating_deadline(terminating: &[(libc::pid_t, Instant, bool)]) -> Option<Instant> {
    if terminating.is_empty() {
        return None;
    }
    terminating
        .iter()
        .filter_map(|(_, deadline, killed)| (!*killed).then_some(*deadline))
        .min()
        .or_else(|| Some(Instant::now() + Duration::from_millis(20)))
}

struct BootWatch {
    page_id: pyro_browser::PageId,
    was_loaded: bool,
    was_host_loaded: bool,
    loaded_at: Option<Instant>,
    started: Instant,
}

fn browser_page_loaded(b: &pyro_browser::Browser, page: pyro_browser::PageId) -> bool {
    let Some(p) = b.page(page) else { return false };
    let arrived = p.main_frame.url != "about:blank" && p.main_frame.unreachable.is_none();
    p.main_frame.loaded && p.pending_loader().is_none() && arrived
}

fn collect_boot_watches(snapshot: &Snapshot) -> Vec<BootWatch> {
    let mut watches = Vec::new();
    for (id, page_key) in snapshot.browser.prepared_pages() {
        let host = snapshot.browser.host();
        let loaded = host.page_loaded(page_key);
        let work = host.page_work(page_key);
        let timeouts = host.page_timeouts_due(page_key, QUIET_WAIT);
        let state = &snapshot.profiles[id];
        let loaded_for = state.loaded_at.map_or(Duration::ZERO, |t| t.elapsed());
        let quiet = page_is_quiet(&work, timeouts, loaded_for);
        let waited = state.started.elapsed();
        if loaded && quiet || !loaded && waited >= LOAD_WAIT {
            continue;
        }
        let Some(page_id) = host.pages.get(&page_key).map(|s| s.id) else { continue };
        watches.push(BootWatch {
            page_id,
            was_loaded: browser_page_loaded(&host.thread.browser, page_id),
            was_host_loaded: loaded,
            loaded_at: state.loaded_at,
            started: state.started,
        });
    }
    watches
}

fn boot_transitioned(b: &pyro_browser::Browser, w: &BootWatch, now: Instant) -> bool {
    let now_loaded = browser_page_loaded(b, w.page_id);
    if !w.was_loaded {
        return now_loaded || now.saturating_duration_since(w.started) >= LOAD_WAIT;
    }
    if !now_loaded {
        return true;
    }
    if !w.was_host_loaded {
        return now.saturating_duration_since(w.started) >= LOAD_WAIT;
    }
    let work = b.page_work(w.page_id);
    let timeouts = b.page_timeouts_due(w.page_id, QUIET_WAIT);
    let loaded_for = w.loaded_at.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
    page_is_quiet(&work, timeouts, loaded_for)
}

/// Every page has loaded, gone quiet, run its setup and gone quiet again;
/// pages are settled first, so forks start from their live size. A page
/// that keeps timers due (polling) counts as quiet once it has been loaded
/// for [`QUIET_WAIT`] with no request, navigation or task pending, one that
/// never gets there after [`LOAD_WAIT`]. A connection that waits does not
/// cut this short: a fork must never start before its profile is set up
/// and its page has settled. A profile whose setup fails (or whose page
/// does not load in time to run it) fails: see [`Snapshot::fail`].
fn ready_to_fork(snapshot: &mut Snapshot) -> bool {
    loop {
        let mut ready = true;
        let mut ran_setup = false;
        for (id, page) in snapshot.browser.prepared_pages() {
            let host = snapshot.browser.host();
            let loaded = host.page_loaded(page);
            let work = host.page_work(page);
            let timeouts = host.page_timeouts_due(page, QUIET_WAIT);
            let state = &mut snapshot.profiles[id];
            if !loaded {
                state.loaded_at = None;
            } else if state.loaded_at.is_none() {
                state.loaded_at = Some(Instant::now());
            }
            let loaded_for = state.loaded_at.map_or(Duration::ZERO, |t| t.elapsed());
            // Quiet now, and no `setTimeout` due within QUIET_WAIT (an app that
            // lands, or redirects, from a timer); else, once loaded for
            // QUIET_WAIT, nothing in flight and nothing queued: a response whose
            // completion is posted but has not run is no request any more, only
            // a task, and its handler is often the landing redirect itself.
            let quiet = page_is_quiet(&work, timeouts, loaded_for);
            let waited = state.started.elapsed();
            if !(loaded && quiet || !loaded && waited >= LOAD_WAIT) {
                ready = false;
                continue;
            }
            // A derived profile waiting for this page, else this profile's own setup.
            let derived = snapshot.profiles.iter().position(|s| s.derive_from == Some(id) && !s.set_up);
            let pending = derived.or((!snapshot.profiles[id].set_up).then_some(id));
            if let Some(target) = pending {
                snapshot.profiles[target].set_up = true;
                snapshot.profiles[target].derive_from = None;
                let outcome = if loaded {
                    snapshot.set_up(target, id).map_err(|e| setup_error(&e))
                } else {
                    let url = &snapshot.browser.prepared_profiles()[id].url;
                    let why = match snapshot.browser.host().page_needs_navigation(page) {
                        true => "its navigation failed",
                        false => "it was still loading",
                    };
                    Err(format!("setup: the page did not load within {} s ({url}: {why})", LOAD_WAIT.as_secs()))
                };
                match outcome {
                    Ok(()) => {
                        // Whatever the steps started has to go quiet again.
                        snapshot.profiles[target].settled = false;
                        snapshot.profiles[target].started = Instant::now();
                        snapshot.profiles[target].loaded_at = None;
                        ran_setup = true;
                    }
                    Err(error) => snapshot.fail(target, error),
                }
                ready = false;
                continue;
            }
            if loaded && !snapshot.profiles[id].settled {
                snapshot.profiles[id].settled = true;
                snapshot.browser.host().thread.browser.engine.settle();
            }
            // Set up (or never loaded, and forked as it is): connections start from it.
            let state = &mut snapshot.profiles[id];
            if !state.status.is_final() {
                state.status = ProfileStatus::Ready;
            }
        }
        if !ran_setup {
            return ready;
        }
        snapshot.browser.host_mut().flush();
        snapshot.drain();
    }
}

static SIGCHLD_WAKE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn child_notification(_: libc::c_int) {
    let fd = SIGCHLD_WAKE_FD.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        let saved = crate::fork_call::get_errno();
        let byte = [1u8];
        // SAFETY: `libc::write` is async-signal-safe; `fd` is a non-blocking pipe write end and errno is restored.
        unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
        crate::fork_call::set_errno(saved);
    }
}

fn install_child_notifications() {
    // Keep exited children waitable, and interrupt idle polling so templates reap promptly.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = child_notification as *const () as usize;
        action.sa_flags = libc::SA_NOCLDSTOP;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut());
    }
}

fn retire_with(template: &Path, message: Message) -> Result<bool, String> {
    let mut stream = UnixStream::connect(template).map_err(|e| format!("template: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    send(&mut stream, &message, &[]).map_err(|e| e.to_string())?;
    let (reply, _): (Unregistered, _) = recv(&mut stream).map_err(|e| e.to_string())?;
    match reply.error {
        Some(error) => Err(error),
        None => Ok(reply.removed),
    }
}

/// Sends `derive` to the template holding its base, without waiting for a
/// reply (that template may be running a setup); false when that template is
/// not listening (yet).
fn deliver_derive(holder: &Path, base: usize, derive: &Derive) -> bool {
    let Ok(mut stream) = UnixStream::connect(holder) else { return false };
    let message = Message::Derive {
        base,
        id: derive.id,
        profile: derive.profile.clone(),
        socket: derive.socket.clone(),
    };
    send(&mut stream, &message, &[]).is_ok()
}

/// Sends `message` to a template without waiting for its reply; a template
/// that is gone has nothing left to do.
fn notify(template: &Path, message: &Message) {
    if let Ok(mut stream) = UnixStream::connect(template) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let _ = send(&mut stream, message, &[]);
    }
}

/// Whether a lease stream reads EOF: the process that opened it has exited.
fn lease_ended(stream: &UnixStream) -> bool {
    if !readable(stream.as_raw_fd()) {
        return false;
    }
    let mut bytes = [0u8; 16];
    match (&*stream).read(&mut bytes) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted),
    }
}

/// A forked connection's way to the root template's profile registry.
struct RootRegistry {
    root: PathBuf,
    /// Opened with the first named profile and kept until this process
    /// exits: the root holds this connection's profiles while it is open.
    lease: RefCell<Option<(u64, UnixStream)>>,
}

impl RootRegistry {
    fn request<R: for<'de> Deserialize<'de>>(&self, message: &Message) -> Result<R, String> {
        let mut stream = UnixStream::connect(&self.root).map_err(|e| format!("template: {e}"))?;
        send(&mut stream, message, &[]).map_err(|e| e.to_string())?;
        recv(&mut stream).map(|(reply, _)| reply).map_err(|e| e.to_string())
    }

    fn lease(&self) -> Result<u64, String> {
        if let Some((lease, _)) = &*self.lease.borrow() {
            return Ok(*lease);
        }
        let mut stream = UnixStream::connect(&self.root).map_err(|e| format!("template: {e}"))?;
        send(&mut stream, &Message::Lease, &[]).map_err(|e| e.to_string())?;
        let (Leased { lease }, _) = recv(&mut stream).map_err(|e| e.to_string())?;
        *self.lease.borrow_mut() = Some((lease, stream));
        Ok(lease)
    }
}

impl ForkProfiles for RootRegistry {
    fn register(&self, profile: &PreparedProfile, name: Option<&str>) -> Result<(usize, ProfileStatus), String> {
        let lease = name.map(|_| self.lease()).transpose()?;
        let message = Message::Register { profile: profile.clone(), name: name.map(str::to_owned), lease };
        let reply: Registered = self.request(&message)?;
        match (reply.profile_id, reply.error) {
            (Some(id), _) => Ok((id, reply.status.unwrap_or(ProfileStatus::Booting))),
            (None, e) => Err(e.unwrap_or_else(|| "registration failed".into())),
        }
    }

    fn adopt(&self, name: &str) -> Result<(usize, PreparedProfile, ProfileStatus), String> {
        let lease = self.lease()?;
        let reply: Adopted = self.request(&Message::Adopt { name: name.to_owned(), lease })?;
        match (reply.profile_id, reply.profile, reply.error) {
            (Some(id), Some(profile), _) => Ok((id, profile, reply.status.unwrap_or(ProfileStatus::Booting))),
            (_, _, e) => Err(e.unwrap_or_else(|| "adoption failed".into())),
        }
    }

    fn status(&self, id: usize) -> Result<ProfileStatus, String> {
        let reply: StatusReply = self.request(&Message::Status { profile_id: id })?;
        match (reply.status, reply.error) {
            (Some(status), _) => Ok(status),
            (None, e) => Err(e.unwrap_or_else(|| "no status".into())),
        }
    }

    fn release(&self, name: &str) -> Result<ProfileRelease, String> {
        let Some(lease) = self.lease.borrow().as_ref().map(|(lease, _)| *lease) else {
            return Ok(ProfileRelease::default()); // this connection never held a name
        };
        let reply: Released = self.request(&Message::Release { name: name.to_owned(), lease })?;
        match (reply.release, reply.error) {
            (Some(release), _) => Ok(release),
            (None, e) => Err(e.unwrap_or_else(|| "release failed".into())),
        }
    }

    fn unregister(&self, id: usize) -> Result<bool, String> {
        retire_with(&self.root, Message::Unregister { profile_id: id })
    }

    fn list(&self) -> Result<Vec<NamedProfile>, String> {
        let reply: Listed = self.request(&Message::Profiles)?;
        Ok(reply.profiles)
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
}

/// Names of this process's threads other than the calling one.
#[cfg(target_os = "linux")]
fn other_threads() -> Vec<String> {
    // SAFETY: gettid has no preconditions.
    let me = unsafe { libc::gettid() }.to_string();
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
    tasks
        .flatten()
        .filter(|t| t.file_name().to_str() != Some(me.as_str()))
        // A thread that exited while we listed is past its last code: harmless.
        .filter_map(|t| std::fs::read_to_string(t.path().join("comm")).ok())
        .map(|name| name.trim_end_matches('\n').to_owned())
        .collect()
}

/// Names of this process's threads other than the calling one.
#[cfg(target_os = "macos")]
fn other_threads() -> Vec<String> {
    let mut task_info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    // SAFETY: `task_info` is sized for `PROC_PIDTASKINFO` of the current process.
    let got = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            std::ptr::from_mut(&mut task_info).cast(),
            std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int,
        )
    };
    if got == std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int && task_info.pti_threadnum <= 1 {
        return Vec::new();
    }
    let mut names = Vec::new();
    unsafe {
        let mut list: libc::thread_act_array_t = std::ptr::null_mut();
        let mut count: libc::mach_msg_type_number_t = 0;
        #[allow(deprecated)]
        let task = libc::mach_task_self();
        if libc::task_threads(task, &mut list, &mut count) != 0 {
            return names;
        }
        let me = libc::pthread_mach_thread_np(libc::pthread_self());
        for i in 0..count as usize {
            let thread = *list.add(i);
            if thread != me {
                let p = libc::pthread_from_mach_thread_np(thread);
                let mut buf = [0 as libc::c_char; 64];
                if p != 0 {
                    libc::pthread_getname_np(p, buf.as_mut_ptr(), buf.len());
                }
                // A thread with no pthread left is past its last code: harmless.
                if p != 0 {
                    names.push(std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
                }
            }
            mach_port_deallocate(task, thread);
        }
        libc::vm_deallocate(
            task,
            list as libc::vm_address_t,
            count as usize * std::mem::size_of::<libc::thread_act_t>(),
        );
    }
    names
}

/// Whether `fd` has data (or EOF) to read right now.
fn readable(fd: RawFd) -> bool {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut pfd, 1, 0) > 0 }
}

fn bind_nonblocking(path: &Path) -> Result<UnixListener, String> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).map_err(|e| format!("{}: {e}", path.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

fn poll_readable(fds: &[RawFd], timeout_ms: i32) {
    let mut stack = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 16];
    let mut heap;
    let pfds = if fds.len() <= stack.len() {
        for (dst, &fd) in stack.iter_mut().zip(fds) {
            dst.fd = fd;
        }
        &mut stack[..fds.len()]
    } else {
        heap = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect::<Vec<_>>();
        heap.as_mut_slice()
    };
    unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&r, &w] {
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((r, w))
}

fn set_nonblocking(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` is an open file descriptor; flags are plain ints.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn nonblocking_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (r, w) = pipe()?;
    set_nonblocking(r.as_raw_fd())?;
    set_nonblocking(w.as_raw_fd())?;
    #[cfg(target_os = "macos")]
    // SAFETY: `w` is a valid pipe descriptor; F_SETNOSIGPIPE takes an int flag.
    if unsafe { libc::fcntl(w.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((r, w))
}

fn read_fd(fd: RawFd, buf: &mut [u8]) -> std::io::Result<usize> {
    // SAFETY: `fd` is an open descriptor and `buf` is a valid mutable byte slice.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn notify_pipe(fd: RawFd) {
    loop {
        // SAFETY: one byte from a valid buffer to an open pipe descriptor.
        if unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) } == 1 {
            return;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}

fn drain_pipe(fd: RawFd) {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: `fd` is a non-blocking pipe descriptor and `buf` is valid.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            continue;
        }
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return;
    }
}

// ---- Framing: a u32 length, JSON or binary Connect, and fds attached to the first byte -----

const CONNECT_BINARY_TAG: u8 = 0x01;

#[repr(C, align(8))]
struct CmsgBuf([u8; 64]);

fn retry_interrupted<T>(mut operation: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match operation() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn send_parts(stream: &mut UnixStream, part0: &[u8], part1: &[u8], fds: &[RawFd]) -> std::io::Result<()> {
    assert!(fds.len() <= MAX_FDS);
    let mut iov = [
        libc::iovec { iov_base: part0.as_ptr() as *mut libc::c_void, iov_len: part0.len() },
        libc::iovec { iov_base: part1.as_ptr() as *mut libc::c_void, iov_len: part1.len() },
    ];
    let iovlen = if part1.is_empty() { 1 } else { 2 };
    let mut control = CmsgBuf([0u8; 64]);
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) } as usize;
    assert!(std::mem::size_of::<CmsgBuf>() >= space);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = iovlen as _;
    if !fds.is_empty() {
        let len = std::mem::size_of_val(fds) as u32;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(len) } as _;
        // SAFETY: `control` is 8-byte aligned and sized >= CMSG_SPACE(MAX_FDS * sizeof(RawFd)).
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(len) as _;
            std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(cmsg).cast::<RawFd>(), fds.len());
        }
    }
    let n = retry_interrupted(|| {
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    })?;
    if n < part0.len() {
        stream.write_all(&part0[n..])?;
        if !part1.is_empty() {
            stream.write_all(part1)?;
        }
    } else {
        let rem = n - part0.len();
        if rem < part1.len() {
            stream.write_all(&part1[rem..])?;
        }
    }
    Ok(())
}

fn send(stream: &mut UnixStream, message: &impl Serialize, fds: &[RawFd]) -> std::io::Result<()> {
    let body = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    let len = u32::try_from(body.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "message too large"))?;
    send_parts(stream, &len.to_le_bytes(), &body, fds)
}

fn send_connect(
    stream: &mut UnixStream,
    buffered: &[u8],
    profile: Option<usize>,
    fds: &[RawFd],
) -> std::io::Result<()> {
    let mut header = [0u8; 14];
    let header_len = match profile {
        None => {
            header[4] = CONNECT_BINARY_TAG;
            header[5] = 0;
            6
        }
        Some(id) => {
            header[4] = CONNECT_BINARY_TAG;
            header[5] = 1;
            header[6..14].copy_from_slice(&(id as u64).to_le_bytes());
            14
        }
    };
    let payload_len = (header_len - 4) + buffered.len();
    let len = u32::try_from(payload_len)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "connect frame too large"))?;
    header[..4].copy_from_slice(&len.to_le_bytes());
    send_parts(stream, &header[..header_len], buffered, fds)
}

fn decode_message(payload: &[u8]) -> std::io::Result<Message> {
    if payload.first() == Some(&CONNECT_BINARY_TAG) {
        let Some(&has_profile) = payload.get(1) else {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated binary connect"));
        };
        let (profile, offset) = match has_profile {
            0 => (None, 2),
            1 => {
                let Some(bytes) = payload.get(2..10) else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "truncated binary connect profile",
                    ));
                };
                let id = u64::from_le_bytes(bytes.try_into().expect("8 bytes"));
                let id = usize::try_from(id)
                    .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "profile id overflow"))?;
                (Some(id), 10)
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid binary connect profile flag",
                ));
            }
        };
        return Ok(Message::Connect { buffered: payload[offset..].to_vec(), profile });
    }
    serde_json::from_slice(payload).map_err(std::io::Error::other)
}

fn recv_frame<T>(
    stream: &mut UnixStream,
    parse: impl FnOnce(&[u8]) -> std::io::Result<T>,
) -> std::io::Result<(T, Vec<OwnedFd>)> {
    const STACK_BUF: usize = 4096;
    let mut stack = [0u8; STACK_BUF];
    let mut iov = libc::iovec { iov_base: stack.as_mut_ptr().cast(), iov_len: stack.len() };
    let mut control = CmsgBuf([0u8; 64]);
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) } as usize;
    assert!(std::mem::size_of::<CmsgBuf>() >= space);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr().cast();
    msg.msg_controllen = control.0.len() as _;
    let n = retry_interrupted(|| {
        msg.msg_controllen = control.0.len() as _;
        msg.msg_flags = 0;
        let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, 0) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else if n == 0 {
            Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "no message"))
        } else {
            Ok(n as usize)
        }
    })?;
    let mut fds = Vec::new();
    // SAFETY: walks the control headers recvmsg filled in.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
                let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                for i in 0..count {
                    let fd = OwnedFd::from_raw_fd(*data.add(i));
                    libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                    fds.push(fd);
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    let mut have = n;
    while have < 4 {
        let k = retry_interrupted(|| stream.read(&mut stack[have..]))?;
        if k == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        have += k;
    }
    let len = u32::from_le_bytes(stack[..4].try_into().expect("4 bytes")) as usize;
    let total = 4usize
        .checked_add(len)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "message too large"))?;
    let message = if total <= STACK_BUF {
        while have < total {
            let k = retry_interrupted(|| stream.read(&mut stack[have..total]))?;
            if k == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            have += k;
        }
        parse(&stack[4..total])?
    } else {
        let mut body = vec![0u8; len];
        let copied = have - 4;
        body[..copied].copy_from_slice(&stack[4..have]);
        let mut offset = copied;
        while offset < len {
            let k = retry_interrupted(|| stream.read(&mut body[offset..]))?;
            if k == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            offset += k;
        }
        parse(&body)?
    };
    Ok((message, fds))
}

fn recv<T: for<'de> Deserialize<'de>>(stream: &mut UnixStream) -> std::io::Result<(T, Vec<OwnedFd>)> {
    recv_frame(stream, |body| serde_json::from_slice(body).map_err(std::io::Error::other))
}

fn recv_message(stream: &mut UnixStream) -> std::io::Result<(Message, Vec<OwnedFd>)> {
    recv_frame(stream, decode_message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held while a test spawns a process, and while one relies on a socket
    /// it closed being gone: macOS cannot create a socket close-on-exec
    /// atomically, so a child spawned meanwhile may inherit (and keep) it.
    static SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn interrupted_framed_reads_preserve_message_and_descriptors() {
        const CHILD: &str = "PYRO_FORK_INTERRUPTED_RECV_TEST";
        if std::env::var_os(CHILD).is_none() {
            let _spawn = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "fork::tests::interrupted_framed_reads_preserve_message_and_descriptors",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        install_child_notifications();
        for fragmented in [false, true] {
            let (mut reader, mut writer) = UnixStream::pair().unwrap();
            reader.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let target = unsafe { libc::pthread_self() } as usize;
            let (read_fd, _write_fd) = pipe().unwrap();
            let sender = std::thread::spawn(move || {
                let body = serde_json::to_vec(&Message::Lease).unwrap();
                let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
                bytes.extend_from_slice(&body);
                if fragmented {
                    writer.write_all(&bytes[..2]).unwrap();
                }
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(5));
                    assert_eq!(unsafe { libc::pthread_kill(target as libc::pthread_t, libc::SIGCHLD) }, 0);
                }
                if fragmented {
                    writer.write_all(&bytes[2..]).unwrap();
                } else {
                    send(&mut writer, &Message::Lease, &[read_fd.as_raw_fd()]).unwrap();
                }
            });
            let result: std::io::Result<(Message, Vec<OwnedFd>)> = recv_message(&mut reader);
            sender.join().unwrap();
            let (message, descriptors) = result.expect("SIGCHLD must not truncate a framed message");
            assert!(matches!(message, Message::Lease));
            assert_eq!(descriptors.len(), usize::from(!fragmented));
            for fd in descriptors {
                assert_ne!(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
            }
        }
    }

    #[test]
    fn socket_file_names_carry_their_server_pid() {
        assert_eq!(socket_server("pyro-123.sock"), Some(123));
        assert_eq!(socket_server("pyro-123.sock.conn"), Some(123));
        assert_eq!(socket_server("pyro-123.sock.7"), Some(123));
        assert_eq!(socket_server("pyro-123.sock.7.conn"), Some(123));
        assert_eq!(socket_server("pyro-123.socket"), None);
        assert_eq!(socket_server("pyro-abc.sock"), None);
        assert_eq!(socket_server("other-123.sock"), None);
    }

    #[test]
    fn stale_sockets_of_dead_servers_are_removed() {
        // A pid no process has (spawning one here would let it inherit other
        // tests' sockets, which macOS cannot create close-on-exec atomically).
        let dead = (2..99_999u32)
            .rev()
            .find(|&pid| {
                let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
                !alive && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            })
            .unwrap();
        let dir = std::env::temp_dir();
        let stale = dir.join(format!("pyro-{dead}.sock.7.conn"));
        let live = dir.join(format!("pyro-{}.sock.99", std::process::id()));
        let not_a_socket = dir.join(format!("pyro-{dead}.sock.8"));
        drop(UnixListener::bind(&stale).unwrap()); // the file stays
        drop(UnixListener::bind(&live).unwrap());
        std::fs::write(&not_a_socket, b"").unwrap();
        remove_stale_sockets();
        assert!(!stale.exists());
        assert!(live.exists(), "a live server's socket is kept");
        assert!(not_a_socket.exists(), "only sockets are removed");
        remove_socket_files(std::process::id());
        assert!(!live.exists());
        std::fs::remove_file(not_a_socket).unwrap();
    }

    struct SocketFiles(PathBuf);

    impl Drop for SocketFiles {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn connection_fixture() -> (SocketFiles, PathBuf, UnixListener, std::net::TcpStream) {
        // Tests run in parallel, and the clock can read the same for two of them.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let suffix = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/pyro-fork-{}-{suffix}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let template = dir.join("root");
        let root = UnixListener::bind(conn_socket(&template)).unwrap();
        root.set_nonblocking(true).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        drop(peer);
        (SocketFiles(dir), template, root, socket)
    }

    #[test]
    fn refused_derived_socket_forwards_connection_to_root() {
        let _spawn = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let (_files, template, root, socket) = connection_fixture();
        let derived = conn_socket(&PathBuf::from(format!("{}.7", template.display())));
        drop(UnixListener::bind(&derived).unwrap());
        assert!(derived.exists());
        assert_eq!(UnixStream::connect(&derived).unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
        let completion =
            connect(&template, socket, vec![1, 2, 3], Some(7)).expect("root accepts while derived is not listening");
        let (mut stream, _) = root.accept().unwrap();
        let (message, fds): (Message, _) = recv_message(&mut stream).unwrap();
        match message {
            Message::Connect { buffered, profile } => {
                assert_eq!(buffered, [1, 2, 3]);
                assert_eq!(profile, Some(7));
            }
            _ => panic!("expected forwarded connection"),
        }
        assert_eq!(fds.len(), 2);
        drop(fds);
        completion.blocking_recv().unwrap();
    }

    #[test]
    fn listening_derived_socket_receives_connection_directly() {
        let (_files, template, root, socket) = connection_fixture();
        let derived = UnixListener::bind(conn_socket(&PathBuf::from(format!("{}.7", template.display())))).unwrap();
        derived.set_nonblocking(true).unwrap();
        let completion = connect(&template, socket, Vec::new(), Some(7)).unwrap();
        let (mut stream, _) = derived.accept().unwrap();
        let (message, fds): (Message, _) = recv_message(&mut stream).unwrap();
        assert!(matches!(message, Message::Connect { profile: Some(7), .. }));
        assert_eq!(root.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        drop(fds);
        completion.blocking_recv().unwrap();
    }

    #[test]
    fn connect_uses_async_fd_under_tokio_runtime() {
        let (_files, template, root, socket) = connection_fixture();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let mut completion = connect(&template, socket, b"hello".to_vec(), None).unwrap();
            let (mut stream, _) = root.accept().unwrap();
            let (message, fds) = recv_message(&mut stream).unwrap();
            assert!(matches!(message, Message::Connect { ref buffered, profile: None } if buffered == b"hello"));
            assert_eq!(fds.len(), 2);
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(matches!(completion.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
            drop(fds);
            tokio::time::timeout(Duration::from_secs(2), completion)
                .await
                .expect("completion did not resolve on EOF")
                .unwrap();
        });
    }

    #[test]
    fn binary_and_oversized_connect_frames_round_trip() {
        for (profile, len) in [(None, 0), (Some(42), 17), (None, 5000), (Some(99), 8192)] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let (mut reader, mut writer) = UnixStream::pair().unwrap();
            let (read_fd, _write_fd) = pipe().unwrap();
            let expected = payload.clone();
            let t = std::thread::spawn(move || {
                send_connect(&mut writer, &expected, profile, &[read_fd.as_raw_fd()]).unwrap();
            });
            let (message, fds) = recv_message(&mut reader).unwrap();
            t.join().unwrap();
            assert_eq!(fds.len(), 1);
            match message {
                Message::Connect { buffered, profile: got_profile } => {
                    assert_eq!(got_profile, profile);
                    assert_eq!(buffered, payload);
                }
                _ => panic!("expected Connect"),
            }
        }
        // JSON Connect frames still decode cleanly.
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        send(&mut writer, &Message::Connect { buffered: vec![7, 8, 9], profile: Some(3) }, &[]).unwrap();
        let (message, _) = recv_message(&mut reader).unwrap();
        assert!(matches!(message, Message::Connect { ref buffered, profile: Some(3) } if buffered == &[7, 8, 9]));
    }

    #[test]
    fn readiness_pipe_wakes_immediately_when_signaled() {
        use std::os::unix::process::ExitStatusExt;
        let (_stdin_r, stdin_w) = pipe().unwrap();
        let (ready_r, ready_w) = pipe().unwrap();
        let template = Template {
            pid: -1,
            _stdin: stdin_w,
            ready_r: std::sync::Mutex::new(Some(ready_r)),
            exited: std::sync::Mutex::new(Some(std::process::ExitStatus::from_raw(0))),
            socket: PathBuf::from("/tmp/pyro-ready-unit-test.sock"),
            ready: std::sync::OnceLock::new(),
        };
        signal_ready(ready_w);
        template.wait_ready().unwrap();
        // Subsequent calls return the cached result immediately.
        template.wait_ready().unwrap();
        // Skip Drop so `remove_socket_files(current_pid)` cannot race with parallel socket tests.
        std::mem::forget(template);
    }

    #[test]
    fn deadline_helpers_pick_earliest_transition() {
        let now = Instant::now();
        assert!(earliest_terminating_deadline(&[]).is_none());
        let d1 = now + Duration::from_millis(400);
        let d2 = now + Duration::from_millis(100);
        assert_eq!(earliest_terminating_deadline(&[(1, d1, false), (2, d2, false)]), Some(d2));
        assert!(earliest_terminating_deadline(&[(1, d1, true)]).is_some());

        let mut forwards = VecDeque::new();
        let mut pending = VecDeque::new();
        assert!(earliest_derive_deadline(&forwards, &pending).is_none());
        let t1 = now - Duration::from_secs(10);
        let t2 = now - Duration::from_secs(20);
        forwards.push_back((PathBuf::from("a"), Vec::new(), None, Vec::new(), t1));
        pending.push_back((
            PathBuf::from("b"),
            Derive { base: Some(0), id: 1, profile: one_page(&PreparedProfile {
                url: "http://a.test/".into(),
                init_scripts: Vec::new(),
                cookies: Vec::new(),
                viewport: None,
                pool: 1,
                refill_after_close: false,
                setup: Vec::new(),
                base: Some(0),
                user_agent: None,
                proxy_server: None,
                proxy_bypass_list: None,
                locale: None,
                timezone_id: None,
            }), socket: PathBuf::from("c") },
            t2,
        ));
        assert_eq!(earliest_derive_deadline(&forwards, &pending), Some(t2 + DERIVE_WAIT));

        assert!(page_is_quiet(&None, 0, Duration::ZERO));
        assert!(!page_is_quiet(&None, 1, Duration::ZERO));
        assert!(page_is_quiet(&Some(pyro_browser::PageWork::default()), 1, QUIET_WAIT));
    }
}
