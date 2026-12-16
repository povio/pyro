//! App instances: a second (third, ...) copy of the open project's app, each a git worktree of the project at a ref with
//! its own dev server, so frames can show another version of the app beside the user's own.
//!
//! * The **base** instance is the project's base branch (`origin/HEAD`, else `main`, else `master`), checked out detached.
//!   Design's "Compare with main" mirrors its frames for Before. It starts on first use and goes (dev server, worktree)
//!   once it has had no frames for the idle period.
//! * A **variant** is branch `variant/<slug>` made from the user's HEAD, with the unsaved edits moved onto it. Its frames
//!   have their own edit session; Save there writes into the variant's worktree and commits on the variant branch only.
//!   Keep applies the variant's diff to the user's working tree (no commit), Park removes the worktree and keeps the branch,
//!   Discard removes both.
//!
//! Worktrees live in `<data-dir>/worktrees/<project hash>/<id>`, never inside the user's tree; they are made with
//! `git worktree add` (objects shared) and removed with `git worktree remove` + `prune`. Nothing here ever commits, checks
//! out or changes branches in the user's own working tree, and nothing is pushed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::server::Inner;
use crate::edit::{EditIntent, EditSession};
use crate::engine::FrameId;
use crate::workspace::devserver::{DevServers, Launch, ListenerSlot};
use crate::workspace::{DevServer, DevServerStatus, WorkspaceListener};

/// How long the base instance stays up with no frames on it (override with `instance.start`'s `idleSeconds`).
const BASE_IDLE: Duration = Duration::from_secs(300);

pub(super) struct Instances {
    map: Mutex<HashMap<String, Arc<Instance>>>,
    servers: DevServers,
    slot: ListenerSlot,
    started: AtomicBool,
}

pub(super) struct Instance {
    pub id: String,
    /// `base` or `variant`.
    pub kind: &'static str,
    /// The branch (`main`, `variant/dense-cards`).
    pub branch: String,
    /// What was checked out: `origin/main`, `variant/dense-cards`.
    pub git_ref: String,
    /// The variant's display name.
    pub name: String,
    /// The worktree.
    pub dir: PathBuf,
    /// The user's project root.
    pub root: PathBuf,
    /// The commit the variant was made from (its diff for Keep is from here).
    pub from: String,
    pub state: Mutex<IState>,
    pub frames: Mutex<Vec<FrameId>>,
    pub session: Mutex<EditSession>,
    /// Edits moved from the user's session, applied once the first frame has loaded.
    pub carry: Mutex<Vec<EditIntent>>,
    pub idle: Mutex<(Instant, Duration)>,
    pub committing: AtomicBool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct IState {
    /// `starting`, `ready`, `failed`, `stopped`.
    pub status: &'static str,
    pub url: Option<String>,
    pub message: Option<String>,
    pub pid: Option<u32>,
    pub output: Vec<String>,
}

impl Instances {
    pub(super) fn new() -> Instances {
        let slot: ListenerSlot = Arc::new(RwLock::new(None));
        Instances { map: Mutex::new(HashMap::new()), servers: DevServers::new(slot.clone()), slot, started: AtomicBool::new(false) }
    }

    pub(super) fn attach(inner: &Arc<Inner>) {
        let listener: Arc<dyn WorkspaceListener> = Arc::new(Bridge(Arc::downgrade(inner)));
        *inner.instances.slot.write().unwrap_or_else(|e| e.into_inner()) = Some(listener);
        if !inner.instances.started.swap(true, Ordering::SeqCst) {
            let w = Arc::downgrade(inner);
            let _ = std::thread::Builder::new().name("space-instances-idle".into()).spawn(move || idle_loop(w));
        }
    }

    pub(super) fn get(&self, id: &str) -> Option<Arc<Instance>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    fn all(&self) -> Vec<Arc<Instance>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// The instance a frame belongs to.
    pub(super) fn of_frame(&self, f: FrameId) -> Option<Arc<Instance>> {
        self.all().into_iter().find(|i| i.frames.lock().unwrap_or_else(|e| e.into_inner()).contains(&f))
    }

