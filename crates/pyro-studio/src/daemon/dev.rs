//! The project's dev server, found or started by the service so nobody types an address.
//!
//! `project.open` ends with [`begin`]: a thread looks for a server that already runs for the folder
//! ([`find_running`]), else works out a command ([`plan_for`]) and starts it through the earlier app's
//! dev-server manager (`workspace::devserver`) in discover mode, in the user's login-shell environment
//! ([`login_env`]). Progress reaches clients as `devServer` events; when the address is known the live
//! frames load it. Only servers this service started are ever stopped.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::server::{self, Inner};
use crate::workspace::devserver::{port_open, process_table, tcp_listeners, url_port, DevServers, Launch, ListenerSlot};
use crate::workspace::{DevServer, DevServerStatus, WorkspaceListener};

/// Service-wide dev-server state: the manager, the login environment, and what the open project's server is doing.
pub(super) struct Dev {
    pub(super) servers: DevServers,
    slot: ListenerSlot,
    env: Mutex<Option<Arc<Vec<(String, String)>>>>,
    pub(super) state: Mutex<DevState>,
    /// Bumped by every open, restart, stop; a resolver that sees a newer number gives up quietly.
    generation: AtomicU64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct DevState {
    pub status: &'static str,
    pub url: Option<String>,
    pub command: Option<String>,
    /// `found`, `started` or `manual`.
    pub how: Option<&'static str>,
    pub cwd: Option<PathBuf>,
    /// Where the command came from: `override`, `t3.json`, `package.json`, `workspace`.
    pub source: Option<&'static str>,
    pub message: Option<String>,
    pub pid: Option<u32>,
}

impl Dev {
    pub(super) fn new() -> Dev {
        let slot: ListenerSlot = Arc::new(RwLock::new(None));
        Dev { servers: DevServers::new(slot.clone()), slot, env: Mutex::new(None), state: Mutex::new(DevState { status: "stopped", ..DevState::default() }), generation: AtomicU64::new(0) }
    }

    /// Lets the manager tell `inner` about changes. Called once, right after `inner` exists.
    pub(super) fn attach(inner: &Arc<Inner>) {
        let listener: Arc<dyn WorkspaceListener> = Arc::new(Bridge(Arc::downgrade(inner)));
        *inner.dev.slot.write().unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }

    fn bump(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn current(&self, gen: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == gen
    }

    /// The state as it goes to clients.
    pub(super) fn json(&self, inner: &Inner) -> Value {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let output = if s.status == "failed" { self.tail(inner, 30) } else { Vec::new() };
        json!({"status": s.status, "url": s.url, "command": s.command, "how": s.how, "cwd": s.cwd, "source": s.source, "message": s.message, "pid": s.pid, "output": output})
    }

    fn tail(&self, inner: &Inner, max: usize) -> Vec<String> {
        let root = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.to_string_lossy().into_owned());
        root.map(|r| self.servers.output(&r, "", max)).unwrap_or_default()
    }

    /// Stops everything this service started (shutdown).
    pub(super) fn shutdown(&self, data_dir: &Path) {
        self.bump();
        self.servers.stop_all(None);
        forget_pids(data_dir);
    }
}

struct Bridge(Weak<Inner>);

impl WorkspaceListener for Bridge {
    fn projects_changed(&self) {}
    fn workspaces_changed(&self, _: String) {}
    fn progress(&self, _: String, _: String, _: String) {}
    fn dev_server_changed(&self, project: String, _workspace: String, s: DevServer) {
        if let Some(inner) = self.0.upgrade() {
            server_changed(&inner, &project, s);
        }
    }
    fn dev_server_output(&self, project: String, _workspace: String, lines: Vec<String>) {
        if let Some(inner) = self.0.upgrade() {
            if current_root(&inner).is_some_and(|r| r.to_string_lossy() == project) {
                inner.hub.broadcast(&json!({"type": "devServerOutput", "lines": lines}).to_string());
            }
        }
    }
}

fn current_root(inner: &Inner) -> Option<PathBuf> {
    inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone())
}

