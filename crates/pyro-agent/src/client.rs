//! CLI client: session socket discovery, lockfile-guarded daemon auto-spawn,
//! NDJSON request/response over Unix domain socket, and output rendering.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::protocol::{
    CommandRequest, CommandResponse, ExplicitInitOptions, SecurityConfig, SessionInitConfig,
    SessionMeta, PROTOCOL_VERSION,
};
use crate::security::fence_untrusted;

/// Directory holding `<name>.sock`, `<name>.lock`, and `<name>.meta.json`.
pub fn session_dir() -> Result<PathBuf, String> {
    if let Ok(dir) = std::env::var("PYRO_SESSION_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Ok(PathBuf::from(home).join(".pyro").join("sessions"))
}

pub fn validate_session_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "invalid session name '{name}': use 1-64 ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

pub fn socket_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.sock"))
}

pub fn lock_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.lock"))
}

pub fn meta_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.meta.json"))
}

/// Output formatting options for the CLI client.
#[derive(Debug, Clone, Default)]
pub struct OutputOptions {
    pub json: bool,
    pub fence: bool,
}

pub(crate) fn write_stdout_line(line: impl std::fmt::Display) {
    let res = writeln!(std::io::stdout().lock(), "{line}");
    if let Err(e) = res {
        let code = if e.kind() == std::io::ErrorKind::BrokenPipe {
            0
        } else {
            let _ = writeln!(std::io::stderr(), "pyro: stdout: {e}");
            1
        };
        #[cfg(unix)]
        // SAFETY: `_exit` terminates the process immediately without running
        // destructors or atexit handlers.
        unsafe {
            libc::_exit(code);
        }
        #[cfg(not(unix))]
        std::process::exit(code);
    }
}

/// Send a command to the session daemon (auto-spawning it if needed) and print output.
pub fn run_command(
    init: &SessionInitConfig,
    explicit_security: Option<SecurityConfig>,
    explicit_init: Option<ExplicitInitOptions>,
    cmd: &str,
    args: Value,
    out_opts: &OutputOptions,
) -> ExitCode {
    if let Err(e) = validate_session_name(&init.session) {
        return print_client_error(&e, out_opts, 2);
    }

    // `close` should not auto-spawn a daemon if none is running.
    if cmd == "close" {
        return match close_one(&init.session) {
            Ok(msg) => {
                if out_opts.json {
                    write_stdout_line(json!({ "ok": true, "session": init.session, "text": msg }));
                } else {
                    write_stdout_line(&msg);
                }
                ExitCode::SUCCESS
            }
            Err(e) => print_client_error(&e, out_opts, 1),
        };
    }

    let stream = match connect_or_spawn(init) {
        Ok(s) => s,
        Err(e) => return print_client_error(&e, out_opts, 1),
    };

    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    let req = CommandRequest {
        v: PROTOCOL_VERSION,
        id: 1,
        cmd: cmd.to_string(),
        args,
        explicit_security,
        explicit_init,
        cwd,
        want_data: out_opts.json,
    };

    if out_opts.json {
        return match send_request_raw(stream, &req) {
            Ok(line) => {
                #[derive(Deserialize)]
                struct ExitOnly {
                    #[serde(default, rename = "exitCode")]
                    exit_code: u8,
                }
                let trimmed = line.trim();
                let code = serde_json::from_str::<ExitOnly>(trimmed)
                    .map(|e| e.exit_code)
                    .unwrap_or(1);
                println!("{trimmed}");
                ExitCode::from(code)
            }
            Err(e) => print_client_error(&e, out_opts, 1),
        };
    }

    match send_request(stream, &req) {
        Ok(resp) => render_response(&resp, out_opts),
        Err(e) => print_client_error(&e, out_opts, 1),
    }
}