    /// Pids of the dev servers instances run (kept in `dev-pids.json` when the project's own server is forgotten).
    pub(super) fn pids(&self) -> Vec<u32> {
        self.all().iter().filter_map(|i| i.state.lock().unwrap_or_else(|e| e.into_inner()).pid).collect()
    }
}

impl Instance {
    pub(super) fn json(&self) -> Value {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let pending = self.session.lock().unwrap_or_else(|e| e.into_inner()).pending().len() + self.carry.lock().unwrap_or_else(|e| e.into_inner()).len();
        let (commits, files) = if self.kind == "variant" { counts(&self.root, &self.from, &self.branch) } else { (0, 0) };
        json!({"id": self.id, "kind": self.kind, "branch": self.branch, "ref": self.git_ref, "name": self.name, "worktree": self.dir,
            "status": s.status, "url": s.url, "message": s.message, "pid": s.pid, "output": if s.status == "failed" { s.output.clone() } else { Vec::new() },
            "frames": self.frames.lock().unwrap_or_else(|e| e.into_inner()).clone(), "pending": pending, "commits": commits, "files": files,
            "changes": pending as u32 + commits, "parked": false})
    }

    fn set(&self, f: impl FnOnce(&mut IState)) {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub(super) fn touch(&self) {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).0 = Instant::now();
    }
}

struct Bridge(Weak<Inner>);

impl WorkspaceListener for Bridge {
    fn projects_changed(&self) {}
    fn workspaces_changed(&self, _: String) {}
    fn progress(&self, _: String, _: String, _: String) {}
    fn dev_server_changed(&self, key: String, _w: String, s: DevServer) {
        let Some(inner) = self.0.upgrade() else { return };
        let Some(inst) = inner.instances.all().into_iter().find(|i| i.dir.to_string_lossy() == key) else { return };
        let out = inner.instances.servers.output(&key, "", 40);
        match s.status {
            DevServerStatus::Installing | DevServerStatus::Starting => inst.set(|d| {
                d.status = "starting";
                d.message = s.message.clone().or_else(|| Some(format!("Starting {}…", inst.branch)));
                if let Some(p) = s.pid {
                    d.pid = Some(p);
                }
            }),
            DevServerStatus::Running => {
                let Some(url) = s.url.clone() else { return };
                inst.set(|d| {
                    d.status = "ready";
                    d.url = Some(url.clone());
                    d.message = None;
                    d.pid = s.pid.or(d.pid);
                });
                // Frames opened while it was starting load it now.
                for f in inst.frames.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    let path = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get(&f).map(|i| i.url.clone()).unwrap_or_default();
                    if !path.starts_with("http") {
                        let u = join_url(&url, &path);
                        inner.host.engine.navigate(f, u.clone());
                        if let Some(i) = inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&f) {
                            i.url = u;
                        }
                    }
                }
                carry_when_loaded(&inner, &inst);
            }
            DevServerStatus::Failed => inst.set(|d| {
                d.status = "failed";
                d.message = Some(format!("The {} copy of the app did not start: {}", inst.branch, s.message.clone().unwrap_or_else(|| "the dev server exited".into())));
                d.output = out.clone();
                d.pid = None;
            }),
            DevServerStatus::Stopped => inst.set(|d| {
                if d.status != "failed" {
                    d.status = "stopped";
                }
                d.pid = None;
            }),
        }
        if let Some(pid) = inst.state.lock().unwrap_or_else(|e| e.into_inner()).pid {
            super::dev::remember_pid(&inner.cfg.data_dir, pid, s.command.as_deref().unwrap_or(""));
        }
        announce(&inner, &inst);
    }
    fn dev_server_output(&self, _: String, _: String, _: Vec<String>) {}
}

pub(super) fn announce(inner: &Inner, inst: &Instance) {
    inner.hub.broadcast(&json!({"type": "instanceChanged", "instance": inst.json()}).to_string());
}

fn join_url(base: &str, path: &str) -> String {
    let b = base.trim_end_matches('/');
    if path.is_empty() {
        return format!("{b}/");
    }
    if path.starts_with('/') { format!("{b}{path}") } else { format!("{b}/{path}") }
}

