//! Workspaces on real git (docs/plans/studio/model.md): a project is a repository folder, a
//! workspace is one branch in its own git worktree with its own dev server, and the buttons
//! (Start work, Save, Share, Sign off, Update from main, Pull, Park, Resume, Open locally,
//! Discard) are methods of [`Manager`]. Everything shown about a workspace is read from git when
//! asked; Studio itself remembers only the project list, each workspace's title, ticket and
//! parked flag, and the last known pull request.
//!
//! Git runs as the `git` program and GitHub through the `gh` program, so nothing here needs a
//! token of its own. Every method blocks until done: call them off the main thread.

pub(crate) mod devserver;
pub(crate) mod git;
mod project;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use devserver::{DevServers, Launch, ListenerSlot};
use git::Tools;
use project::{ProjectMeta, Store, WorkspaceMeta};

/// The id of the base workspace of every project: the project's own folder, on its default
/// branch. Addresses call it `main` whatever the branch is named.
pub const BASE_WORKSPACE: &str = "main";

// ───────────────────────────── records ─────────────────────────────

/// One app repository opened in Studio.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Project {
    /// Stable id, used in addresses (`#/p/<id>/...`): the folder's name as a slug.
    pub id: String,
    /// The folder's name.
    pub name: String,
    /// The project's folder: the repository's main checkout. It is the base workspace.
    pub path: String,
    /// The default branch (`main`): what workspaces start from and are compared with.
    pub base_branch: String,
    /// `owner/name` when `origin` is a GitHub repository.
    pub github: Option<String>,
    /// The URL of `origin`, when the repository has one.
    pub remote_url: Option<String>,
    /// From the lockfile in the folder. None when there is no `package.json`.
    pub package_manager: Option<PackageManager>,
    /// The command dev servers are started with (`{port}` stands for the port). The custom one
    /// when set, else the `dev` script through the package manager. None: no dev server.
    pub dev_command: Option<String>,
    /// The command set with `set_dev_command`, if any.
    pub custom_dev_command: Option<String>,
    /// The workspace that was open last (`select_workspace`); `main` at first.
    pub current_workspace: String,
}

/// A JavaScript package manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum PackageManager {
    Bun,
    Pnpm,
    Yarn,
    Npm,
}

/// What a workspace is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum WorkspaceKind {
    /// The project's folder on its default branch. Look, click through and test; do not edit.
    Base,
    /// Work on a ticket (`studio/<ticket>-<title>`). A ticket has at most one.
    Ticket,
    /// Work without a ticket (`studio/<title>`).
    Scratch,
    /// An alternative of something in a parent workspace (`variant/<title>`), on a branch off
    /// the parent's branch.
    Variant,
}

/// Whether a workspace has its worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum WorkspaceStatus {
    /// Checked out in its worktree.
    Active,
    /// Branch kept, worktree and dev server freed. `resume` brings them back.
    Parked,
}

/// One workspace with its state as git has it now.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Workspace {
    /// Unique in the project, used in addresses: `main`, a ticket key in lower case
    /// (`acme-151`) or the branch's last part (`pricing-polish`).
    pub id: String,
    /// The project's id.
    pub project: String,
    pub kind: WorkspaceKind,
    /// What the work is called. For base: the branch name.
    pub title: String,
    /// The ticket key (`ACME-151`), when the work belongs to one.
    pub ticket: Option<String>,
    /// For a variant: the id of the workspace it is an alternative of.
    pub parent: Option<String>,
    /// The git branch. Show it as detail, never as the label.
    pub branch: String,
    /// The branch this one started from and is compared with: the project's base branch, or
    /// the parent's branch for a variant.
    pub base: String,
    pub status: WorkspaceStatus,
    /// True for base: an edit there should call `start_work` with `carry_base_edits`.
    pub read_only: bool,
    /// True for the workspace `select_workspace` chose last.
    pub current: bool,
    /// The folder to open in an editor ("Open locally"). None while parked.
    pub path: Option<String>,
    /// The branch's newest commit, as a short id.
    pub head: Option<String>,
    /// Commits on this branch that base does not have.
    pub ahead: u32,
    /// Commits base has gained since this branch last met it: "Update from main" is due.
    pub behind: u32,
    /// Whether the branch is on GitHub (it is from the first Save).
    pub published: bool,
    /// Saved commits that are not on GitHub yet.
    pub unpushed: u32,
    /// Commits a teammate pushed to this branch that are not here yet: "Pull" is due.
    pub incoming: u32,
    /// Unsaved changes: files that differ from the last commit. Empty while parked.
    pub changed_files: Vec<ChangedFile>,
    /// True while an Update from main or a Pull is stopped on conflicts: finish it with
    /// `resolve_conflict` and `continue_update`, or `abort_update`.
    pub update_in_progress: bool,
    /// The files still in conflict while `update_in_progress`.
    pub conflicts: Vec<Conflict>,
    /// The pull request, as GitHub described it at the last `refresh`, `share` or `sign_off`.
    pub pull_request: Option<PullRequest>,
    /// The workspace's dev server.
    pub dev_server: DevServer,
    /// When the workspace was created, in seconds since 1970. 0 for base.
    pub created_at: u64,
}

/// How a file differs from the last commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ChangeStatus {
    /// A new file.
    Added,
    Modified,
    Deleted,
    /// Moved or renamed; `old_path` says from where.
    Renamed,
    /// Both sides of an update changed it and it is not resolved yet.
    Conflicted,
}

/// One unsaved file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ChangedFile {
    /// Relative to the workspace's folder.
    pub path: String,
    pub status: ChangeStatus,
    /// For a renamed file: its path before.
    pub old_path: Option<String>,
}

/// Where a pull request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum PullRequestState {
    Open,
    Merged,
    Closed,
}

/// The pull request's checks, rolled into one answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ChecksState {
    /// The pull request has no checks.
    None,
    Pending,
    Pass,
    Fail,
}

/// The pull request's reviews, rolled into one answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ReviewState {
    None,
    /// A review is required and not given yet.
    Requested,
    Approved,
    ChangesRequested,
}

/// A workspace shared for review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct PullRequest {
    pub number: u32,
    /// The pull request's page on GitHub.
    pub url: String,
    pub title: String,
    pub state: PullRequestState,
    pub draft: bool,
    pub checks: ChecksState,
    pub review: ReviewState,
}

/// What a dev server is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum DevServerStatus {
    /// Not running: never started, or stopped on request.
    #[default]
    Stopped,
    /// Installing dependencies (`node_modules` was missing).
    Installing,
    /// The command runs; its port does not accept connections yet.
    Starting,
    /// The port accepts connections: `url` can be opened.
    Running,
    /// It could not start, or stopped by itself. `message` says why; the output has the rest.
    Failed,
}

/// A workspace's dev server.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct DevServer {
    pub status: DevServerStatus,
    /// The port it was given, once it has one.
    pub port: Option<u16>,
    /// `http://localhost:<port>/` while starting or running.
    pub url: Option<String>,
    /// The process id of the command's shell (it leads the process group).
    pub pid: Option<u32>,
    /// Why it failed, or what it is installing.
    pub message: Option<String>,
    /// The command as it was run.
    pub command: Option<String>,
}

/// How the two sides of an update disagree about a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ConflictKind {
    /// Both changed the same lines.
    BothChanged,
    /// Both added a file with this name, with different content.
    BothAdded,
    /// You deleted the file; the other side changed it.
    DeletedByYou,
    /// The other side deleted the file; you changed it.
    DeletedByThem,
    /// Anything else git reports as unmerged.
    Other,
}

/// One file an update could not bring together by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Conflict {
    /// Relative to the workspace's folder.
    pub path: String,
    pub kind: ConflictKind,
    /// The conflict in plain words, ready to show: "Both main and this workspace changed
    /// src/pricing.tsx in the same place."
    pub description: String,
    /// How many places in the file disagree (0 when the conflict is about the whole file).
    pub places: u32,
}

/// Which side of a conflict wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum Resolution {
    /// The file as this workspace had it.
    KeepMine,
    /// The file as the other side (main, or the teammate) has it.
    TakeTheirs,
    /// The file as it is in the folder now: someone (a person or an agent) edited it and
    /// removed the conflict markers.
    AsEdited,
}

/// How an Update from main, a Pull, or their continuation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum UpdateOutcome {
    /// There was nothing to bring in.
    UpToDate,
    /// The other side's commits are in this workspace now.
    Updated,
    /// Stopped: some files need a decision. The workspace is `update_in_progress`.
    Conflicts,
}

/// The result of `update_from_base`, `pull` and `continue_update`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct UpdateResult {
    pub outcome: UpdateOutcome,
    /// How many commits came (or would come) from the other side.
    pub commits: u32,
    /// The files to decide about, when `outcome` is `Conflicts`.
    pub conflicts: Vec<Conflict>,
    /// Whether the updated branch was pushed again (a branch that is on GitHub is, so its pull
    /// request follows).
    pub pushed: bool,
}

/// What happened to the push part of a Save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum PushOutcome {
    /// The branch's commits are on GitHub.
    Pushed,
    /// GitHub already had everything.
    UpToDate,
    /// The repository has no `origin`: the commit is local only.
    NoRemote,
    /// A teammate pushed to this branch: Pull first, then Save again.
    PullFirst,
    /// The push failed (offline, no permission); `push_message` says why. The commit is safe
    /// locally and the next Save tries again.
    Failed,
}