fn set_state(inner: &Inner, f: impl FnOnce(&mut DevState)) {
    f(&mut inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()));
    announce(inner);
}

pub(super) fn announce(inner: &Inner) {
    let root = current_root(inner);
    inner.hub.broadcast(&json!({"type": "devServer", "project": root, "devServer": inner.dev.json(inner)}).to_string());
}

/// The manager says the server we started changed state.
fn server_changed(inner: &Arc<Inner>, project: &str, s: DevServer) {
    if !current_root(inner).is_some_and(|r| r.to_string_lossy() == project) {
        return;
    }
    match s.status {
        DevServerStatus::Installing | DevServerStatus::Starting => set_state(inner, |d| {
            d.status = "starting";
            d.message = s.message.clone();
            d.pid = s.pid;
        }),
        DevServerStatus::Running => {
            let Some(url) = s.url.clone() else { return };
            set_state(inner, |d| {
                d.status = "ready";
                d.how = Some("started");
                d.url = Some(url.clone());
                d.message = None;
                d.pid = s.pid;
            });
            server::set_dev_url(inner, url);
        }
        DevServerStatus::Failed => {
            set_state(inner, |d| {
                d.status = "failed";
                d.message = s.message.clone();
                d.pid = None;
            });
        }
        DevServerStatus::Stopped => {
            let was = inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()).status;
            if was != "failed" {
                set_state(inner, |d| {
                    d.status = "stopped";
                    d.pid = None;
                });
            }
        }
    }
}

// ───────────────────────────── begin / stop / restart ─────────────────────────────

/// Starts looking for (or starting) the dev server of the project that was just opened. Returns at once.
/// `skip_find`: the user asked to run the command, so do not adopt a running server instead.
pub(super) fn begin(inner: &Arc<Inner>, root: PathBuf, skip_find: bool) {
    let gen = inner.dev.bump();
    set_state(inner, |d| *d = DevState { status: "searching", ..DevState::default() });
    let i = inner.clone();
    let spawned = std::thread::Builder::new().name("space-dev-resolve".into()).spawn(move || resolve(&i, &root, gen, skip_find));
    if spawned.is_err() {
        set_state(inner, |d| {
            d.status = "failed";
            d.message = Some("Could not start a thread to look for the dev server.".into());
        });
    }
}

/// The project was left: what this service started for it goes (the whole process group, asked to stop, killed after three seconds).
/// Runs on the caller's thread and returns when the processes are gone.
pub(super) fn stop_started(inner: &Inner) {
    inner.dev.bump();
    inner.dev.servers.stop_all(None);
    forget_pids_except(&inner.cfg.data_dir, &inner.instances.pids());
}

pub(super) fn stop(inner: &Arc<Inner>) {
    let had = inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    stop_started(inner);
    if had.how == Some("found") {
        // Not ours: forget it, never signal it.
        set_state(inner, |d| *d = DevState { status: "stopped", message: Some("Space did not start this server, so it left it running.".into()), ..DevState::default() });
        server::set_dev_url_none(inner);
    } else {
        set_state(inner, |d| *d = DevState { status: "stopped", command: d.command.clone(), cwd: d.cwd.clone(), source: d.source, ..DevState::default() });
        server::set_dev_url_none(inner);
    }
}

/// Retry: stops what we started, then looks again from the start. A found server is not ours to restart.
pub(super) fn restart(inner: &Arc<Inner>) -> Result<(), String> {
    let Some(root) = current_root(inner) else { return Err("Open a project first.".into()) };
    let had = inner.dev.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if had.how == Some("found") && had.status == "ready" {
        return Err("Space did not start this server, so it will not restart it. Restart it yourself, or stop using it with devServer.stop.".into());
    }
    stop_started(inner);
    server::set_dev_url_none(inner);
    begin(inner, root, had.how == Some("manual"));
    Ok(())
}