// ───────────────────────────── git ─────────────────────────────

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git could not be run: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn git_stdin(dir: &Path, args: &[&str], input: &[u8]) -> Result<String, String> {
    use std::io::Write;
    let mut child = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git could not be run: {e}"))?;
    if let Some(mut s) = child.stdin.take() {
        let _ = s.write_all(input);
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Whether `root` is the top of a git work tree.
fn is_repo(root: &Path) -> bool {
    git(root, &["rev-parse", "--show-toplevel"]).is_ok_and(|t| Path::new(&t).canonicalize().ok().as_deref() == root.canonicalize().ok().as_deref())
}

/// The base branch: `origin/HEAD`'s target, else `main`, else `master`. `(name, ref)`.
pub(super) fn base_branch(root: &Path) -> Option<(String, String)> {
    if !is_repo(root) {
        return None;
    }
    if let Ok(r) = git(root, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]) {
        let name = r.strip_prefix("origin/").unwrap_or(&r).to_string();
        return Some((name, r));
    }
    for b in ["main", "master"] {
        if git(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_ok() {
            return Some((b.to_string(), b.to_string()));
        }
    }
    None
}

fn counts(root: &Path, from: &str, branch: &str) -> (u32, u32) {
    if from.is_empty() {
        return (0, 0);
    }
    let range = format!("{from}..refs/heads/{branch}");
    let commits = git(root, &["rev-list", "--count", &range]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let files = git(root, &["diff", "--name-only", &range]).map(|s| s.lines().filter(|l| !l.is_empty()).count() as u32).unwrap_or(0);
    (commits, files)
}

pub(super) fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').chars().take(40).collect::<String>();
    if s.is_empty() { "variant".into() } else { s }
}

fn project_hash(root: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Where an instance's worktree goes (the folder above it made, the path canonical, as git lists it).
fn worktree_dir(inner: &Inner, root: &Path, id: &str) -> PathBuf {
    let parent = inner.cfg.data_dir.join("worktrees").join(project_hash(root));
    let _ = std::fs::create_dir_all(&parent);
    parent.canonicalize().unwrap_or(parent).join(id.replace('/', "-"))
}

fn remove_worktree(root: &Path, dir: &Path) {
    if dir.exists() {
        let _ = git(root, &["worktree", "remove", "--force", &dir.to_string_lossy()]);
        let _ = std::fs::remove_dir_all(dir);
    }
    let _ = git(root, &["worktree", "prune"]);
}

// ───────────────────────────── start / stop ─────────────────────────────

pub(super) fn project_root(inner: &Inner) -> Option<PathBuf> {
    inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.root.clone())
}

/// What the Design page needs to offer Compare and variants: is it a repo, its branch, its base branch, its variants.
pub(super) fn git_info(inner: &Inner) -> Value {
    let Some(root) = project_root(inner) else { return json!({"repo": false}) };
    if !is_repo(&root) {
        return json!({"repo": false});
    }
    let head = git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let base = base_branch(&root).map(|(n, r)| json!({"name": n, "ref": r}));
    json!({"repo": true, "branch": head, "base": base, "variants": variants(inner, &root)})
}

/// Every `variant/*` branch: open ones with their instance, parked ones without.
fn variants(inner: &Inner, root: &Path) -> Vec<Value> {
    let branches = git(root, &["for-each-ref", "--format=%(refname:short)", "refs/heads/variant/"]).unwrap_or_default();
    branches
        .lines()
        .filter(|b| !b.is_empty())
        .map(|b| match inner.instances.get(b) {
            Some(i) => i.json(),
            None => {
                let from = git(root, &["config", "--get", &format!("branch.{b}.spaceFrom")]).unwrap_or_default();
                let name = git(root, &["config", "--get", &format!("branch.{b}.spaceName")]).unwrap_or_else(|_| b.trim_start_matches("variant/").to_string());
                let (commits, files) = counts(root, &from, b);
                json!({"id": b, "kind": "variant", "branch": b, "ref": b, "name": name, "status": "parked", "parked": true, "commits": commits, "files": files, "changes": commits, "pending": 0, "frames": []})
            }
        })
        .collect()
}

/// Starts (or returns) the base instance.
pub(super) fn start_base(inner: &Arc<Inner>, idle: Option<Duration>) -> Result<Arc<Instance>, String> {
    let root = project_root(inner).ok_or("Open a project first.")?;
    let (name, r) = base_branch(&root).ok_or("This project is not a git repository with a main or master branch, so there is nothing to compare with.")?;
    if let Some(i) = inner.instances.get("base") {
        if let Some(d) = idle {
            i.idle.lock().unwrap_or_else(|e| e.into_inner()).1 = d;
        }
        i.touch();
        if i.state.lock().unwrap_or_else(|e| e.into_inner()).status != "stopped" {
            return Ok(i);
        }
    }
    let dir = worktree_dir(inner, &root, "base");
    remove_worktree(&root, &dir);
    if let Some(p) = dir.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    git(&root, &["worktree", "add", "--detach", &dir.to_string_lossy(), &r]).map_err(|e| format!("Space could not check out {name}: {e}"))?;
    let inst = new_instance("base".into(), "base", name.clone(), r, name, dir, root, String::new(), idle.unwrap_or(BASE_IDLE));
    launch(inner, &inst);
    Ok(inst)
}

#[allow(clippy::too_many_arguments)]
fn new_instance(id: String, kind: &'static str, branch: String, git_ref: String, name: String, dir: PathBuf, root: PathBuf, from: String, idle: Duration) -> Arc<Instance> {
    Arc::new(Instance {
        id,
        kind,
        branch: branch.clone(),
        git_ref,
        name,
        dir,
        root,
        from,
        state: Mutex::new(IState { status: "starting", message: Some(format!("Starting {branch}…")), ..IState::default() }),
        frames: Mutex::new(Vec::new()),
        session: Mutex::new(EditSession::new(Vec::new())),
        carry: Mutex::new(Vec::new()),
        idle: Mutex::new((Instant::now(), idle)),
        committing: AtomicBool::new(false),
    })
}

/// Registers the instance and starts its dev server (same plan as the project's own, in the worktree).
fn launch(inner: &Arc<Inner>, inst: &Arc<Instance>) {
    inner.instances.map.lock().unwrap_or_else(|e| e.into_inner()).insert(inst.id.clone(), inst.clone());
    announce(inner, inst);
    let (inner, inst) = (inner.clone(), inst.clone());
    std::thread::spawn(move || {
        let saved = super::dev::load_commands(&inner.cfg.data_dir).get(inst.root.to_string_lossy().as_ref()).cloned();
        clone_node_modules(&inst.root, &inst.dir);
        let plan = match super::dev::plan_for(&inst.dir, saved.as_deref()) {
            Ok(p) => p,
            Err(m) => {
                inst.set(|d| {
                    d.status = "failed";
                    d.message = Some(m);
                });
                return announce(&inner, &inst);
            }
        };
        let env = super::dev::login_env(&inner);
        let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.into()).unwrap_or_default();
        let key = inst.dir.to_string_lossy().into_owned();
        let command = own_port(&plan.cwd, &plan.command);
        let launch = Launch { dir: plan.cwd.clone(), install: plan.install.clone(), command, path, env: env.as_ref().clone(), discover: true, clean_env: true };
        inner.instances.servers.start(&key, "", launch);
    });
}

/// A second copy of an app must not share the first one's port. Vite (and others) that find `localhost:5173` taken on
/// one address family bind the other (`::1` beside `127.0.0.1`), and `localhost` then reaches either. So the instance
/// gets a free port of its own on the command line, for the dev tools whose flag is known (`vite`, `astro`, `next`);
/// others keep their own choice (and `PORT`, set for every server).
pub(super) fn own_port(cwd: &Path, command: &str) -> String {
    let script = std::fs::read_to_string(cwd.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|pkg| ["dev", "start", "serve"].iter().find_map(|n| pkg["scripts"][n].as_str().map(str::to_string)))
        .unwrap_or_default();
    let tool = format!("{script} {command}");
    let Some(port) = free_port() else { return command.to_string() };
    let flags = if tool.contains("vite") {
        format!("--port {port} --strictPort")
    } else if tool.contains("astro") {
        format!("--port {port}")
    } else if tool.contains("next") {
        format!("-p {port}")
    } else {
        return command.to_string();
    };
    // `npm run x -- --flag`; bun, pnpm and yarn pass flags after the script name through.
    if command.starts_with("npm run ") || command.starts_with("npm start") {
        format!("{command} -- {flags}")
    } else {
        format!("{command} {flags}")
    }
}

/// A port free on both loopback families.
fn free_port() -> Option<u16> {
    for _ in 0..20 {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = l.local_addr().ok()?.port();
        if std::net::TcpListener::bind(("::1", port)).is_ok() || std::net::TcpListener::bind(("::1", 0)).is_err() {
            return Some(port);
        }
    }
    None
}

/// A worktree has no `node_modules`: clone the project's copy-on-write (APFS `cp -c`), at the root and in app folders one level
/// down, so the instance starts without an install. Where cloning fails the dev-server plan installs.
fn clone_node_modules(root: &Path, dir: &Path) {
    let mut rels = vec![PathBuf::new()];
    for top in ["apps", "packages"] {
        if let Ok(rd) = std::fs::read_dir(root.join(top)) {
            rels.extend(rd.flatten().map(|e| Path::new(top).join(e.file_name())));
        }
    }
    for rel in rels {
        let (src, dst) = (root.join(&rel).join("node_modules"), dir.join(&rel).join("node_modules"));
        if src.is_dir() && !dst.exists() && dst.parent().is_some_and(Path::is_dir) {
            let ok = Command::new("cp").args(["-cR"]).arg(&src).arg(&dst).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
            if !ok {
                let _ = std::fs::remove_dir_all(&dst);
            }
        }
    }
}

/// Stops an instance: its frames close, its dev server stops, its worktree goes. The branch stays.
pub(super) fn stop(inner: &Arc<Inner>, id: &str) -> Option<Arc<Instance>> {
    let inst = inner.instances.map.lock().unwrap_or_else(|e| e.into_inner()).remove(id)?;
    for f in std::mem::take(&mut *inst.frames.lock().unwrap_or_else(|e| e.into_inner())) {
        close_frame(inner, f);
    }
    let pid = inst.state.lock().unwrap_or_else(|e| e.into_inner()).pid;
    inner.instances.servers.stop(&inst.dir.to_string_lossy(), "");
    if let Some(p) = pid {
        super::dev::forget_pid(&inner.cfg.data_dir, p);
    }
    remove_worktree(&inst.root, &inst.dir);
    inst.set(|d| {
        d.status = "stopped";
        d.pid = None;
        d.url = None;
    });
    inner.hub.broadcast(&json!({"type": "instanceChanged", "instance": inst.json(), "removed": true}).to_string());
    Some(inst)
}

/// Every instance (project change, shutdown).
pub(super) fn stop_all(inner: &Arc<Inner>) {
    let ids: Vec<String> = inner.instances.map.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
    for id in ids {
        stop(inner, &id);
    }
}

fn close_frame(inner: &Inner, f: FrameId) {
    inner.host.engine.close(f);
    inner.hub.forget(f);
    inner.infos.lock().unwrap_or_else(|e| e.into_inner()).remove(&f);
}

fn idle_loop(w: Weak<Inner>) {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let Some(inner) = w.upgrade() else { return };
        for inst in inner.instances.all() {
            if inst.kind != "base" {
                continue;
            }
            // The idle clock runs only while it is up and has no frames (a slow start is not idleness).
            if inst.state.lock().unwrap_or_else(|e| e.into_inner()).status != "ready" || !inst.frames.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                inst.touch();
                continue;
            }
            let (since, limit) = *inst.idle.lock().unwrap_or_else(|e| e.into_inner());
            if since.elapsed() >= limit {
                stop(&inner, &inst.id);
            }
        }
    }
}