/// The result of `save`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct SaveResult {
    /// The new commit's short id. None when there was nothing to commit.
    pub commit: Option<String>,
    /// The commit's message (the given one, or the one written for you).
    pub message: Option<String>,
    /// How many files the commit changed.
    pub files: u32,
    pub push: PushOutcome,
    /// Why the push did not happen, in plain words, when it did not.
    pub push_message: Option<String>,
}

/// What `start_work` needs.
#[derive(Clone, Debug, Default)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct StartWork {
    /// What the work is called; the branch name is made from it.
    pub title: String,
    /// The ticket key (`ACME-151`), for work on a ticket.
    pub ticket: Option<String>,
    /// For a variant: the id of the workspace to branch from.
    pub parent: Option<String>,
    /// "Start a branch for this change?": moves the unsaved changes in the project's folder
    /// (base) into the new workspace, so base is clean again and the edit is not lost.
    pub carry_base_edits: bool,
    /// Also start the workspace's dev server.
    pub start_dev_server: bool,
}

/// What to do with unsaved changes when parking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum UnsavedChoice {
    /// Refuse with `UnsavedChanges` when there are any, so the UI can ask.
    Ask,
    /// Save them first (commit and push).
    Save,
    /// Throw them away.
    Discard,
}

/// The result of `refresh`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RefreshResult {
    pub workspaces: Vec<Workspace>,
    /// What could not be refreshed, in plain words (offline, `gh` missing or signed out).
    /// The workspaces are still listed, with what is known locally.
    pub problems: Vec<String>,
}

// ───────────────────────────── errors ─────────────────────────────

/// Why an operation did not happen. `message` is always a sentence a person can read.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Error))]
pub enum WorkspaceError {
    /// No such project, workspace or branch.
    NotFound { message: String },
    /// The folder is not a git repository.
    NotARepository { message: String },
    /// The project is already open, or the ticket already has a workspace.
    AlreadyExists { message: String },
    /// The operation needs a workspace of its own; base is read-only.
    BaseIsReadOnly { message: String },
    /// The workspace is parked: resume it first.
    Parked { message: String },
    /// There are unsaved changes: save or discard them first. `count` files.
    UnsavedChanges { message: String, count: u32 },
    /// Work would be lost or a warning would be skipped: ask the person, then call again
    /// with `confirm`. `unsaved` files and `unpushed` commits would go.
    ConfirmationNeeded { message: String, unsaved: u32, unpushed: u32 },
    /// An update is stopped on these files: resolve them, or abort the update.
    Conflicts { message: String, files: Vec<String> },
    /// A teammate pushed to this branch: pull first. `incoming` commits.
    PullFirst { message: String, incoming: u32 },
    /// The repository has no `origin` to push to.
    NoRemote { message: String },
    /// The workspace has no open pull request.
    NoPullRequest { message: String },
    /// The GitHub CLI (`gh`) is not installed or not signed in.
    GitHubUnavailable { message: String },
    /// GitHub refused (the message is `gh`'s own).
    GitHub { message: String },
    /// git refused (the message is git's own).
    Git { message: String },
    /// The dev server cannot run (no dev command).
    DevServer { message: String },
    /// Studio could not read or write its own files.
    Storage { message: String },
    /// The request makes no sense as given (an empty title, a variant without a parent).
    Invalid { message: String },
}

impl WorkspaceError {
    /// The sentence to show.
    pub fn message(&self) -> &str {
        match self {
            WorkspaceError::NotFound { message }
            | WorkspaceError::NotARepository { message }
            | WorkspaceError::AlreadyExists { message }
            | WorkspaceError::BaseIsReadOnly { message }
            | WorkspaceError::Parked { message }
            | WorkspaceError::UnsavedChanges { message, .. }
            | WorkspaceError::ConfirmationNeeded { message, .. }
            | WorkspaceError::Conflicts { message, .. }
            | WorkspaceError::PullFirst { message, .. }
            | WorkspaceError::NoRemote { message }
            | WorkspaceError::NoPullRequest { message }
            | WorkspaceError::GitHubUnavailable { message }
            | WorkspaceError::GitHub { message }
            | WorkspaceError::Git { message }
            | WorkspaceError::DevServer { message }
            | WorkspaceError::Storage { message }
            | WorkspaceError::Invalid { message } => message,
        }
    }
}

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for WorkspaceError {}

type Result<T> = std::result::Result<T, WorkspaceError>;

// ───────────────────────────── listener ─────────────────────────────

/// Told when something changes without being asked for. Called on background threads of the
/// core: hop to the main thread before touching views, and do not call back into `Workspaces`
/// from inside a callback (do it after hopping).
#[cfg_attr(target_os = "macos", uniffi::export(with_foreign))]
pub trait WorkspaceListener: Send + Sync {
    /// The project list changed (opened, cloned, removed, settings).
    fn projects_changed(&self);
    /// A project's workspaces changed (started, saved, parked, updated, ...): list them again.
    fn workspaces_changed(&self, project: String);
    /// A dev server changed state; `server` is its new state.
    fn dev_server_changed(&self, project: String, workspace: String, server: DevServer);
    /// A dev server (or the install before it) printed these lines, oldest first. Sent at
    /// most ten times a second per server.
    fn dev_server_output(&self, project: String, workspace: String, lines: Vec<String>);
    /// A step of a long operation started ("Fetching from GitHub", "Pushing"). `workspace` is
    /// empty for project-wide steps. For a status line; the operation's own return value says
    /// how it ended.
    fn progress(&self, project: String, workspace: String, step: String);
}

// ───────────────────────────── the manager ─────────────────────────────

/// Where Studio keeps things and which programs it runs. `Default` is the real app.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Holds `studio.json`, `worktrees/` and `projects/` (clones). Default:
    /// `~/Library/Application Support/PyroStudio`.
    pub data_dir: Option<PathBuf>,
    /// The git program. Default `git`.
    pub git: Option<String>,
    /// The GitHub CLI. Default `gh`.
    pub gh: Option<String>,
}

/// Projects, workspaces and dev servers. One per app.
pub struct Manager {
    data_dir: PathBuf,
    tools: Tools,
    store: Mutex<Store>,
    listeners: ListenerSlot,
    servers: DevServers,
    /// Extra environment per workspace (`project/workspace`) the dev server starts with.
    dev_env: Mutex<std::collections::BTreeMap<String, Vec<(String, String)>>>,
}