fn resolve(inner: &Arc<Inner>, root: &Path, gen: u64, skip_find: bool) {
    let key = root.to_string_lossy().into_owned();
    // Whatever an earlier open started is gone before anything new starts.
    inner.dev.servers.stop_all(None);
    if !inner.dev.current(gen) {
        return;
    }
    let overrides = load_commands(&inner.cfg.data_dir);
    let command_override = overrides.get(&key).cloned();
    if !skip_find {
        if let Some(found) = find_running(root) {
            if !inner.dev.current(gen) {
                return;
            }
            set_state(inner, |d| {
                *d = DevState { status: "ready", url: Some(found.clone()), how: Some("found"), ..DevState::default() };
            });
            server::set_dev_url(inner, found);
            return;
        }
    }
    if !inner.dev.current(gen) {
        return;
    }
    let plan = match plan_for(root, command_override.as_deref()) {
        Ok(p) => p,
        Err(msg) => {
            set_state(inner, |d| {
                *d = DevState { status: "failed", message: Some(msg), ..DevState::default() };
            });
            return;
        }
    };
    set_state(inner, |d| {
        *d = DevState { status: "starting", command: Some(plan.command.clone()), cwd: Some(plan.cwd.clone()), source: Some(plan.source), how: Some("started"), ..DevState::default() };
    });
    let env = login_env(inner);
    if !inner.dev.current(gen) {
        return;
    }
    let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.into()).unwrap_or_default();
    let launch = Launch { dir: plan.cwd.clone(), install: plan.install.clone(), command: plan.command.clone(), path, env: env.as_ref().clone(), discover: true, clean_env: true };
    let s = inner.dev.servers.start(&key, "", launch);
    if let Some(pid) = s.pid {
        remember_pid(&inner.cfg.data_dir, pid, &plan.command);
    }
    // `start` returns before the thread has the pid; record it from the first change that has one.
    std::thread::spawn({
        let inner = inner.clone();
        let key = key.clone();
        let command = plan.command.clone();
        move || {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end && inner.dev.current(gen) {
                if let Some(pid) = inner.dev.servers.state(&key, "").pid {
                    remember_pid(&inner.cfg.data_dir, pid, &command);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
}

// ───────────────────────────── command overrides ─────────────────────────────

fn commands_path(dir: &Path) -> PathBuf {
    dir.join("dev-commands.json")
}

pub(super) fn load_commands(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(commands_path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Saves (or, with None, clears) the command for `root`.
pub(super) fn save_command(dir: &Path, root: &Path, command: Option<&str>) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut all = load_commands(dir);
    match command.map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => all.insert(root.to_string_lossy().into_owned(), c.to_string()),
        None => all.remove(root.to_string_lossy().as_ref()),
    };
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(commands_path(dir)) {
        let _ = f.write_all(serde_json::to_string(&all).unwrap_or_default().as_bytes());
    }
}

// ───────────────────────────── orphans ─────────────────────────────

fn pids_path(dir: &Path) -> PathBuf {
    dir.join("dev-pids.json")
}

fn load_pids(dir: &Path) -> Vec<(u32, String)> {
    std::fs::read_to_string(pids_path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_pids(dir: &Path, pids: &[(u32, String)]) {
    if pids.is_empty() {
        let _ = std::fs::remove_file(pids_path(dir));
    } else {
        let _ = std::fs::write(pids_path(dir), serde_json::to_string(pids).unwrap_or_default());
    }
}

pub(super) fn remember_pid(dir: &Path, pid: u32, command: &str) {
    let mut all = load_pids(dir);
    all.retain(|(p, _)| *p != pid);
    all.push((pid, command.to_string()));
    save_pids(dir, &all);
}

fn forget_pids(dir: &Path) {
    save_pids(dir, &[]);
}

/// Forgets one pid (an instance's server that stopped).
pub(super) fn forget_pid(dir: &Path, pid: u32) {
    let mut all = load_pids(dir);
    all.retain(|(p, _)| *p != pid);
    save_pids(dir, &all);
}

/// Forgets every pid but the instances' (their servers outlive a restart of the project's own).
fn forget_pids_except(dir: &Path, keep: &[u32]) {
    let mut all = load_pids(dir);
    all.retain(|(p, _)| keep.contains(p));
    save_pids(dir, &all);
}

/// At start: a previous run of this service that crashed left its dev servers behind (their pids are in `<data-dir>/dev-pids.json`).
/// A pid is only signalled when its command line is still the shell we started with that command.
pub(super) fn reap_orphans(dir: &Path) {
    let table = process_table();
    for (pid, command) in load_pids(dir) {
        // Only a group leader (we started it with its own group) whose command line is still the one we ran.
        if !table.iter().any(|p| p.pid == pid && p.pgid == pid) {
            continue;
        }
        let Ok(out) = Command::new("ps").args(["-o", "command=", "-p", &pid.to_string()]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { continue };
        let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !line.is_empty() && same_command(&line, &command) {
            // SAFETY: signals the group the recorded process led; no memory is touched.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
    forget_pids(dir);
}

/// `sh -c "npm run dev"` runs `npm` in the shell's own process, so the command line is `npm run dev` (with a resolved path for
/// the program), or the whole `/bin/sh -c ...` when the command needs a shell.
fn same_command(line: &str, command: &str) -> bool {
    let command = command.trim();
    if line.ends_with(command) {
        return true;
    }
    let mut words = command.split_whitespace();
    let (Some(first), rest) = (words.next(), words.collect::<Vec<_>>().join(" ")) else { return false };
    let base = first.rsplit('/').next().unwrap_or(first);
    let mut got = line.split_whitespace();
    let program = got.next().unwrap_or("").rsplit('/').next().unwrap_or("");
    program == base && got.collect::<Vec<_>>().join(" ") == rest
}

// ───────────────────────────── the command ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub command: String,
    pub cwd: PathBuf,
    /// `override`, `t3.json`, `package.json` or `workspace`.
    pub source: &'static str,
    /// Run before the command: dependencies are missing.
    pub install: Option<String>,
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The package manager the folder's lockfile names (or, failing that, `fallback_dir`'s).
fn manager(dir: &Path, fallback_dir: &Path) -> &'static str {
    for d in [dir, fallback_dir] {
        let has = |n: &str| d.join(n).is_file();
        if has("bun.lock") || has("bun.lockb") {
            return "bun";
        }
        if has("pnpm-lock.yaml") {
            return "pnpm";
        }
        if has("yarn.lock") {
            return "yarn";
        }
        if has("package-lock.json") || has("npm-shrinkwrap.json") {
            return "npm";
        }
    }
    "npm"
}

fn script_name(dir: &Path) -> Option<&'static str> {
    let pkg = read_json(&dir.join("package.json"))?;
    ["dev", "start", "serve"].into_iter().find(|n| pkg["scripts"][n].as_str().is_some_and(|s| !s.trim().is_empty()))
}

fn run_script(manager: &str, script: &str) -> String {
    match manager {
        "yarn" => format!("yarn {script}"),
        m => format!("{m} run {script}"),
    }
}

/// `t3.json`'s `scripts` is a list of `{name, command, icon?, previewUrl?, autoOpenPreview?, runOnWorktreeCreate?, runOnSettle?}`.
/// There is no "dev" role, so: the first script that names a preview URL (what T3 Code opens in its browser), else the first whose
/// name says dev server (`dev`, `serve`, `start`, `run`, `preview`) and is not a setup/build/test/deploy script.
fn t3_script(root: &Path) -> Option<String> {
    let file = read_json(&root.join("t3.json"))?;
    let scripts = file["scripts"].as_array()?;
    let usable: Vec<&Value> = scripts
        .iter()
        .filter(|s| s["command"].as_str().is_some_and(|c| !c.trim().is_empty()) && !s["runOnWorktreeCreate"].as_bool().unwrap_or(false) && !s["runOnSettle"].as_bool().unwrap_or(false))
        .collect();
    let by_preview = usable.iter().find(|s| s["previewUrl"].as_str().is_some_and(|u| !u.trim().is_empty()));
    let by_name = || {
        usable.iter().find(|s| {
            let name = s["name"].as_str().unwrap_or("").to_lowercase();
            let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
            words.iter().any(|w| matches!(*w, "dev" | "serve" | "server" | "start" | "run" | "preview")) && !words.iter().any(|w| matches!(*w, "build" | "test" | "lint" | "install" | "setup" | "deploy" | "format" | "typecheck"))
        })
    };
    by_preview.copied().or_else(|| by_name().copied()).and_then(|s| s["command"].as_str()).map(|c| c.trim().to_string())
}

fn has_workspaces(root: &Path) -> bool {
    root.join("pnpm-workspace.yaml").is_file() || root.join("turbo.json").is_file() || root.join("lerna.json").is_file() || read_json(&root.join("package.json")).is_some_and(|p| !p["workspaces"].is_null())
}

/// Folders one or two levels down that have their own `package.json` with a dev-like script: (relative path, script).
fn app_candidates(root: &Path) -> Vec<(String, &'static str, bool)> {
    let mut out = Vec::new();
    let mut scan = |parent: &str, in_apps: bool| {
        let dir = if parent.is_empty() { root.to_path_buf() } else { root.join(parent) };
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let mut names: Vec<String> = rd.flatten().filter(|e| e.path().is_dir()).filter_map(|e| e.file_name().into_string().ok()).filter(|n| !n.starts_with('.') && n != "node_modules" && n != "dist" && n != "build").collect();
        names.sort();
        for n in names {
            let rel = if parent.is_empty() { n.clone() } else { format!("{parent}/{n}") };
            if let Some(s) = script_name(&root.join(&rel)) {
                out.push((rel, s, in_apps));
            }
        }
    };
    scan("apps", true);
    scan("packages", false);
    scan("", false);
    out
}

/// What to run for `root`: the saved override, else `t3.json`, else `package.json` (`dev`, `start`, `serve` through the lockfile's
/// package manager), else the one obvious app of a monorepo. `Err` is a message for the user.
pub fn plan_for(root: &Path, command_override: Option<&str>) -> Result<Plan, String> {
    if let Some(c) = command_override.map(str::trim).filter(|c| !c.is_empty()) {
        return Ok(Plan { command: c.to_string(), cwd: root.to_path_buf(), source: "override", install: None });
    }
    if let Some(c) = t3_script(root) {
        return Ok(Plan { command: c, cwd: root.to_path_buf(), source: "t3.json", install: None });
    }
    let pm = manager(root, root);
    if let Some(s) = script_name(root) {
        return Ok(Plan { command: run_script(pm, s), cwd: root.to_path_buf(), source: "package.json", install: install_for(root, root, pm) });
    }
    if root.join("package.json").is_file() || has_workspaces(root) {
        let c = app_candidates(root);
        let apps: Vec<_> = c.iter().filter(|(_, _, in_apps)| *in_apps).collect();
        let pick = if apps.len() == 1 {
            Some(apps[0].clone())
        } else if c.len() == 1 {
            Some(c[0].clone())
        } else {
            None
        };
        if let Some((rel, script, _)) = pick {
            let cwd = root.join(&rel);
            let pm = manager(&cwd, root);
            return Ok(Plan { command: run_script(pm, script), install: install_for(&cwd, root, pm), cwd, source: "workspace" });
        }
        if c.len() > 1 {
            let names: Vec<&str> = c.iter().map(|(r, _, _)| r.as_str()).collect();
            return Err(format!("This folder holds several apps ({}). Open one of them as the project, or enter the command to run.", names.join(", ")));
        }
    }
    Err("Space found no way to start this app: there is no dev, start or serve script in package.json and no run script in t3.json. Enter the command to run.".into())
}

fn install_for(cwd: &Path, root: &Path, pm: &str) -> Option<String> {
    if cwd.join("node_modules").exists() || root.join("node_modules").exists() {
        return None;
    }
    let pkg = read_json(&cwd.join("package.json"))?;
    let has_deps = ["dependencies", "devDependencies"].iter().any(|k| pkg[k].as_object().is_some_and(|o| !o.is_empty())) || !pkg["workspaces"].is_null() || cwd != root;
    has_deps.then(|| format!("{pm} install"))
}

// ───────────────────────────── the environment ─────────────────────────────

/// The user's login-shell environment, captured once: `$SHELL -l -i -c env` between markers, so greetings and rc-file
/// noise before or after do not matter. Interactive as well as login, because version managers (nvm, asdf, mise, fnm)
/// are usually set up in `.zshrc`. Falls back to the service's own environment with the usual tool directories on `PATH`.
pub(super) fn login_env(inner: &Inner) -> Arc<Vec<(String, String)>> {
    let mut slot = inner.dev.env.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = slot.as_ref() {
        return e.clone();
    }
    let shell = inner.cfg.login_shell.clone().or_else(|| std::env::var_os("SHELL").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    let env = capture_env(&shell, Duration::from_secs(20)).unwrap_or_else(fallback_env);
    let env = Arc::new(env);
    *slot = Some(env.clone());
    env
}

const BEGIN: &str = "__SPACE_ENV_BEGIN__";
const END: &str = "__SPACE_ENV_END__";

pub(crate) fn capture_env(shell: &Path, timeout: Duration) -> Option<Vec<(String, String)>> {
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-i", "-c", &format!("echo {BEGIN}; env; echo {END}")]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Its own session, not just its own process group: the service is often started from a terminal (T3 Code types the
    // command into a hidden shell), and an interactive shell in a background group of that terminal is stopped by SIGTTOU /
    // SIGTTIN as soon as its rc files touch the tty (prompt themes, zle). It then never exits and every first start waited
    // the whole timeout (20 s) before the dev server was even launched. With no controlling terminal it runs straight through.
    // SAFETY: `setsid` is async-signal-safe and touches no memory; the new session's id is the child's pid, so the
    // group kill below still reaches everything it started.
    unsafe {
        cmd.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                // SAFETY: signals the group the shell leads.
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = child.wait();
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&reader.join().ok()?).into_owned();
    let body = text.split_once(BEGIN)?.1.split_once(END)?.0;
    let mut vars: Vec<(String, String)> = Vec::new();
    for line in body.lines() {
        match line.split_once('=') {
            Some((k, v)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) && !k.starts_with(|c: char| c.is_ascii_digit()) => vars.push((k.to_string(), v.to_string())),
            // A value with a newline in it continues the last variable.
            _ => {
                if let Some(last) = vars.last_mut() {
                    last.1.push('\n');
                    last.1.push_str(line);
                }
            }
        }
    }
    vars.retain(|(k, _)| !matches!(k.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_"));
    vars.iter().any(|(k, _)| k == "PATH").then_some(vars)
}

fn fallback_env() -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = std::env::vars().filter(|(k, _)| k != "PATH").collect();
    let home = std::env::var("HOME").unwrap_or_default();
    let mut path: Vec<String> = std::env::var("PATH").unwrap_or_default().split(':').filter(|p| !p.is_empty()).map(str::to_string).collect();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", &format!("{home}/.bun/bin"), &format!("{home}/.local/share/mise/shims"), &format!("{home}/.asdf/shims"), &format!("{home}/.volta/bin")] {
        if !path.iter().any(|p| p == extra) {
            path.push(extra.to_string());
        }
    }
    vars.push(("PATH".into(), path.join(":")));
    vars
}

// ───────────────────────────── finding a running server ─────────────────────────────

/// A URL for a server that already listens on this machine for the folder: a loopback TCP listener whose process, or its
/// parent or grandparent (an `npm run` or `sh -c` in front of it), has its working directory inside `root`. Servers that answer
/// HTTP with HTML win over others; those started right in the folder over those started below it. Never signals anything.
pub(crate) fn find_running(root: &Path) -> Option<String> {
    let me = std::process::id();
    // Not this service, and not another one (the Design page starts one per window, whatever folder its terminal opened in).
    let services = service_pids();
    let listeners: Vec<_> = tcp_listeners(None).into_iter().filter(|l| l.pid != me && !services.contains(&l.pid)).collect();
    if listeners.is_empty() {
        return None;
    }
    let table = process_table();
    let parent: HashMap<u32, u32> = table.iter().map(|p| (p.pid, p.ppid)).collect();
    let comm = shell_pids();
    let chain = |pid: u32| -> Vec<u32> {
        let mut c = vec![pid];
        let mut cur = pid;
        for _ in 0..2 {
            match parent.get(&cur) {
                Some(&pp) if pp > 1 && !comm.contains(&pp) => {
                    c.push(pp);
                    cur = pp;
                }
                _ => break,
            }
        }
        c
    };
    let mut all: Vec<u32> = listeners.iter().flat_map(|l| chain(l.pid)).collect();
    all.sort_unstable();
    all.dedup();
    let cwds = cwd_of(&all);
    let mut hits: Vec<(bool, bool, u16, String)> = Vec::new();
    for l in &listeners {
        let inside: Vec<&PathBuf> = chain(l.pid).iter().filter_map(|p| cwds.get(p)).filter(|c| c.starts_with(root)).collect();
        if inside.is_empty() {
            continue;
        }
        let exact = inside.iter().any(|c| **c == root);
        let host = if l.host == "localhost" { "127.0.0.1" } else { l.host.as_str() };
        let Some(html) = http_probe(host, l.port) else { continue };
        let name = if l.host == "localhost" { "localhost" } else { l.host.as_str() };
        hits.push((!html, !exact, l.port, format!("http://{name}:{}/", l.port)));
    }
    hits.sort();
    hits.into_iter().next().map(|h| h.3)
}

/// Pids of running `space-daemon`s.
fn service_pids() -> Vec<u32> {
    let Ok(out) = Command::new("ps").args(["-axo", "pid=,comm="]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (pid, comm) = l.trim().split_once(char::is_whitespace)?;
            (comm.trim().rsplit('/').next() == Some("space-daemon")).then(|| pid.parse().ok()).flatten()
        })
        .collect()
}

/// Pids of interactive shells and terminal multiplexers: never treated as "the app's parent".
fn shell_pids() -> Vec<u32> {
    let Ok(out) = Command::new("ps").args(["-axo", "pid=,comm="]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let (pid, comm) = l.split_once(char::is_whitespace)?;
            let base = comm.trim().rsplit('/').next()?.trim_start_matches('-');
            matches!(base, "zsh" | "bash" | "fish" | "tmux" | "login" | "sshd" | "screen" | "launchd").then(|| pid.parse().ok()).flatten()
        })
        .collect()
}

/// Working directories of `pids`, from `lsof -d cwd`.
fn cwd_of(pids: &[u32]) -> HashMap<u32, PathBuf> {
    let mut map = HashMap::new();
    if pids.is_empty() {
        return map;
    }
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let Ok(out) = Command::new("lsof").args(["-nP", "-a", "-d", "cwd", "-Fpn", "-p", &list]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return map };
    let mut pid = 0;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if let Some(n) = line.strip_prefix('n') {
            map.insert(pid, PathBuf::from(n));
        }
    }
    map
}

/// `Some(is_html)` when `host:port` answers HTTP to `GET /` (any status below 500).
pub(crate) fn http_probe(host: &str, port: u16) -> Option<bool> {
    let addr = (host.trim_matches(|c| c == '[' || c == ']'), port).to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(500))).ok()?;
    write!(s, "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: text/html\r\nUser-Agent: space-daemon\r\nConnection: close\r\n\r\n").ok()?;
    let mut buf = [0u8; 4096];
    let mut got = Vec::new();
    while got.len() < 4096 && !got.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    let head = String::from_utf8_lossy(&got).to_lowercase();
    let status: u16 = head.strip_prefix("http/")?.split_whitespace().nth(1)?.parse().ok()?;
    (status < 500).then(|| head.lines().any(|l| l.starts_with("content-type:") && l.contains("text/html")))
}

/// Does the (remembered) URL still answer?
pub(crate) fn url_alive(url: &str) -> bool {
    url_port(url).is_some_and(port_open)
}