// ───────────────────────────── frames ─────────────────────────────

/// Opens a frame on an instance: `path` (or a full URL) on its dev server; while it is still starting the frame waits on
/// `about:blank` and loads the page once the server is up.
pub(super) fn open_frame(inner: &Arc<Inner>, inst: &Arc<Instance>, url: &str, spec: crate::engine::FrameSpec) -> Result<(FrameId, String), String> {
    let path = path_of(url);
    let base = inst.state.lock().unwrap_or_else(|e| e.into_inner()).url.clone();
    let target = base.as_deref().map(|b| join_url(b, &path)).unwrap_or_else(|| "about:blank".into());
    let id = inner.host.engine.open(crate::engine::FrameSpec { url: target.clone(), ..spec })?;
    inst.touch();
    let mut frames = inst.frames.lock().unwrap_or_else(|e| e.into_inner());
    frames.push(id);
    inst.session.lock().unwrap_or_else(|e| e.into_inner()).set_frames(frames.clone());
    drop(frames);
    if base.is_some() {
        carry_when_loaded(inner, inst);
        Ok((id, target))
    } else {
        // Not yet ready: the frame's info keeps the path, so the Running change knows where to go.
        Ok((id, path))
    }
}

pub(super) fn path_of(url: &str) -> String {
    match url.find("://") {
        Some(i) => url[i + 3..].find('/').map(|j| url[i + 3 + j..].to_string()).unwrap_or_else(|| "/".into()),
        None => url.to_string(),
    }
}