/// A workspace an operation works on: its project, its record (None for base) and its folder.
struct Target {
    project: ProjectMeta,
    meta: Option<WorkspaceMeta>,
    dir: PathBuf,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn invalid(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::Invalid { message: message.into() }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

impl Manager {
    pub fn new(options: Options) -> Manager {
        let data_dir = options.data_dir.unwrap_or_else(project::default_data_dir);
        let listeners: ListenerSlot = Arc::new(RwLock::new(None));
        Manager {
            store: Mutex::new(Store::load(&data_dir.join("studio.json"))),
            tools: Tools { git: options.git.unwrap_or_else(|| "git".into()), gh: options.gh.unwrap_or_else(|| "gh".into()), path: git::tool_path() },
            servers: DevServers::new(listeners.clone()),
            dev_env: Mutex::default(),
            listeners,
            data_dir,
        }
    }

    /// Who hears about changes. None: nobody.
    pub fn set_listener(&self, listener: Option<Arc<dyn WorkspaceListener>>) {
        *self.listeners.write().unwrap_or_else(|e| e.into_inner()) = listener;
    }

    /// Where Studio keeps its files.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn listener(&self) -> Option<Arc<dyn WorkspaceListener>> {
        self.listeners.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn changed(&self, project: &str) {
        if let Some(l) = self.listener() {
            l.workspaces_changed(project.to_string());
        }
    }

    fn progress(&self, project: &str, workspace: &str, step: &str) {
        if let Some(l) = self.listener() {
            l.progress(project.to_string(), workspace.to_string(), step.to_string());
        }
    }

    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes what is remembered and writes it to disk.
    fn update<T>(&self, change: impl FnOnce(&mut Store) -> T) -> Result<T> {
        let mut store = self.store();
        let out = change(&mut store);
        store.save(&self.data_dir.join("studio.json"))?;
        Ok(out)
    }

    fn worktree_dir(&self, project: &str, workspace: &str) -> PathBuf {
        self.data_dir.join("worktrees").join(project).join(workspace)
    }

    fn project_meta(&self, id: &str) -> Result<ProjectMeta> {
        self.store().projects.iter().find(|p| p.id == id).cloned().ok_or_else(|| WorkspaceError::NotFound { message: format!("There is no project \"{id}\".") })
    }

    fn metas(&self, project: &str) -> Vec<WorkspaceMeta> {
        self.store().workspaces.iter().filter(|w| w.project == project).cloned().collect()
    }

    /// Any workspace, base included, parked or not.
    fn target(&self, project: &str, workspace: &str) -> Result<Target> {
        let project = self.project_meta(project)?;
        if workspace == BASE_WORKSPACE {
            let dir = PathBuf::from(&project.path);
            return Ok(Target { project, meta: None, dir });
        }
        let meta = self.store().workspaces.iter().find(|w| w.project == project.id && w.id == workspace).cloned();
        let meta = meta.ok_or_else(|| WorkspaceError::NotFound { message: format!("There is no workspace \"{workspace}\" in {}.", project.name) })?;
        let dir = self.worktree_dir(&project.id, &meta.id);
        Ok(Target { project, meta: Some(meta), dir })
    }

    /// A workspace of its own (not base) that is checked out.
    fn live(&self, project: &str, workspace: &str) -> Result<(ProjectMeta, WorkspaceMeta, PathBuf)> {
        let t = self.target(project, workspace)?;
        let Some(meta) = t.meta else {
            return Err(WorkspaceError::BaseIsReadOnly { message: format!("{} is read-only. Start work to get a workspace you can change.", t.project.base_branch) });
        };
        if meta.parked || !t.dir.exists() {
            return Err(WorkspaceError::Parked { message: format!("\"{}\" is parked. Resume it first.", meta.title) });
        }
        Ok((t.project, meta, t.dir))
    }

    /// What a workspace's branch is compared with: the parent's branch for a variant, else
    /// base as GitHub has it (as it is locally when there is no remote).
    fn base_ref(&self, project: &ProjectMeta, meta: &WorkspaceMeta) -> (String, String) {
        let dir = Path::new(&project.path);
        if let Some(parent) = meta.parent.as_deref().filter(|p| *p != BASE_WORKSPACE) {
            if let Some(parent) = self.store().workspaces.iter().find(|w| w.project == project.id && w.id == parent) {
                return (parent.branch.clone(), parent.branch.clone());
            }
        }
        let remote = format!("origin/{}", project.base_branch);
        if self.tools.ref_exists(dir, &format!("refs/remotes/{remote}")) {
            (project.base_branch.clone(), remote)
        } else {
            (project.base_branch.clone(), project.base_branch.clone())
        }
    }

    // ───────────────────────────── projects ─────────────────────────────

    fn describe_project(&self, meta: &ProjectMeta) -> Project {
        let dir = Path::new(&meta.path);
        let remote_url = self.tools.git(dir, &["remote", "get-url", "origin"]).ok();
        Project {
            id: meta.id.clone(),
            name: meta.name.clone(),
            path: meta.path.clone(),
            base_branch: meta.base_branch.clone(),
            github: remote_url.as_deref().and_then(git::github_repo),
            remote_url,
            package_manager: project::detect_package_manager(dir),
            dev_command: project::dev_command(dir, meta.dev_command.as_deref()),
            custom_dev_command: meta.dev_command.clone(),
            current_workspace: meta.current_workspace.clone().unwrap_or_else(|| BASE_WORKSPACE.into()),
        }
    }

    /// Opens the project in `folder`, which must be inside a git repository (its top folder is
    /// what opens). Opening a folder that is already a project returns that project.
    pub fn open_project(&self, folder: String) -> Result<Project> {
        let given = PathBuf::from(&folder);
        if !given.is_dir() {
            return Err(WorkspaceError::NotFound { message: format!("There is no folder {folder}.") });
        }
        let top = self
            .tools
            .git(&given, &["rev-parse", "--show-toplevel"])
            .map_err(|_| WorkspaceError::NotARepository { message: format!("{folder} is not a git repository. Studio works on a repository: run `git init` there, or clone the project from GitHub.") })?;
        if let Some(existing) = self.store().projects.iter().find(|p| p.path == top).cloned() {
            return Ok(self.describe_project(&existing));
        }
        let top_dir = PathBuf::from(&top);
        let name = top_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
        let base_branch = project::detect_base_branch(&self.tools, &top_dir);
        let meta = self.update(|store| {
            let mut id = project::slug(&name);
            if id.is_empty() {
                id = "project".into();
            }
            let first = id.clone();
            let mut n = 2;
            while store.projects.iter().any(|p| p.id == id) {
                id = format!("{first}-{n}");
                n += 1;
            }
            let meta = ProjectMeta { id, name, path: top, base_branch, dev_command: None, current_workspace: None, added_at: now() };
            store.projects.push(meta.clone());
            meta
        })?;
        if let Some(l) = self.listener() {
            l.projects_changed();
        }
        Ok(self.describe_project(&meta))
    }

    /// Clones a GitHub repository (`owner/name` or a URL) with `gh repo clone` and opens it.
    /// `into` is the folder to clone into (the clone becomes `<into>/<name>`); default
    /// `<data dir>/projects`. Needs `gh` installed and signed in.
    pub fn clone_project(&self, repo: String, into: Option<String>) -> Result<Project> {
        let name = repo.trim_end_matches('/').trim_end_matches(".git").rsplit(['/', ':']).next().unwrap_or("").to_string();
        if name.is_empty() {
            return Err(invalid(format!("\"{repo}\" does not name a repository. Use owner/name or a GitHub URL.")));
        }
        let parent = into.map(PathBuf::from).unwrap_or_else(|| self.data_dir.join("projects"));
        std::fs::create_dir_all(&parent).map_err(|e| WorkspaceError::Storage { message: format!("Could not create {}: {e}", parent.display()) })?;
        let dest = parent.join(&name);
        if dest.exists() {
            return Err(WorkspaceError::AlreadyExists { message: format!("{} already exists. Open that folder instead.", dest.display()) });
        }
        self.progress("", "", &format!("Cloning {repo}"));
        self.tools.gh(&parent, &["repo", "clone", &repo, &dest.to_string_lossy()])?;
        self.open_project(dest.to_string_lossy().into_owned())
    }

    /// Every project, in the order they were added.
    pub fn list_projects(&self) -> Vec<Project> {
        let metas = self.store().projects.clone();
        metas.iter().map(|m| self.describe_project(m)).collect()
    }

    /// One project.
    pub fn project(&self, id: String) -> Result<Project> {
        Ok(self.describe_project(&self.project_meta(&id)?))
    }

    /// Takes a project off the list and stops its dev servers. The folder, its branches and
    /// its worktrees stay on disk: opening the folder again finds the branches, not the
    /// workspaces.
    pub fn remove_project(&self, id: String) -> Result<()> {
        self.project_meta(&id)?;
        self.servers.stop_all(Some(&id));
        self.update(|store| {
            store.projects.retain(|p| p.id != id);
            store.workspaces.retain(|w| w.project != id);
        })?;
        if let Some(l) = self.listener() {
            l.projects_changed();
        }
        Ok(())
    }

    /// Sets the command dev servers start with, for projects whose `dev` script is not it.
    /// `{port}` is replaced by the port, which is also in the `PORT` variable. None goes back
    /// to the detected command. Running servers keep their command until restarted.
    pub fn set_dev_command(&self, id: String, command: Option<String>) -> Result<Project> {
        self.project_meta(&id)?;
        self.update(|store| {
            if let Some(p) = store.projects.iter_mut().find(|p| p.id == id) {
                p.dev_command = command.filter(|c| !c.trim().is_empty());
            }
        })?;
        if let Some(l) = self.listener() {
            l.projects_changed();
        }
        self.project(id)
    }

    // ───────────────────────────── reading workspaces ─────────────────────────────

    fn conflicts_in(&self, dir: &Path, theirs: &str) -> Vec<Conflict> {
        let out = self.tools.git_try(dir, &["status", "--porcelain=v1", "-z"]);
        let mut conflicts = Vec::new();
        let mut parts = out.stdout.split('\0');
        while let Some(entry) = parts.next() {
            if entry.len() < 4 {
                continue;
            }
            let code = &entry[..2];
            if code.starts_with('R') || code.starts_with('C') {
                parts.next();
            }
            let path = entry[3..].to_string();
            let (kind, description) = match code {
                "UU" => (ConflictKind::BothChanged, String::new()),
                "AA" => (ConflictKind::BothAdded, format!("Both {theirs} and this workspace added {path}, with different content.")),
                "DU" => (ConflictKind::DeletedByYou, format!("This workspace deleted {path}, and {theirs} changed it.")),
                "UD" => (ConflictKind::DeletedByThem, format!("{theirs} deleted {path}, and this workspace changed it.")),
                "AU" | "UA" | "DD" => (ConflictKind::Other, format!("{theirs} and this workspace moved or removed {path} in different ways.")),
                _ => continue,
            };
            let places = std::fs::read(dir.join(&path)).map(|bytes| bytes.split(|b| *b == b'\n').filter(|line| line.starts_with(b"<<<<<<< ")).count() as u32).unwrap_or(0);
            let description = if kind == ConflictKind::BothChanged {
                let place = if places > 1 { format!("the same {places} places") } else { "the same place".into() };
                format!("Both {theirs} and this workspace changed {path} in {place}.")
            } else {
                let mut d = description;
                if let Some(first) = d.get(..1) {
                    d = first.to_uppercase() + &d[1..];
                }
                d
            };
            conflicts.push(Conflict { path, kind, description, places });
        }
        conflicts
    }

    /// What the other side of a stopped update is called.
    fn their_name(&self, project: &ProjectMeta, meta: &WorkspaceMeta, dir: &Path) -> String {
        let merge_head = self.tools.git(dir, &["rev-parse", "MERGE_HEAD"]).unwrap_or_default();
        let own_remote = self.tools.git(dir, &["rev-parse", &format!("refs/remotes/origin/{}", meta.branch)]).unwrap_or_default();
        if !merge_head.is_empty() && merge_head == own_remote {
            "a teammate".into()
        } else {
            self.base_ref(project, meta).0
        }
    }

    fn describe(&self, project: &ProjectMeta, meta: Option<&WorkspaceMeta>) -> Workspace {
        let root = Path::new(&project.path);
        let current = project.current_workspace.as_deref().unwrap_or(BASE_WORKSPACE);
        let Some(meta) = meta else {
            let branch = self.tools.git(root, &["symbolic-ref", "--short", "HEAD"]).unwrap_or_else(|_| project.base_branch.clone());
            let remote = format!("origin/{branch}");
            let published = self.tools.ref_exists(root, &format!("refs/remotes/{remote}"));
            let (unpushed, incoming) = if published { self.tools.ahead_behind(root, "HEAD", &remote) } else { (0, 0) };
            return Workspace {
                id: BASE_WORKSPACE.into(),
                project: project.id.clone(),
                kind: WorkspaceKind::Base,
                title: branch.clone(),
                ticket: None,
                parent: None,
                base: project.base_branch.clone(),
                status: WorkspaceStatus::Active,
                read_only: true,
                current: current == BASE_WORKSPACE,
                path: Some(project.path.clone()),
                head: self.tools.git(root, &["rev-parse", "--short", "HEAD"]).ok(),
                ahead: 0,
                behind: incoming,
                published,
                unpushed,
                incoming,
                changed_files: self.tools.status(root),
                update_in_progress: self.tools.merging(root),
                conflicts: Vec::new(),
                pull_request: None,
                dev_server: self.servers.state(&project.id, BASE_WORKSPACE),
                created_at: 0,
                branch,
            };
        };
        let dir = self.worktree_dir(&project.id, &meta.id);
        let active = !meta.parked && dir.exists();
        let (base, base_ref) = self.base_ref(project, meta);
        let (ahead, behind) = self.tools.ahead_behind(root, &meta.branch, &base_ref);
        let remote = format!("origin/{}", meta.branch);
        let published = self.tools.ref_exists(root, &format!("refs/remotes/{remote}"));
        let (unpushed, incoming) = if published { self.tools.ahead_behind(root, &meta.branch, &remote) } else { (ahead, 0) };
        let update_in_progress = active && self.tools.merging(&dir);
        Workspace {
            id: meta.id.clone(),
            project: project.id.clone(),
            kind: meta.kind,
            title: meta.title.clone(),
            ticket: meta.ticket.clone(),
            parent: meta.parent.clone(),
            branch: meta.branch.clone(),
            base,
            status: if active { WorkspaceStatus::Active } else { WorkspaceStatus::Parked },
            read_only: false,
            current: current == meta.id,
            path: active.then(|| dir.to_string_lossy().into_owned()),
            head: self.tools.git(root, &["rev-parse", "--short", &meta.branch]).ok(),
            ahead,
            behind,
            published,
            unpushed,
            incoming,
            changed_files: if active { self.tools.status(&dir) } else { Vec::new() },
            update_in_progress,
            conflicts: if update_in_progress { self.conflicts_in(&dir, &self.their_name(project, meta, &dir)) } else { Vec::new() },
            pull_request: meta.pull_request.clone(),
            dev_server: self.servers.state(&project.id, &meta.id),
            created_at: meta.created_at,
        }
    }

    /// Every workspace of a project with its state now: base first, then by creation. Reads
    /// the local repository only (fast, no network): `refresh` asks GitHub. A workspace whose
    /// branch was deleted outside Studio is dropped from the list.
    pub fn list_workspaces(&self, project: String) -> Result<Vec<Workspace>> {
        let p = self.project_meta(&project)?;
        let root = Path::new(&p.path);
        let mut out = vec![self.describe(&p, None)];
        let mut gone = Vec::new();
        for meta in self.metas(&p.id) {
            if self.tools.ref_exists(root, &format!("refs/heads/{}", meta.branch)) {
                out.push(self.describe(&p, Some(&meta)));
            } else {
                gone.push(meta.id);
            }
        }
        if !gone.is_empty() {
            self.update(|store| store.workspaces.retain(|w| w.project != p.id || !gone.contains(&w.id)))?;
        }
        Ok(out)
    }

    /// One workspace with its state now. `workspace` is its id; `main` is base.
    pub fn workspace(&self, project: String, workspace: String) -> Result<Workspace> {
        let t = self.target(&project, &workspace)?;
        Ok(self.describe(&t.project, t.meta.as_ref()))
    }

    /// Remembers which workspace is open. Nothing else happens: every workspace keeps its
    /// unsaved changes and its dev server, because each has its own folder and process.
    pub fn select_workspace(&self, project: String, workspace: String) -> Result<Workspace> {
        let t = self.target(&project, &workspace)?;
        self.update(|store| {
            if let Some(p) = store.projects.iter_mut().find(|p| p.id == project) {
                p.current_workspace = Some(workspace.clone());
            }
        })?;
        self.changed(&project);
        let p = self.project_meta(&project)?;
        Ok(self.describe(&p, t.meta.as_ref()))
    }

    /// Asks GitHub: fetches the repository (so `behind` and `incoming` are current) and looks
    /// up each workspace's pull request. Slow (network). Problems do not fail it; they are
    /// listed in the result.
    pub fn refresh(&self, project: String) -> Result<RefreshResult> {
        let p = self.project_meta(&project)?;
        let root = Path::new(&p.path);
        let mut problems = Vec::new();
        if self.tools.has_remote(root) {
            self.progress(&p.id, "", "Fetching from GitHub");
            let fetch = self.tools.git_try(root, &["fetch", "--prune", "origin"]);
            if !fetch.ok {
                problems.push(format!("Could not reach the remote repository: {}", fetch.problem()));
            }
            self.progress(&p.id, "", "Looking up pull requests");
            for meta in self.metas(&p.id) {
                match self.fetch_pr(root, &meta.branch) {
                    Ok(pr) => self.set_pr(&p.id, &meta.id, pr)?,
                    Err(e) => {
                        problems.push(e.message().to_string());
                        if matches!(e, WorkspaceError::GitHubUnavailable { .. }) {
                            break;
                        }
                    }
                }
            }
        }
        self.changed(&p.id);
        Ok(RefreshResult { workspaces: self.list_workspaces(project)?, problems })
    }

    /// Branches on GitHub (as of the last `refresh`) that have no workspace here: what "Open
    /// locally" can offer. Base is left out.
    pub fn remote_branches(&self, project: String) -> Result<Vec<String>> {
        let p = self.project_meta(&project)?;
        let listed = self.tools.git(Path::new(&p.path), &["for-each-ref", "--format=%(refname:short)", "refs/remotes/origin"])?;
        let taken: Vec<String> = self.metas(&p.id).into_iter().map(|w| w.branch).collect();
        Ok(listed.lines().filter_map(|l| l.strip_prefix("origin/")).filter(|b| *b != "HEAD" && *b != p.base_branch && !taken.iter().any(|t| t == b)).map(str::to_string).collect())
    }

    // ───────────────────────────── starting ─────────────────────────────

    /// Start work: a new branch from base (from the parent's branch for a variant), in a new
    /// worktree, and the new workspace becomes the current one. With `carry_base_edits` the
    /// unsaved changes in the project's folder move into it ("the first edit on main starts a
    /// branch"). A ticket can have one workspace only.
    pub fn start_work(&self, project: String, input: StartWork) -> Result<Workspace> {
        let p = self.project_meta(&project)?;
        let root = Path::new(&p.path);
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(invalid("Give the work a title."));
        }
        let ticket = input.ticket.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let metas = self.metas(&p.id);
        let parent = match input.parent.as_deref().filter(|id| *id != BASE_WORKSPACE) {
            Some(id) => Some(metas.iter().find(|w| w.id == id).cloned().ok_or_else(|| WorkspaceError::NotFound { message: format!("There is no workspace \"{id}\" to make a variant of.") })?),
            None => None,
        };
        let kind = if parent.is_some() {
            WorkspaceKind::Variant
        } else if ticket.is_some() {
            WorkspaceKind::Ticket
        } else {
            WorkspaceKind::Scratch
        };
        if kind == WorkspaceKind::Ticket {
            if let Some(existing) = metas.iter().find(|w| w.kind == WorkspaceKind::Ticket && w.ticket.as_deref().map(str::to_lowercase) == ticket.as_deref().map(str::to_lowercase)) {
                return Err(WorkspaceError::AlreadyExists { message: format!("{} already has a workspace (\"{}\"). Open that one.", ticket.unwrap_or_default(), existing.title) });
            }
        }
        // Where the branch starts.
        let from = if let Some(parent) = &parent {
            parent.branch.clone()
        } else if input.carry_base_edits {
            // The edit was made on what the folder has, so the branch starts there.
            "HEAD".to_string()
        } else {
            let remote = format!("origin/{}", p.base_branch);
            if self.tools.has_remote(root) {
                self.progress(&p.id, "", &format!("Getting the latest {}", p.base_branch));
                // Offline is fine: the branch starts from base as it was last seen.
                self.tools.git_try(root, &["fetch", "origin", &p.base_branch]);
            }
            if self.tools.ref_exists(root, &format!("refs/remotes/{remote}")) { remote } else { p.base_branch.clone() }
        };
        let wanted = project::branch_name_for(kind, &title, ticket.as_deref());
        let mut branch = wanted.clone();
        let mut n = 2;
        while self.tools.ref_exists(root, &format!("refs/heads/{branch}")) || self.tools.ref_exists(root, &format!("refs/remotes/origin/{branch}")) {
            branch = format!("{wanted}-{n}");
            n += 1;
        }
        let wanted_id = match (&ticket, kind) {
            (Some(t), WorkspaceKind::Ticket) => project::slug(t),
            _ => project::slug(branch.rsplit('/').next().unwrap_or(&branch)),
        };
        let mut id = wanted_id.clone();
        let mut n = 2;
        while id == BASE_WORKSPACE || id.is_empty() || metas.iter().any(|w| w.id == id) || self.worktree_dir(&p.id, &id).exists() {
            id = format!("{wanted_id}-{n}");
            n += 1;
        }
        let dir = self.worktree_dir(&p.id, &id);
        let dir_str = dir.to_string_lossy().into_owned();
        if let Some(parent_dir) = dir.parent() {
            std::fs::create_dir_all(parent_dir).map_err(|e| WorkspaceError::Storage { message: format!("Could not create {}: {e}", parent_dir.display()) })?;
        }
        self.progress(&p.id, &id, "Creating the workspace");
        self.tools.git(root, &["worktree", "prune"])?;
        self.tools.git(root, &["worktree", "add", "--no-track", "-b", &branch, &dir_str, &from])?;
        if input.carry_base_edits && !self.tools.status(root).is_empty() {
            let moved = self
                .tools
                .git(root, &["stash", "push", "--include-untracked", "-m", &format!("Studio: moving changes to {branch}")])
                .and_then(|_| self.tools.git(&dir, &["stash", "pop"]));
            if let Err(e) = moved {
                return Err(WorkspaceError::Git { message: format!("The workspace was created, but your changes could not be moved into it. They are safe in git's stash (`git stash list`). {}", e.message()) });
            }
        }
        let meta = WorkspaceMeta { id: id.clone(), project: p.id.clone(), kind, title, ticket, parent: parent.map(|w| w.id), branch, parked: false, created_at: now(), pull_request: None };
        self.update(|store| {
            store.workspaces.push(meta.clone());
            if let Some(p) = store.projects.iter_mut().find(|x| x.id == project) {
                p.current_workspace = Some(id.clone());
            }
        })?;
        if input.start_dev_server {
            // A project without a dev command still gets its workspace.
            let _ = self.start_dev_server(project.clone(), id.clone());
        }
        self.changed(&project);
        self.workspace(project, id)
    }

    /// Open locally: a workspace for a branch that exists already (a teammate's or a cloud
    /// agent's, on GitHub, or a local one without a workspace). Fetches it first. For a branch
    /// that already has a workspace, returns that workspace (resumed when it was parked).
    /// The folder to open in an editor is the workspace's `path`.
    pub fn open_locally(&self, project: String, branch: String, start_dev_server: bool) -> Result<Workspace> {
        let p = self.project_meta(&project)?;
        let root = Path::new(&p.path);
        if branch == p.base_branch {
            return self.workspace(project, BASE_WORKSPACE.into());
        }
        let metas = self.metas(&p.id);
        if let Some(existing) = metas.iter().find(|w| w.branch == branch) {
            if existing.parked || !self.worktree_dir(&p.id, &existing.id).exists() {
                return self.resume(project, existing.id.clone(), start_dev_server);
            }
            return self.workspace(project, existing.id.clone());
        }
        if self.tools.has_remote(root) {
            self.progress(&p.id, "", &format!("Fetching {branch}"));
            self.tools.git_try(root, &["fetch", "origin", &branch]);
        }
        let local = self.tools.ref_exists(root, &format!("refs/heads/{branch}"));
        let remote = self.tools.ref_exists(root, &format!("refs/remotes/origin/{branch}"));
        if !local && !remote {
            return Err(WorkspaceError::NotFound { message: format!("There is no branch {branch}, here or on GitHub.") });
        }
        let last = branch.rsplit('/').next().unwrap_or(&branch).to_string();
        let wanted_id = project::slug(&last);
        let mut id = wanted_id.clone();
        let mut n = 2;
        while id == BASE_WORKSPACE || id.is_empty() || metas.iter().any(|w| w.id == id) || self.worktree_dir(&p.id, &id).exists() {
            id = format!("{wanted_id}-{n}");
            n += 1;
        }
        let dir = self.worktree_dir(&p.id, &id);
        let dir_str = dir.to_string_lossy().into_owned();
        if let Some(parent_dir) = dir.parent() {
            std::fs::create_dir_all(parent_dir).map_err(|e| WorkspaceError::Storage { message: format!("Could not create {}: {e}", parent_dir.display()) })?;
        }
        self.tools.git(root, &["worktree", "prune"])?;
        if local {
            self.tools.git(root, &["worktree", "add", &dir_str, &branch])?;
        } else {
            self.tools.git(root, &["worktree", "add", "--track", "-b", &branch, &dir_str, &format!("origin/{branch}")])?;
        }
        let meta = WorkspaceMeta { id: id.clone(), project: p.id.clone(), kind: WorkspaceKind::Scratch, title: last.replace('-', " "), ticket: None, parent: None, branch, parked: false, created_at: now(), pull_request: None };
        self.update(|store| store.workspaces.push(meta))?;
        if start_dev_server {
            let _ = self.start_dev_server(project.clone(), id.clone());
        }
        self.changed(&project);
        self.workspace(project, id)
    }

    /// Attaches a workspace to a ticket, or renames it. A scratch workspace with a ticket
    /// becomes a ticket workspace; the branch keeps its name.
    pub fn set_ticket(&self, project: String, workspace: String, ticket: Option<String>, title: Option<String>) -> Result<Workspace> {
        let t = self.target(&project, &workspace)?;
        if t.meta.is_none() {
            return Err(WorkspaceError::BaseIsReadOnly { message: "Base has no ticket.".into() });
        }
        self.update(|store| {
            if let Some(w) = store.workspaces.iter_mut().find(|w| w.project == project && w.id == workspace) {
                if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
                    w.title = title;
                }
                w.ticket = ticket.filter(|t| !t.trim().is_empty());
                if w.kind != WorkspaceKind::Variant {
                    w.kind = if w.ticket.is_some() { WorkspaceKind::Ticket } else { WorkspaceKind::Scratch };
                }
            }
        })?;
        self.changed(&project);
        self.workspace(project, workspace)
    }

