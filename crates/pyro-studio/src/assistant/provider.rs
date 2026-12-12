//! Providers: the user's own installed agent CLI, on their own account. Studio holds no API
//! key and never signs anyone in; it finds the program, asks it if it is signed in, runs it in
//! a workspace's folder and turns its output into `ThreadEvent`s.
//!
//! A [`Provider`] knows how to detect its CLI, how to build the command for one turn, and how
//! to read one line of the CLI's JSON stream. [`run`] does the process part (spawn, stream,
//! stop) for any provider.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::thread::{PermissionMode, ProviderKind, ThreadEvent};

/// What detection found out about one provider.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ProviderStatus {
    pub kind: ProviderKind,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    /// None when it could not be told.
    pub signed_in: Option<bool>,
    /// A sentence for the settings screen: "Claude Code 2.1 is installed and signed in", "Codex
    /// is not installed", ...
    pub detail: String,
}

/// Everything one turn needs.
#[derive(Clone, Debug)]
pub struct RunSpec {
    /// The workspace's folder.
    pub cwd: PathBuf,
    pub prompt: String,
    /// The provider's session id from an earlier turn: continue that conversation.
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub permission: PermissionMode,
    /// A JSON file in the MCP config shape (`{"mcpServers": {"studio": {...}}}`).
    pub mcp_config: Option<PathBuf>,
    /// The studio server's own command line, for providers that take MCP servers as flags.
    pub mcp_command: Option<(String, Vec<String>)>,
    /// Only the studio MCP server: leave the user's own MCP servers out of this run.
    pub strict_mcp: bool,
    pub system_prompt: String,
}

/// The state of a line parser across one run.
#[derive(Default)]
pub struct ParseState {
    pub streamed_messages: std::collections::HashSet<String>,
    pub cwd: PathBuf,
}

pub trait Provider: Send + Sync {
    fn kind(&self) -> ProviderKind;
    /// The program (resolved), or None when it is not installed.
    fn program(&self) -> Option<PathBuf>;
    fn detect(&self) -> ProviderStatus;
    /// The command for one turn (the working folder and process group are set by [`run`]).
    fn command(&self, program: &Path, spec: &RunSpec) -> Command;
    /// What to write to the program's stdin before closing it.
    fn stdin(&self, spec: &RunSpec) -> Option<String> {
        Some(spec.prompt.clone())
    }
    /// One line of stdout, as events.
    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<ThreadEvent>;
}

/// Directories where a CLI installed for the user usually is, besides `PATH` (an app started
/// from the Dock has a short `PATH`).
pub fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for d in [".local/bin", ".claude/local", ".bun/bin", ".cargo/bin", ".asdf/shims", ".npm-global/bin", ".volta/bin"] {
            dirs.push(home.join(d));
        }
    }
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

/// `name` in the search directories, or `explicit` when it is a file.
pub fn find_program(name: &str, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_path_buf());
    }
    search_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// The `PATH` a provider's process gets: the search directories, so its own helpers (`node`,
/// `git`) are found too.
pub fn path_env() -> std::ffi::OsString {
    std::env::join_paths(search_dirs()).unwrap_or_default()
}

/// Runs a small program and returns its trimmed stdout, with a timeout.
pub fn probe(program: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args).env("PATH", path_env()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = reader.join().ok()?;
                return status.success().then(|| text.trim().to_string());
            }
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEnd {
    /// The program ended and said so (a `Done` event came).
    Completed,
    /// It ended without saying so: `message` is what it printed on stderr, or the exit status.
    Failed(String),
    /// `StopToken::stop` was called.
    Stopped,
}

/// Lets another thread stop a run.
#[derive(Default)]
pub struct StopToken {
    stopped: AtomicBool,
    pid: AtomicI32,
    exited: AtomicBool,
}