pub(super) fn close_instance_frame(inner: &Inner, f: FrameId) -> bool {
    let Some(inst) = inner.instances.of_frame(f) else { return false };
    let mut frames = inst.frames.lock().unwrap_or_else(|e| e.into_inner());
    frames.retain(|x| *x != f);
    inst.session.lock().unwrap_or_else(|e| e.into_inner()).set_frames(frames.clone());
    drop(frames);
    inst.touch();
    close_frame(inner, f);
    true
}

/// Carried edits go onto the variant's frames once one has loaded the app.
fn carry_when_loaded(inner: &Arc<Inner>, inst: &Arc<Instance>) {
    if inst.carry.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    let (inner, inst) = (inner.clone(), inst.clone());
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(150));
            let frames = inst.frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let loaded: Vec<FrameId> = frames
                .iter()
                .copied()
                .filter(|f| inner.host.engine.query(*f, "location.protocol.startsWith('http')&&document.readyState==='complete'&&document.body.children.length>0".into()).is_ok_and(|v| v == "true"))
                .collect();
            if loaded.is_empty() || loaded.len() < frames.len() {
                continue;
            }
            std::thread::sleep(Duration::from_millis(300));
            let intents = std::mem::take(&mut *inst.carry.lock().unwrap_or_else(|e| e.into_inner()));
            if intents.is_empty() {
                return;
            }
            let r = inst.session.lock().unwrap_or_else(|e| e.into_inner()).apply(&inner.host, intents.clone(), false);
            if let Err(e) = r {
                inst.set(|d| d.message = Some(format!("Some edits could not be moved onto the variant: {e}")));
            }
            announce(&inner, &inst);
            return;
        }
    });
}