    // ───────────────────────────── save, share, sign off ─────────────────────────────

    fn default_message(files: &[ChangedFile]) -> String {
        let name = |f: &ChangedFile| f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
        let verb = if files.iter().all(|f| f.status == ChangeStatus::Added) {
            "Add"
        } else if files.iter().all(|f| f.status == ChangeStatus::Deleted) {
            "Remove"
        } else {
            "Update"
        };
        match files {
            [] => "Save".into(),
            [one] => format!("{verb} {}", name(one)),
            [a, b] => format!("{verb} {} and {}", name(a), name(b)),
            [first, rest @ ..] => format!("{verb} {} and {} more files", name(first), rest.len()),
        }
    }

    /// Pushes a workspace's branch. Refuses (`PullFirst`) while a teammate's commits are not
    /// pulled.
    fn push_branch(&self, project: &ProjectMeta, workspace: &str, dir: &Path, branch: &str) -> (PushOutcome, Option<String>) {
        if !self.tools.has_remote(dir) {
            return (PushOutcome::NoRemote, Some("This project has no remote repository, so the work is saved on this machine only.".into()));
        }
        self.progress(&project.id, workspace, "Pushing to GitHub");
        let remote = format!("origin/{branch}");
        self.tools.git_try(dir, &["fetch", "origin", branch]);
        if self.tools.ref_exists(dir, &format!("refs/remotes/{remote}")) {
            let (unpushed, incoming) = self.tools.ahead_behind(dir, branch, &remote);
            if incoming > 0 {
                return (PushOutcome::PullFirst, Some(format!("A teammate pushed {} to this branch. Pull first, then save again.", plural(incoming, "commit", "commits"))));
            }
            if unpushed == 0 {
                return (PushOutcome::UpToDate, None);
            }
        }
        let out = self.tools.git_try(dir, &["push", "--set-upstream", "origin", branch]);
        if out.ok {
            (PushOutcome::Pushed, None)
        } else {
            (PushOutcome::Failed, Some(format!("The work is saved here, but could not be pushed to GitHub: {}", out.problem())))
        }
    }