/// List all active session daemons (`pyro sessions`).
pub fn list_sessions(out_opts: &OutputOptions) -> ExitCode {
    let dir = match session_dir() {
        Ok(d) => d,
        Err(e) => return print_client_error(&e, out_opts, 1),
    };
    let mut active: Vec<SessionMeta> = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(name) = fname.strip_suffix(".sock") else {
                continue;
            };
            if UnixStream::connect(&path).is_ok() {
                let meta = fs::read_to_string(meta_path(&dir, name))
                    .ok()
                    .and_then(|s| serde_json::from_str::<SessionMeta>(&s).ok())
                    .unwrap_or(SessionMeta {
                        pid: 0,
                        session: name.to_string(),
                        started_at_unix: 0,
                        ws: None,
                        profile: None,
                        url: String::new(),
                    });
                active.push(meta);
            } else {
                // Clean up stale socket + meta.
                let _ = fs::remove_file(&path);
                let _ = fs::remove_file(meta_path(&dir, name));
            }
        }
    }
    active.sort_by(|a, b| a.session.cmp(&b.session));

    if out_opts.json {
        write_stdout_line(json!({ "ok": true, "sessions": active }));
        return ExitCode::SUCCESS;
    }
    if active.is_empty() {
        write_stdout_line("(no active sessions)");
    } else {
        for s in active {
            let prof = s
                .profile
                .as_deref()
                .map(|p| format!(" [profile={p}]"))
                .unwrap_or_default();
            write_stdout_line(format_args!(
                "{} (pid {}){} — {}",
                s.session, s.pid, prof, s.url
            ));
        }
    }
    ExitCode::SUCCESS
}

/// Close all active session daemons (`pyro close --all`).
pub fn close_all(out_opts: &OutputOptions) -> ExitCode {
    let dir = match session_dir() {
        Ok(d) => d,
        Err(e) => return print_client_error(&e, out_opts, 1),
    };
    let mut closed = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| s.strip_suffix(".sock"))
            {
                if close_one(name).is_ok() {
                    closed.push(name.to_string());
                }
            }
        }
    }
    if out_opts.json {
        write_stdout_line(json!({ "ok": true, "closed": closed }));
    } else if closed.is_empty() {
        write_stdout_line("No active sessions to close.");
    } else {
        write_stdout_line(format_args!(
            "Closed {} session(s): {}",
            closed.len(),
            closed.join(", ")
        ));
    }
    ExitCode::SUCCESS
}

fn close_one(session_name: &str) -> Result<String, String> {
    let dir = session_dir()?;
    let sock = socket_path(&dir, session_name);
    if !sock.exists() {
        return Ok(format!("Session '{session_name}' is not running."));
    }
    match UnixStream::connect(&sock) {
        Ok(stream) => {
            let req = CommandRequest {
                v: PROTOCOL_VERSION,
                id: 1,
                cmd: "close".into(),
                args: Value::Null,
                explicit_security: None,
                explicit_init: None,
                cwd: None,
                want_data: false,
            };
            let _ = send_request(stream, &req);
            // Wait briefly for the socket to disappear.
            let deadline = Instant::now() + Duration::from_secs(2);
            while sock.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(format!("Closed session '{session_name}'"))
        }
        Err(_) => {
            let _ = fs::remove_file(&sock);
            let _ = fs::remove_file(meta_path(&dir, session_name));
            Ok(format!("Cleaned up stale session '{session_name}'"))
        }
    }
}