/// A variant frame that lost its session's overrides (the page reloaded, or a re-render replaced the element) and waits to
/// get them back: its render stamp at the last look, and how many more looks it gets.
pub(super) struct Lost {
    stamp: u64,
    tries: u32,
}

/// Puts each instance session's overrides back on frames whose page no longer carries them. A fresh dev server
/// reloads its pages on its own (Vite, once it has optimised the dependencies it found on the first load), often right
/// after the moved edits were applied: without this the variant's frames go back to the saved look while the edits stay
/// pending, and Save then compares the written value with what the page showed without them. A frame gets its
/// overrides once its render stamp held still for a tick, and again until every override found its element (a page
/// that is still rendering answers "missing"). Skipped while the instance saves.
pub(super) fn maintain(inner: &Arc<Inner>, lost: &mut HashMap<FrameId, Lost>) {
    let all = inner.instances.all();
    lost.retain(|f, _| all.iter().any(|i| i.frames.lock().unwrap_or_else(|e| e.into_inner()).contains(f)));
    for inst in all {
        let frames = inst.frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if frames.is_empty() || inst.committing.load(Ordering::SeqCst) {
            continue;
        }
        let mut s = inst.session.lock().unwrap_or_else(|e| e.into_inner());
        for f in s.maintain(&inner.host) {
            lost.entry(f).or_insert(Lost { stamp: u64::MAX, tries: 40 });
        }
        let mut ready = Vec::new();
        for f in &frames {
            let Some(l) = lost.get_mut(f) else { continue };
            let now = crate::host::FrameHost::generation(&inner.host, *f).unwrap_or(0);
            if now == l.stamp {
                ready.push(*f);
            }
            l.stamp = now;
        }
        if ready.is_empty() {
            continue;
        }
        let report = s.reapply(&inner.host, &ready).unwrap_or_default();
        for f in ready {
            let missing = report.frames.iter().find(|r| r.0 == f).map_or(0, |r| r.2);
            let done = lost.get_mut(&f).is_none_or(|l| {
                l.tries = l.tries.saturating_sub(1);
                missing == 0 || l.tries == 0
            });
            if done {
                lost.remove(&f);
            }
        }
    }
}