impl StopToken {
    pub fn new() -> Arc<StopToken> {
        Arc::new(StopToken::default())
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Asks the program and everything it started to end (SIGTERM, then SIGKILL after two seconds).
    pub fn stop(self: &Arc<Self>) {
        self.stopped.store(true, Ordering::SeqCst);
        let pid = self.pid.load(Ordering::SeqCst);
        if pid > 0 && !self.exited.load(Ordering::SeqCst) {
            // SAFETY: killpg of the process group the run created.
            unsafe { libc::killpg(pid, libc::SIGTERM) };
            let me = self.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                if !me.exited.load(Ordering::SeqCst) {
                    // SAFETY: as above.
                    unsafe { libc::killpg(pid, libc::SIGKILL) };
                }
            });
        }
    }
}

/// Runs one turn: spawns the provider's command in `spec.cwd`, feeds it the prompt, and calls
/// `emit` for every event its output makes, until it ends. Blocks.
pub fn run(provider: &dyn Provider, program: &Path, spec: &RunSpec, stop: &Arc<StopToken>, emit: &mut dyn FnMut(ThreadEvent)) -> RunEnd {
    let mut cmd = provider.command(program, spec);
    cmd.current_dir(&spec.cwd).env("PATH", path_env()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return RunEnd::Failed(format!("{} could not be started: {e}", program.display())),
    };
    stop.pid.store(child.id() as i32, Ordering::SeqCst);
    if stop.is_stopped() {
        // Stopped before the pid was known.
        // SAFETY: killpg of the group just created.
        unsafe { libc::killpg(child.id() as i32, libc::SIGTERM) };
    }
    if let Some(mut stdin) = child.stdin.take() {
        if let Some(text) = provider.stdin(spec) {
            let _ = stdin.write_all(text.as_bytes());
        }
    }
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    let stderr_reader = child.stderr.take().map(|s| {
        let tail = stderr_tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                t.push_str(&line);
                t.push('\n');
                if t.len() > 4096 {
                    let cut = t.len() - 4096;
                    let at = (cut..t.len()).find(|i| t.is_char_boundary(*i)).unwrap_or(t.len());
                    t.drain(..at);
                }
            }
        })
    });
    let mut state = ParseState { cwd: spec.cwd.clone(), ..Default::default() };
    let mut done = false;
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            for event in provider.parse_line(&line, &mut state) {
                if matches!(event, ThreadEvent::Done { .. }) {
                    done = true;
                }
                emit(event);
            }
        }
    }
    let status = child.wait();
    stop.exited.store(true, Ordering::SeqCst);
    if let Some(r) = stderr_reader {
        let _ = r.join();
    }
    if stop.is_stopped() {
        return RunEnd::Stopped;
    }
    if done {
        return RunEnd::Completed;
    }
    let tail = stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
    let how = match status {
        Ok(s) => format!("{} exited with {s} before it finished", program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        Err(e) => format!("waiting for the program failed: {e}"),
    };
    RunEnd::Failed(if tail.is_empty() { how } else { format!("{how}: {tail}") })
}

/// The studio MCP server's entry for a run, in the `mcpServers` shape both CLIs take.
#[derive(Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(rename = "mcpServers")]
    pub servers: std::collections::BTreeMap<String, McpServerEntry>,
}

#[derive(Serialize, Deserialize)]
pub struct McpServerEntry {
    pub command: String,
    pub args: Vec<String>,
}

/// The prompt appended to the provider's system prompt.
pub const SYSTEM_PROMPT: &str = "You are working inside Pyro Studio, a design and build tool. \
Your working directory is one workspace (a git worktree of the project, on its own branch); edit the project's source there. \
Studio's own actions are available as the MCP tools of the `studio` server (list workspaces, start a variant, save, read or change the selection on the canvas, apply edit intents, take a screenshot of a frame). \
The request names a starting point (the selected element's source file and line); it is a starting point, not a fence: read and edit other files when needed. \
Do not commit, push or change git branches yourself: the person saves through Studio. \
When asked for variants, do not make them yourself unless told to: Studio creates a child workspace per variant and runs one of you in each.";