fn connect_or_spawn(init: &SessionInitConfig) -> Result<UnixStream, String> {
    let dir = session_dir()?;
    let sock = socket_path(&dir, &init.session);
    // Fast path: connect directly when the daemon is already running, skipping stat/mkdir/chmod.
    if let Ok(stream) = UnixStream::connect(&sock) {
        return Ok(stream);
    }

    fs::create_dir_all(&dir).map_err(|e| format!("create session dir: {e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));

    // Acquire flock so concurrent CLI invocations don't race to spawn the daemon.
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .open(lock_path(&dir, &init.session))
        .map_err(|e| format!("open session lock: {e}"))?;
    unsafe {
        libc::flock(lock.as_raw_fd(), libc::LOCK_EX);
    }

    // Re-check after acquiring the lock.
    if let Ok(stream) = UnixStream::connect(&sock) {
        unsafe {
            libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
        }
        return Ok(stream);
    }

    if sock.exists() {
        let _ = fs::remove_file(&sock);
    }

    let exe = std::env::current_exe().map_err(|e| format!("locate pyro binary: {e}"))?;
    let init_json =
        serde_json::to_string(init).map_err(|e| format!("serialize daemon init: {e}"))?;

    let mut cmd = Command::new(exe);
    cmd.arg("__daemon")
        .arg("--init-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    // Detach daemon into its own session so it survives shell exit / SIGHUP.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn pyro daemon: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(init_json.as_bytes());
        let _ = stdin.flush();
    }
    let mut child_stderr = child.stderr.take();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut delay_ms = 1u64;
    let result = loop {
        if let Ok(stream) = UnixStream::connect(&sock) {
            break Ok(stream);
        }
        if let Ok(Some(status)) = child.try_wait() {
            let mut err_msg = String::new();
            if let Some(mut stderr) = child_stderr.take() {
                let _ = std::io::Read::read_to_string(&mut stderr, &mut err_msg);
            }
            let err_msg = err_msg.trim();
            if err_msg.is_empty() {
                break Err(format!("pyro daemon exited early with status {status}"));
            } else {
                break Err(format!("pyro daemon exited early with status {status}: {err_msg}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break Err("timed out waiting for pyro daemon to start".into());
        }
        std::thread::sleep(Duration::from_millis(delay_ms));
        delay_ms = (delay_ms * 2).min(15);
    };

    unsafe {
        libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
    }
    result
}

fn send_request_raw(mut stream: UnixStream, req: &CommandRequest) -> Result<String, String> {
    let mut raw = serde_json::to_vec(req).map_err(|e| format!("serialize request: {e}"))?;
    raw.push(b'\n');
    stream
        .write_all(&raw)
        .and_then(|_| stream.flush())
        .map_err(|e| format!("write to daemon: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("read from daemon: {e}"))?;
    if n == 0 {
        return Err("daemon closed connection without replying".into());
    }
    Ok(line)
}

fn send_request(stream: UnixStream, req: &CommandRequest) -> Result<CommandResponse, String> {
    let line = send_request_raw(stream, req)?;
    serde_json::from_str::<CommandResponse>(line.trim())
        .map_err(|e| format!("invalid response from daemon: {e}"))
}

fn render_response(resp: &CommandResponse, out_opts: &OutputOptions) -> ExitCode {
    for w in &resp.warnings {
        eprintln!("pyro: warning: {w}");
    }

    if out_opts.json {
        write_stdout_line(serde_json::to_string(resp).unwrap_or_else(|_| "{}".into()));
        return ExitCode::from(resp.exit_code);
    }

    if !resp.ok {
        let msg = resp.error.as_deref().unwrap_or("command failed");
        eprintln!("pyro: {msg}");
        return ExitCode::from(resp.exit_code);
    }

    if !resp.text.is_empty() {
        if (out_opts.fence || resp.fence) && resp.untrusted {
            write_stdout_line(fence_untrusted(&resp.text));
        } else {
            write_stdout_line(&resp.text);
        }
    }
    if let Some(ref modal) = resp.modal {
        write_stdout_line(format_args!("[modal] {modal}"));
    }
    for ev in &resp.events {
        write_stdout_line(format_args!("[event] {ev}"));
    }
    for err in &resp.errors {
        write_stdout_line(format_args!("[console error] {err}"));
    }
    ExitCode::from(resp.exit_code)
}

fn print_client_error(msg: &str, out_opts: &OutputOptions, code: u8) -> ExitCode {
    if out_opts.json {
        write_stdout_line(json!({ "ok": false, "exitCode": code, "error": msg }));
    } else {
        eprintln!("pyro: {msg}");
    }
    ExitCode::from(code)
}