// ───────────────────────────── variants ─────────────────────────────

/// Makes `variant/<slug>` from HEAD, moves the user's unsaved edits onto it, and starts it.
pub(super) fn create_variant(inner: &Arc<Inner>, name: &str) -> Result<Arc<Instance>, String> {
    let root = project_root(inner).ok_or("Open a project first.")?;
    if !is_repo(&root) {
        return Err("Variants need the project to be a git repository.".into());
    }
    let head = git(&root, &["rev-parse", "HEAD"]).map_err(|_| "The repository has no commit yet, so a variant has nothing to start from.".to_string())?;
    let base_slug = slug(name);
    let mut s = base_slug.clone();
    let mut n = 2;
    while git(&root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/variant/{s}")]).is_ok() {
        s = format!("{base_slug}-{n}");
        n += 1;
    }
    let branch = format!("variant/{s}");
    let dir = worktree_dir(inner, &root, &branch);
    remove_worktree(&root, &dir);
    if let Some(p) = dir.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    git(&root, &["worktree", "add", "-b", &branch, &dir.to_string_lossy(), &head]).map_err(|e| format!("Space could not make {branch}: {e}"))?;
    let _ = git(&root, &["config", &format!("branch.{branch}.spaceFrom"), &head]);
    let _ = git(&root, &["config", &format!("branch.{branch}.spaceName"), name.trim()]);
    let inst = new_instance(branch.clone(), "variant", branch.clone(), branch, name.trim().to_string(), dir, root, head, Duration::MAX);
    // The unsaved edits move: off the user's frames, onto the variant's once they load.
    let intents: Vec<EditIntent> = {
        let mut sess = inner.session.lock().unwrap_or_else(|e| e.into_inner());
        let intents: Vec<EditIntent> = sess.pending().into_iter().map(|c| c.intent).collect();
        if !intents.is_empty() {
            let _ = sess.clear(&inner.host);
        }
        intents
    };
    *inst.carry.lock().unwrap_or_else(|e| e.into_inner()) = intents;
    launch(inner, &inst);
    Ok(inst)
}