    /// Save: commits every unsaved change on the workspace's branch and pushes the branch, so
    /// it is on GitHub from the first Save. `message` None writes one from the changed files
    /// ("Update pricing.tsx and 2 more files"). With nothing to commit it only pushes what is
    /// not pushed yet. The commit stands even when the push does not happen: see `push`.
    pub fn save(&self, project: String, workspace: String, message: Option<String>) -> Result<SaveResult> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        let files = self.tools.status(&dir);
        let merging = self.tools.merging(&dir);
        let conflicted: Vec<String> = files.iter().filter(|f| f.status == ChangeStatus::Conflicted).map(|f| f.path.clone()).collect();
        if !conflicted.is_empty() {
            return Err(WorkspaceError::Conflicts { message: format!("{} still in conflict. Resolve them (or abort the update) before saving.", plural(conflicted.len() as u32, "file is", "files are")), files: conflicted });
        }
        let mut commit = None;
        let mut used = None;
        if !files.is_empty() || merging {
            self.progress(&p.id, &meta.id, "Saving");
            self.tools.git(&dir, &["add", "-A"])?;
            let text = message.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
            match (&text, merging) {
                (None, true) => self.tools.git(&dir, &["commit", "--no-edit"])?,
                (text, _) => {
                    let text = text.clone().unwrap_or_else(|| Self::default_message(&files));
                    self.tools.git(&dir, &["commit", "-m", &text])?
                }
            };
            commit = self.tools.git(&dir, &["rev-parse", "--short", "HEAD"]).ok();
            used = self.tools.git(&dir, &["log", "-1", "--format=%s"]).ok();
        }
        let (push, push_message) = self.push_branch(&p, &meta.id, &dir, &meta.branch);
        self.changed(&project);
        Ok(SaveResult { commit, message: used, files: files.len() as u32, push, push_message })
    }

    fn fetch_pr(&self, root: &Path, branch: &str) -> Result<Option<PullRequest>> {
        let json = match self.tools.gh(root, &["pr", "view", branch, "--json", "number,url,title,state,isDraft,reviewDecision,statusCheckRollup"]) {
            Ok(json) => json,
            Err(WorkspaceError::GitHub { message }) if message.to_lowercase().contains("no pull requests found") => return Ok(None),
            Err(e) => return Err(e),
        };
        let v: serde_json::Value = serde_json::from_str(&json).map_err(|e| WorkspaceError::GitHub { message: format!("GitHub's answer about the pull request could not be read: {e}") })?;
        let text = |key: &str| v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let state = match text("state").as_str() {
            "MERGED" => PullRequestState::Merged,
            "CLOSED" => PullRequestState::Closed,
            _ => PullRequestState::Open,
        };
        let review = match text("reviewDecision").as_str() {
            "APPROVED" => ReviewState::Approved,
            "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
            "REVIEW_REQUIRED" => ReviewState::Requested,
            _ => ReviewState::None,
        };
        let mut checks = ChecksState::None;
        for check in v.get("statusCheckRollup").and_then(|x| x.as_array()).into_iter().flatten() {
            let field = |key: &str| check.get(key).and_then(|x| x.as_str()).unwrap_or("").to_uppercase();
            // A check run has status + conclusion; a commit status has state.
            let (status, conclusion, state) = (field("status"), field("conclusion"), field("state"));
            let one = if matches!(conclusion.as_str(), "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE") || matches!(state.as_str(), "FAILURE" | "ERROR") {
                ChecksState::Fail
            } else if (!status.is_empty() && status != "COMPLETED") || matches!(state.as_str(), "PENDING" | "EXPECTED") {
                ChecksState::Pending
            } else {
                ChecksState::Pass
            };
            checks = match (checks, one) {
                (ChecksState::Fail, _) | (_, ChecksState::Fail) => ChecksState::Fail,
                (ChecksState::Pending, _) | (_, ChecksState::Pending) => ChecksState::Pending,
                _ => ChecksState::Pass,
            };
        }
        Ok(Some(PullRequest {
            number: v.get("number").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            url: text("url"),
            title: text("title"),
            state,
            draft: v.get("isDraft").and_then(|x| x.as_bool()).unwrap_or(false),
            checks,
            review,
        }))
    }

    fn set_pr(&self, project: &str, workspace: &str, pr: Option<PullRequest>) -> Result<()> {
        self.update(|store| {
            if let Some(w) = store.workspaces.iter_mut().find(|w| w.project == project && w.id == workspace) {
                w.pull_request = pr;
            }
        })
    }

    /// Share: pushes the branch and opens a pull request to base (to the parent's branch for a
    /// variant), or returns the one that is already open. Refuses with `UnsavedChanges` when
    /// there are unsaved changes (ask to save first). `title` defaults to the workspace's
    /// title (with the ticket key in front), `body` to empty. Needs `gh`.
    pub fn share(&self, project: String, workspace: String, title: Option<String>, body: Option<String>, draft: bool) -> Result<PullRequest> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        let unsaved = self.tools.status(&dir).len() as u32;
        if unsaved > 0 {
            return Err(WorkspaceError::UnsavedChanges { message: format!("There {}. Save before sharing.", if unsaved == 1 { "is 1 unsaved change".to_string() } else { format!("are {unsaved} unsaved changes") }), count: unsaved });
        }
        let root = Path::new(&p.path);
        let (base, base_ref) = self.base_ref(&p, &meta);
        if self.tools.ahead_behind(&dir, &meta.branch, &base_ref).0 == 0 {
            return Err(invalid(format!("There is nothing to share yet: this workspace has no changes that {base} does not have.")));
        }
        match self.push_branch(&p, &meta.id, &dir, &meta.branch) {
            (PushOutcome::Pushed | PushOutcome::UpToDate, _) => {}
            (PushOutcome::NoRemote, m) => return Err(WorkspaceError::NoRemote { message: m.unwrap_or_default() }),
            (PushOutcome::PullFirst, m) => return Err(WorkspaceError::PullFirst { message: m.unwrap_or_default(), incoming: self.tools.ahead_behind(&dir, &meta.branch, &format!("origin/{}", meta.branch)).1 }),
            (PushOutcome::Failed, m) => return Err(WorkspaceError::Git { message: m.unwrap_or_default() }),
        }
        self.progress(&p.id, &meta.id, "Opening the pull request");
        let existing = self.fetch_pr(root, &meta.branch)?;
        let pr = match existing {
            Some(pr) if pr.state == PullRequestState::Open => pr,
            _ => {
                let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| match &meta.ticket {
                    Some(ticket) => format!("{ticket}: {}", meta.title),
                    None => meta.title.clone(),
                });
                let body = body.unwrap_or_default();
                let mut args = vec!["pr", "create", "--base", base.as_str(), "--head", meta.branch.as_str(), "--title", title.as_str(), "--body", body.as_str()];
                if draft {
                    args.push("--draft");
                }
                self.tools.gh(root, &args)?;
                self.fetch_pr(root, &meta.branch)?.ok_or_else(|| WorkspaceError::GitHub { message: "The pull request was created, but GitHub does not list it yet. Refresh in a moment.".into() })?
            }
        };
        self.set_pr(&p.id, &meta.id, Some(pr.clone()))?;
        self.changed(&project);
        Ok(pr)
    }

    /// Sign off: approves the pull request, squash-merges it into base, then removes the
    /// workspace (worktree, dev server, the local branch and the branch on GitHub) and brings
    /// the project's folder up to date. Refuses when there is unsaved or unpushed work
    /// (`UnsavedChanges`) or no open pull request (`NoPullRequest`). When checks are pending
    /// or failing, or changes were requested, refuses with `ConfirmationNeeded` unless
    /// `confirm`. Returns the merged pull request. Needs `gh`.
    pub fn sign_off(&self, project: String, workspace: String, confirm: bool) -> Result<PullRequest> {
        let t = self.target(&project, &workspace)?;
        let (p, dir) = (t.project, t.dir);
        let Some(meta) = t.meta else {
            return Err(WorkspaceError::BaseIsReadOnly { message: "Base cannot be signed off.".into() });
        };
        let root = Path::new(&p.path);
        let state = self.describe(&p, Some(&meta));
        if !state.changed_files.is_empty() || state.unpushed > 0 {
            let count = state.changed_files.len() as u32;
            return Err(WorkspaceError::UnsavedChanges { message: "There is work that is not on GitHub yet. Save before signing off.".into(), count });
        }
        self.progress(&p.id, &meta.id, "Checking the pull request");
        let pr = self.fetch_pr(root, &meta.branch)?.filter(|pr| pr.state == PullRequestState::Open);
        let Some(mut pr) = pr else {
            return Err(WorkspaceError::NoPullRequest { message: "This workspace has no open pull request. Share it first.".into() });
        };
        if !confirm {
            let mut warnings = Vec::new();
            match pr.checks {
                ChecksState::Pending => warnings.push("checks are still running"),
                ChecksState::Fail => warnings.push("checks are failing"),
                _ => {}
            }
            if pr.review == ReviewState::ChangesRequested {
                warnings.push("a reviewer requested changes");
            }
            if !warnings.is_empty() {
                return Err(WorkspaceError::ConfirmationNeeded { message: format!("Sign off anyway? On this pull request {}.", warnings.join(" and ")), unsaved: 0, unpushed: 0 });
            }
        }
        let number = pr.number.to_string();
        // GitHub does not let you approve your own pull request; the merge decides.
        let _ = self.tools.gh(root, &["pr", "review", &number, "--approve"]);
        self.progress(&p.id, &meta.id, "Merging");
        self.tools.gh(root, &["pr", "merge", &number, "--squash"])?;
        pr.state = PullRequestState::Merged;
        self.servers.stop(&p.id, &meta.id);
        if dir.exists() {
            self.tools.git_try(root, &["worktree", "remove", "--force", &dir.to_string_lossy()]);
        }
        self.tools.git_try(root, &["worktree", "prune"]);
        self.tools.git_try(root, &["branch", "-D", &meta.branch]);
        self.tools.git_try(root, &["push", "origin", "--delete", &meta.branch]);
        self.tools.git_try(root, &["fetch", "--prune", "origin"]);
        // The project's folder follows base when it can do so without touching anything.
        if self.tools.git(root, &["symbolic-ref", "--short", "HEAD"]).ok().as_deref() == Some(p.base_branch.as_str()) {
            self.tools.git_try(root, &["merge", "--ff-only", &format!("origin/{}", p.base_branch)]);
        }
        self.forget(&p.id, &meta.id)?;
        self.changed(&project);
        Ok(pr)
    }

    /// Drops a workspace's record; base becomes current when it was the current one.
    fn forget(&self, project: &str, workspace: &str) -> Result<()> {
        self.update(|store| {
            store.workspaces.retain(|w| !(w.project == project && w.id == workspace));
            if let Some(p) = store.projects.iter_mut().find(|p| p.id == project) {
                if p.current_workspace.as_deref() == Some(workspace) {
                    p.current_workspace = None;
                }
            }
        })
    }

    // ───────────────────────────── update, pull, conflicts ─────────────────────────────

    /// Merges `from` into the workspace. Unsaved changes are set aside and put back by git
    /// (`--autostash`), at once or when a stopped merge is finished or aborted.
    fn merge_in(&self, p: &ProjectMeta, meta: &WorkspaceMeta, dir: &Path, from: &str, theirs: &str, message: &str) -> Result<UpdateResult> {
        if self.tools.merging(dir) {
            let files: Vec<String> = self.conflicts_in(dir, theirs).into_iter().map(|c| c.path).collect();
            return Err(WorkspaceError::Conflicts { message: "An update is already stopped on conflicts. Finish or abort it first.".into(), files });
        }
        let (_, commits) = self.tools.ahead_behind(dir, "HEAD", from);
        if commits == 0 {
            return Ok(UpdateResult { outcome: UpdateOutcome::UpToDate, commits: 0, conflicts: Vec::new(), pushed: false });
        }
        let out = self.tools.git_try(dir, &["merge", "--autostash", "--no-edit", "-m", message, from]);
        if out.ok {
            let pushed = self.push_if_published(p, meta, dir);
            return Ok(UpdateResult { outcome: UpdateOutcome::Updated, commits, conflicts: Vec::new(), pushed });
        }
        if self.tools.merging(dir) {
            return Ok(UpdateResult { outcome: UpdateOutcome::Conflicts, commits, conflicts: self.conflicts_in(dir, theirs), pushed: false });
        }
        Err(WorkspaceError::Git { message: format!("The update could not start: {}", out.problem()) })
    }

    fn push_if_published(&self, p: &ProjectMeta, meta: &WorkspaceMeta, dir: &Path) -> bool {
        self.tools.ref_exists(dir, &format!("refs/remotes/origin/{}", meta.branch)) && matches!(self.push_branch(p, &meta.id, dir, &meta.branch).0, PushOutcome::Pushed | PushOutcome::UpToDate)
    }

    /// Update from main: brings base's new commits into this workspace (a merge; for a
    /// variant, the parent's branch). Fetches base first. Unsaved changes stay unsaved. When
    /// both sides changed the same thing, nothing is lost: the result lists the conflicts in
    /// plain words and the workspace is `update_in_progress` until `continue_update` or
    /// `abort_update`. A branch that is on GitHub is pushed again after a clean update.
    pub fn update_from_base(&self, project: String, workspace: String) -> Result<UpdateResult> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        if meta.parent.is_none() && self.tools.has_remote(&dir) {
            self.progress(&p.id, &meta.id, &format!("Getting the latest {}", p.base_branch));
            self.tools.git_try(&dir, &["fetch", "origin", &p.base_branch]);
        }
        let (base, base_ref) = self.base_ref(&p, &meta);
        let result = self.merge_in(&p, &meta, &dir, &base_ref, &base, &format!("Update from {base}"));
        self.changed(&project);
        result
    }

    /// Pull: brings a teammate's commits on this same branch into the workspace. Conflicts
    /// work as in `update_from_base`.
    pub fn pull(&self, project: String, workspace: String) -> Result<UpdateResult> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        if !self.tools.has_remote(&dir) {
            return Err(WorkspaceError::NoRemote { message: "This project has no remote repository to pull from.".into() });
        }
        self.progress(&p.id, &meta.id, "Pulling");
        let fetch = self.tools.git_try(&dir, &["fetch", "origin", &meta.branch]);
        let remote = format!("origin/{}", meta.branch);
        if !self.tools.ref_exists(&dir, &format!("refs/remotes/{remote}")) {
            // Never pushed: nobody else can have commits on it.
            return Ok(UpdateResult { outcome: UpdateOutcome::UpToDate, commits: 0, conflicts: Vec::new(), pushed: false });
        }
        if !fetch.ok {
            return Err(WorkspaceError::Git { message: format!("Could not reach the remote repository: {}", fetch.problem()) });
        }
        let result = self.merge_in(&p, &meta, &dir, &remote, "a teammate", "Pull teammate's changes");
        self.changed(&project);
        result
    }

    /// Decides one conflicted file of a stopped update: keep this workspace's version, take
    /// the other side's, or accept the file as it was edited in the folder (refused while it
    /// still has conflict markers). Returns the conflicts that remain; when none do, call
    /// `continue_update`.
    pub fn resolve_conflict(&self, project: String, workspace: String, path: String, resolution: Resolution) -> Result<Vec<Conflict>> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        if !self.tools.merging(&dir) {
            return Err(invalid("No update is in progress in this workspace."));
        }
        let theirs = self.their_name(&p, &meta, &dir);
        if !self.conflicts_in(&dir, &theirs).iter().any(|c| c.path == path) {
            return Err(WorkspaceError::NotFound { message: format!("{path} is not in conflict.") });
        }
        match resolution {
            Resolution::AsEdited => {
                let marked = std::fs::read(dir.join(&path)).map(|b| b.split(|c| *c == b'\n').any(|l| l.starts_with(b"<<<<<<< ") || l.starts_with(b">>>>>>> "))).unwrap_or(false);
                if marked {
                    return Err(invalid(format!("{path} still has conflict markers (<<<<<<<). Finish editing it first.")));
                }
                if dir.join(&path).exists() {
                    self.tools.git(&dir, &["add", "--", &path])?;
                } else {
                    self.tools.git(&dir, &["rm", "-q", "--", &path])?;
                }
            }
            Resolution::KeepMine | Resolution::TakeTheirs => {
                let side = if resolution == Resolution::KeepMine { "--ours" } else { "--theirs" };
                // A side that deleted the file has no version to check out: the file goes.
                if self.tools.git_try(&dir, &["checkout", side, "--", &path]).ok {
                    self.tools.git(&dir, &["add", "--", &path])?;
                } else {
                    self.tools.git(&dir, &["rm", "-q", "-f", "--", &path])?;
                }
            }
        }
        self.changed(&project);
        Ok(self.conflicts_in(&dir, &theirs))
    }

    /// Finishes a stopped update once every conflict is resolved: commits the merge, puts
    /// unsaved changes back, and pushes again when the branch is on GitHub. With conflicts
    /// left it refuses with `Conflicts`.
    pub fn continue_update(&self, project: String, workspace: String) -> Result<UpdateResult> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        if !self.tools.merging(&dir) {
            return Err(invalid("No update is in progress in this workspace."));
        }
        let left: Vec<String> = self.conflicts_in(&dir, "").into_iter().map(|c| c.path).collect();
        if !left.is_empty() {
            return Err(WorkspaceError::Conflicts { message: format!("{} still in conflict.", plural(left.len() as u32, "file is", "files are")), files: left });
        }
        let (_, commits) = self.tools.ahead_behind(&dir, "HEAD", "MERGE_HEAD");
        self.tools.git(&dir, &["commit", "--no-edit"])?;
        let pushed = self.push_if_published(&p, &meta, &dir);
        self.changed(&project);
        Ok(UpdateResult { outcome: UpdateOutcome::Updated, commits, conflicts: Vec::new(), pushed })
    }

    /// Gives up a stopped update: the workspace is exactly as it was before it, unsaved
    /// changes included.
    pub fn abort_update(&self, project: String, workspace: String) -> Result<Workspace> {
        let (_, _, dir) = self.live(&project, &workspace)?;
        if !self.tools.merging(&dir) {
            return Err(invalid("No update is in progress in this workspace."));
        }
        self.tools.git(&dir, &["merge", "--abort"])?;
        self.changed(&project);
        self.workspace(project, workspace)
    }

    /// Keep: lands a variant in its parent workspace. The variant's unsaved changes are
    /// committed on its branch first, then its branch is merged into the parent's (unsaved
    /// changes in the parent stay unsaved). A clean merge discards the variant (worktree,
    /// dev server and branch) and makes the parent the current workspace. On a conflict
    /// nothing is lost and nothing is discarded: the result has the same shape as
    /// `update_from_base`'s (`outcome` is `Conflicts`, the parent is `update_in_progress`);
    /// finish with `resolve_conflict` and `continue_update` on the parent, then `discard` the
    /// variant, or `abort_update` to give up. A variant of the base workspace cannot be kept
    /// from here (base is read-only): share it as a pull request instead.
    pub fn keep_variant(&self, project: String, variant: String) -> Result<UpdateResult> {
        let (p, meta, dir) = self.live(&project, &variant)?;
        if meta.kind != WorkspaceKind::Variant {
            return Err(invalid(format!("\"{}\" is not a variant, so there is nothing to keep into a parent.", meta.title)));
        }
        let parent_id = meta.parent.clone().unwrap_or_else(|| BASE_WORKSPACE.into());
        if parent_id == BASE_WORKSPACE {
            return Err(WorkspaceError::BaseIsReadOnly { message: format!("\"{}\" is a variant of {}, which is read-only. Share it as a pull request instead.", meta.title, p.base_branch) });
        }
        let (_, parent, parent_dir) = self.live(&project, &parent_id)?;
        if self.tools.merging(&dir) {
            return Err(WorkspaceError::Conflicts { message: "An update is stopped on conflicts in the variant. Finish or abort it first.".into(), files: self.conflicts_in(&dir, "").into_iter().map(|c| c.path).collect() });
        }
        let files = self.tools.status(&dir);
        if !files.is_empty() {
            self.progress(&p.id, &meta.id, "Saving the variant");
            self.tools.git(&dir, &["add", "-A"])?;
            self.tools.git(&dir, &["commit", "-m", &Self::default_message(&files)])?;
        }
        self.progress(&p.id, &parent.id, &format!("Keeping \"{}\"", meta.title));
        let result = self.merge_in(&p, &parent, &parent_dir, &meta.branch, &meta.title, &format!("Keep \"{}\"", meta.title))?;
        if result.outcome != UpdateOutcome::Conflicts {
            self.discard(project.clone(), variant, true)?;
            self.update(|store| {
                if let Some(x) = store.projects.iter_mut().find(|x| x.id == project) {
                    x.current_workspace = Some(parent_id.clone());
                }
            })?;
        }
        self.changed(&project);
        Ok(result)
    }

    // ───────────────────────────── park, resume, discard ─────────────────────────────

    /// Park: keeps the branch; stops the dev server and frees the worktree. Unsaved changes
    /// are handled as `unsaved` says: `Ask` refuses with `UnsavedChanges` so the UI can ask,
    /// `Save` saves them first, `Discard` throws them away. Refused while an update is
    /// stopped on conflicts.
    pub fn park(&self, project: String, workspace: String, unsaved: UnsavedChoice) -> Result<Workspace> {
        let (p, meta, dir) = self.live(&project, &workspace)?;
        if self.tools.merging(&dir) {
            return Err(WorkspaceError::Conflicts { message: "An update is stopped on conflicts. Finish or abort it before parking.".into(), files: self.conflicts_in(&dir, "").into_iter().map(|c| c.path).collect() });
        }
        let count = self.tools.status(&dir).len() as u32;
        if count > 0 {
            match unsaved {
                UnsavedChoice::Ask => return Err(WorkspaceError::UnsavedChanges { message: format!("There {}. Save or discard them to park.", if count == 1 { "is 1 unsaved change".to_string() } else { format!("are {count} unsaved changes") }), count }),
                UnsavedChoice::Save => {
                    self.save(project.clone(), workspace.clone(), None)?;
                }
                UnsavedChoice::Discard => {}
            }
        }
        self.servers.stop(&p.id, &meta.id);
        self.tools.git(Path::new(&p.path), &["worktree", "remove", "--force", &dir.to_string_lossy()])?;
        self.update(|store| {
            if let Some(w) = store.workspaces.iter_mut().find(|w| w.project == project && w.id == workspace) {
                w.parked = true;
            }
            if let Some(p) = store.projects.iter_mut().find(|p| p.id == project) {
                if p.current_workspace.as_deref() == Some(workspace.as_str()) {
                    p.current_workspace = None;
                }
            }
        })?;
        self.changed(&project);
        self.workspace(project, workspace)
    }

    /// Resume: checks a parked workspace's branch out again in its worktree. Dependencies are
    /// installed again when the dev server starts.
    pub fn resume(&self, project: String, workspace: String, start_dev_server: bool) -> Result<Workspace> {
        let t = self.target(&project, &workspace)?;
        let Some(meta) = t.meta else {
            return self.workspace(project, workspace);
        };
        let root = Path::new(&t.project.path);
        if !t.dir.exists() {
            if let Some(parent_dir) = t.dir.parent() {
                std::fs::create_dir_all(parent_dir).map_err(|e| WorkspaceError::Storage { message: format!("Could not create {}: {e}", parent_dir.display()) })?;
            }
            self.tools.git(root, &["worktree", "prune"])?;
            self.tools.git(root, &["worktree", "add", &t.dir.to_string_lossy(), &meta.branch])?;
        }
        self.update(|store| {
            if let Some(w) = store.workspaces.iter_mut().find(|w| w.project == project && w.id == workspace) {
                w.parked = false;
            }
        })?;
        if start_dev_server {
            let _ = self.start_dev_server(project.clone(), workspace.clone());
        }
        self.changed(&project);
        self.workspace(project, workspace)
    }

    /// Discard the workspace: stops its dev server and deletes its worktree and its local
    /// branch. When that would lose unsaved changes or commits that are not on GitHub, it
    /// refuses with `ConfirmationNeeded` (saying how many of each) unless `confirm`. The
    /// branch on GitHub, and a pull request, are left alone.
    pub fn discard(&self, project: String, workspace: String, confirm: bool) -> Result<()> {
        let t = self.target(&project, &workspace)?;
        let (p, dir) = (t.project, t.dir);
        let Some(meta) = t.meta else {
            return Err(WorkspaceError::BaseIsReadOnly { message: "Base cannot be discarded. To throw away changes made there, discard the changes.".into() });
        };
        let root = Path::new(&p.path);
        let state = self.describe(&p, Some(&meta));
        let (unsaved, unpushed) = (state.changed_files.len() as u32, state.unpushed);
        if !confirm && (unsaved > 0 || unpushed > 0) {
            let mut what = Vec::new();
            if unsaved > 0 {
                what.push(plural(unsaved, "unsaved change", "unsaved changes"));
            }
            if unpushed > 0 {
                what.push(format!("{} that {} not on GitHub", plural(unpushed, "commit", "commits"), if unpushed == 1 { "is" } else { "are" }));
            }
            return Err(WorkspaceError::ConfirmationNeeded { message: format!("Discarding \"{}\" throws away {}. This cannot be undone.", meta.title, what.join(" and ")), unsaved, unpushed });
        }
        self.servers.stop(&p.id, &meta.id);
        if dir.exists() {
            self.tools.git(root, &["worktree", "remove", "--force", &dir.to_string_lossy()])?;
        }
        self.tools.git_try(root, &["worktree", "prune"]);
        self.tools.git(root, &["branch", "-D", &meta.branch])?;
        self.forget(&p.id, &meta.id)?;
        self.changed(&project);
        Ok(())
    }

    /// Discard unsaved changes, keeping the workspace: every changed file goes back to the
    /// last commit and new files are deleted. `paths` empty means all of them; otherwise only
    /// those files. Always destructive, so it refuses with `ConfirmationNeeded` unless
    /// `confirm`. Works on base too (changes made in the project's folder).
    pub fn discard_changes(&self, project: String, workspace: String, paths: Vec<String>, confirm: bool) -> Result<Workspace> {
        let t = self.target(&project, &workspace)?;
        let dir = t.dir;
        if t.meta.as_ref().is_some_and(|m| m.parked) || !dir.exists() {
            return Err(WorkspaceError::Parked { message: "A parked workspace has no unsaved changes.".into() });
        }
        if self.tools.merging(&dir) {
            return Err(WorkspaceError::Conflicts { message: "An update is stopped on conflicts. Abort the update instead.".into(), files: self.conflicts_in(&dir, "").into_iter().map(|c| c.path).collect() });
        }
        let files = self.tools.status(&dir);
        let picked: Vec<&ChangedFile> = files.iter().filter(|f| paths.is_empty() || paths.contains(&f.path)).collect();
        if picked.is_empty() {
            return self.workspace(project, workspace);
        }
        if !confirm {
            let n = picked.len() as u32;
            return Err(WorkspaceError::ConfirmationNeeded { message: format!("Throw away {}? This cannot be undone.", plural(n, "unsaved change", "unsaved changes")), unsaved: n, unpushed: 0 });
        }
        if paths.is_empty() {
            self.tools.git(&dir, &["reset", "--hard", "HEAD"])?;
            self.tools.git(&dir, &["clean", "-fd"])?;
        } else {
            for file in picked {
                for path in std::iter::once(&file.path).chain(file.old_path.as_ref()) {
                    self.tools.git_try(&dir, &["reset", "-q", "HEAD", "--", path]);
                    if self.tools.git_try(&dir, &["cat-file", "-e", &format!("HEAD:{path}")]).ok {
                        self.tools.git(&dir, &["checkout", "HEAD", "--", path])?;
                    } else {
                        self.tools.git(&dir, &["clean", "-fd", "--", path])?;
                    }
                }
            }
        }
        self.changed(&project);
        self.workspace(project, workspace)
    }

    // ───────────────────────────── dev servers ─────────────────────────────

    /// Starts the workspace's dev server (base has one too) and returns at once with its
    /// state (`Installing` or `Starting`); the listener hears when it is `Running` or
    /// `Failed`. Installs dependencies first when `node_modules` is missing. The command gets
    /// a free port as `--port`/`{port}` and in `PORT`. Already running: returns it as it is.
    pub fn start_dev_server(&self, project: String, workspace: String) -> Result<DevServer> {
        let t = self.target(&project, &workspace)?;
        if t.meta.as_ref().is_some_and(|m| m.parked) || !t.dir.exists() {
            return Err(WorkspaceError::Parked { message: "A parked workspace has no dev server. Resume it first.".into() });
        }
        let Some(command) = project::dev_command(&t.dir, t.project.dev_command.as_deref()) else {
            return Err(WorkspaceError::DevServer { message: "This project has no dev command. Add a \"dev\" script to package.json, or set the command in the project's settings.".into() });
        };
        let launch = Launch { install: project::install_command(&self.tools, &t.dir), dir: t.dir, command, path: self.tools.path.clone(), env: self.dev_env.lock().unwrap_or_else(|e| e.into_inner()).get(&format!("{project}/{workspace}")).cloned().unwrap_or_default(), discover: false, clean_env: false };
        Ok(self.servers.start(&project, &workspace, launch))
    }

    /// Environment variables the workspace's dev server starts with from now on (a restart picks them up).
    pub fn set_dev_env(&self, project: &str, workspace: &str, vars: Vec<(String, String)>) {
        self.dev_env.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{project}/{workspace}"), vars);
    }

    /// Stops the workspace's dev server and everything it started (its whole process group:
    /// asked to stop, killed after three seconds). Returns once it is gone.
    pub fn stop_dev_server(&self, project: String, workspace: String) -> Result<DevServer> {
        self.target(&project, &workspace)?;
        Ok(self.servers.stop(&project, &workspace))
    }

    /// Stops the dev server, then starts it again (on a new port).
    pub fn restart_dev_server(&self, project: String, workspace: String) -> Result<DevServer> {
        self.stop_dev_server(project.clone(), workspace.clone())?;
        self.start_dev_server(project, workspace)
    }

    /// The dev server's state now.
    pub fn dev_server(&self, project: String, workspace: String) -> Result<DevServer> {
        self.target(&project, &workspace)?;
        Ok(self.servers.state(&project, &workspace))
    }

    /// The last `max_lines` lines the dev server printed (stdout and stderr, and the install
    /// before it), oldest first. The core keeps 500.
    pub fn dev_server_output(&self, project: String, workspace: String, max_lines: u32) -> Result<Vec<String>> {
        self.target(&project, &workspace)?;
        Ok(self.servers.output(&project, &workspace, max_lines as usize))
    }

    /// Stops every dev server. Call when the app quits; dropping the manager does it too.
    pub fn shutdown(&self) {
        self.servers.stop_all(None);
    }
}