/// A parked variant comes back: a worktree on its branch and a dev server.
pub(super) fn open_variant(inner: &Arc<Inner>, branch: &str) -> Result<Arc<Instance>, String> {
    if let Some(i) = inner.instances.get(branch) {
        return Ok(i);
    }
    let root = project_root(inner).ok_or("Open a project first.")?;
    if git(&root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_err() || !branch.starts_with("variant/") {
        return Err(format!("There is no variant branch {branch}."));
    }
    let dir = worktree_dir(inner, &root, branch);
    remove_worktree(&root, &dir);
    if let Some(p) = dir.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    git(&root, &["worktree", "add", &dir.to_string_lossy(), branch]).map_err(|e| format!("Space could not open {branch}: {e}"))?;
    let from = git(&root, &["config", "--get", &format!("branch.{branch}.spaceFrom")]).unwrap_or_default();
    let name = git(&root, &["config", "--get", &format!("branch.{branch}.spaceName")]).unwrap_or_else(|_| branch.trim_start_matches("variant/").to_string());
    let inst = new_instance(branch.to_string(), "variant", branch.to_string(), branch.to_string(), name, dir, root, from, Duration::MAX);
    launch(inner, &inst);
    Ok(inst)
}

/// Keep: the variant's committed changes (from where it was made to its branch tip) are applied to the user's working tree
/// with `git apply --3way` (no commit, no branch change). Unsaved edits in the variant must be saved first. The variant is
/// then parked.
pub(super) fn keep(inner: &Arc<Inner>, branch: &str) -> Result<Vec<String>, String> {
    let root = project_root(inner).ok_or("Open a project first.")?;
    if let Some(i) = inner.instances.get(branch) {
        if !i.session.lock().unwrap_or_else(|e| e.into_inner()).pending().is_empty() {
            return Err("Save the variant's edits first: Keep brings what is saved on the variant.".into());
        }
    }
    let from = git(&root, &["config", "--get", &format!("branch.{branch}.spaceFrom")]).map_err(|_| format!("Space does not know where {branch} started."))?;
    let range = format!("{from}..refs/heads/{branch}");
    let files: Vec<String> = git(&root, &["diff", "--name-only", &range])?.lines().map(str::to_string).filter(|l| !l.is_empty()).collect();
    if files.is_empty() {
        return Err("The variant has no saved changes to keep.".into());
    }
    let patch = git(&root, &["diff", "--binary", &range])?;
    git_stdin(&root, &["apply", "--3way", "--whitespace=nowarn", "-"], format!("{patch}\n").as_bytes()).map_err(|e| format!("The variant's changes do not apply to your files: {e}"))?;
    // `--3way` stages what it applied; give the index back so nothing looks staged that the user did not stage.
    let mut args = vec!["reset", "--quiet", "--"];
    args.extend(files.iter().map(String::as_str));
    let _ = git(&root, &args);
    stop(inner, branch);
    Ok(files)
}

pub(super) fn park(inner: &Arc<Inner>, branch: &str) {
    stop(inner, branch);
}

pub(super) fn discard(inner: &Arc<Inner>, branch: &str) -> Result<(), String> {
    if !branch.starts_with("variant/") {
        return Err("Only variant branches can be discarded here.".into());
    }
    let root = project_root(inner).ok_or("Open a project first.")?;
    stop(inner, branch);
    let _ = git(&root, &["worktree", "prune"]);
    git(&root, &["branch", "-D", branch]).map_err(|e| format!("Space could not delete {branch}: {e}"))?;
    let _ = git(&root, &["config", "--remove-section", &format!("branch.{branch}")]);
    Ok(())
}

/// After Save in a variant: commit what was written, on the variant branch, in its worktree, as the user (git's own identity).
pub(super) fn commit_saved(inst: &Instance, written: &[PathBuf], summary: &str) -> Result<Option<String>, String> {
    if written.is_empty() {
        return Ok(None);
    }
    let mut args = vec!["add".to_string(), "--".to_string()];
    args.extend(written.iter().map(|p| p.strip_prefix(&inst.dir).unwrap_or(p).to_string_lossy().into_owned()));
    git(&inst.dir, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    let msg = format!("{} ({})", summary.trim_end_matches('.'), inst.name);
    git(&inst.dir, &["commit", "--quiet", "--no-verify", "-m", &msg])?;
    Ok(git(&inst.dir, &["rev-parse", "--short", "HEAD"]).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_copy_gets_its_own_port_for_known_tools_only() {
        let dir = std::env::temp_dir().join(format!("space-own-port-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), r#"{"scripts":{"dev":"bunx --bun vite"}}"#).unwrap();
        let c = own_port(&dir, "npm run dev");
        assert!(c.starts_with("npm run dev -- --port ") && c.ends_with(" --strictPort"), "{c}");
        assert!(own_port(&dir, "bun run dev").starts_with("bun run dev --port "));
        std::fs::write(dir.join("package.json"), r#"{"scripts":{"dev":"python3 serve.py"}}"#).unwrap();
        assert_eq!(own_port(&dir, "npm run dev"), "npm run dev");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(slug("Dense cards!"), "dense-cards");
        assert_eq!(slug("  "), "variant");
    }
}
