//! What the Swift shell sees of projects, workspaces and dev servers (UniFFI). Thin: every call
//! goes to `workspace::Manager`. The records, enums, the error and the listener are the ones
//! defined in `workspace` (they carry the UniFFI derives there).
//!
//! Threading: every method blocks until it is done, and some take seconds (anything that
//! talks to GitHub, `start_work` on a big repository). Call them off the main thread, for
//! example from a `Task.detached`. The object is safe to call from several threads at once.
//! While a method runs, `WorkspaceListener.progress` names its steps.

use std::path::PathBuf;
use std::sync::Arc;

use crate::workspace::{
    Conflict, DevServer, Manager, Options, Project, PullRequest, RefreshResult, Resolution, SaveResult, StartWork, UnsavedChoice, UpdateResult, Workspace, WorkspaceError, WorkspaceListener,
};

/// Projects, their workspaces (one branch, one worktree, one dev server each) and the buttons
/// of the model: Start work, Save, Share, Sign off, Update from main, Pull, Park, Resume, Open
/// locally, Discard. Make one for the app and keep it.
///
/// Ids: a project is named by `Project.id`, a workspace by `Workspace.id` within its project.
/// The base workspace (the project's own folder on its default branch) always has the id
/// `main`; it is read-only by convention: an edit there should go through `start_work` with
/// `carry_base_edits`.
#[derive(uniffi::Object)]
pub struct Workspaces {
    manager: Arc<Manager>,
}

impl Workspaces {
    /// The manager behind this object, for the assistant to share (one store, one set of dev
    /// servers).
    pub(crate) fn manager(&self) -> Arc<Manager> {
        self.manager.clone()
    }
}

#[uniffi::export]
impl Workspaces {
    /// `data_dir` is where Studio keeps its project list (`studio.json`), the worktrees
    /// (`worktrees/<project>/<workspace>`) and clones (`projects/`). None means
    /// `~/Library/Application Support/PyroStudio`. Tests pass a temporary folder.
    #[uniffi::constructor]
    pub fn new(data_dir: Option<String>) -> Arc<Workspaces> {
        Arc::new(Workspaces { manager: Arc::new(Manager::new(Options { data_dir: data_dir.map(PathBuf::from), git: None, gh: None })) })
    }

    /// Who hears about changes (see `WorkspaceListener`). Replaces the previous listener;
    /// None removes it.
    pub fn set_listener(&self, listener: Option<Arc<dyn WorkspaceListener>>) {
        self.manager.set_listener(listener);
    }

    /// The folder Studio keeps its files in.
    pub fn data_dir(&self) -> String {
        self.manager.data_dir().to_string_lossy().into_owned()
    }

    // ───────────────────────────── projects ─────────────────────────────

    /// Opens the project in `folder`, which must be inside a git repository (its top folder is
    /// what opens; `NotARepository` otherwise) and remembers it. Detects the base branch
    /// (what `origin` calls its default, else `main`, else `master`), the package manager (by
    /// lockfile) and the dev command (the `dev` script). Opening a folder that is already a
    /// project returns that project.
    pub fn open_project(&self, folder: String) -> Result<Project, WorkspaceError> {
        self.manager.open_project(folder)
    }

    /// Clones a GitHub repository (`owner/name` or a URL) with `gh repo clone`, then opens it.
    /// The clone lands in `<into>/<name>`; `into` None means `<data dir>/projects`. Needs the
    /// GitHub CLI installed and signed in (`GitHubUnavailable` otherwise). Slow.
    pub fn clone_project(&self, repo: String, into: Option<String>) -> Result<Project, WorkspaceError> {
        self.manager.clone_project(repo, into)
    }

    /// Every project, in the order they were added.
    pub fn list_projects(&self) -> Vec<Project> {
        self.manager.list_projects()
    }

    /// One project by id.
    pub fn project(&self, id: String) -> Result<Project, WorkspaceError> {
        self.manager.project(id)
    }

    /// Takes a project off the list and stops its dev servers. Nothing on disk is deleted:
    /// the folder, its branches and its worktrees stay.
    pub fn remove_project(&self, id: String) -> Result<(), WorkspaceError> {
        self.manager.remove_project(id)
    }

    /// Sets the command dev servers start with, for a project whose `dev` script is not it
    /// or does not take `--port`. `{port}` in the command is replaced by the port, which is
    /// also in the `PORT` environment variable. None goes back to the detected command.
    /// Running servers keep their command until restarted.
    pub fn set_dev_command(&self, id: String, command: Option<String>) -> Result<Project, WorkspaceError> {
        self.manager.set_dev_command(id, command)
    }

    /// Extra environment for a workspace's dev server (`dev_server_env` of Backend); takes effect at the next start.
    pub fn set_dev_env(&self, project: String, workspace: String, names: Vec<String>, values: Vec<String>) {
        self.manager.set_dev_env(&project, &workspace, names.into_iter().zip(values).collect());
    }

    // ───────────────────────────── reading workspaces ─────────────────────────────

    /// Every workspace of a project with its live state: base (`main`) first, then by
    /// creation. Reads the local repository only, so it is quick (tens of milliseconds per
    /// workspace) and works offline; `refresh` asks GitHub. Call it again after
    /// `WorkspaceListener.workspaces_changed`.
    pub fn list_workspaces(&self, project: String) -> Result<Vec<Workspace>, WorkspaceError> {
        self.manager.list_workspaces(project)
    }

    /// One workspace with its live state.
    pub fn workspace(&self, project: String, workspace: String) -> Result<Workspace, WorkspaceError> {
        self.manager.workspace(project, workspace)
    }

    /// Switching: remembers which workspace is open (`Project.current_workspace`,
    /// `Workspace.current`). Nothing is stashed or stopped: every workspace keeps its unsaved
    /// changes and its dev server, because each has its own folder and process.
    pub fn select_workspace(&self, project: String, workspace: String) -> Result<Workspace, WorkspaceError> {
        self.manager.select_workspace(project, workspace)
    }

    /// Asks GitHub: fetches the repository, so `behind` and `incoming` are current, and looks
    /// up each workspace's pull request (state, checks, review). Slow (network). Being
    /// offline, or `gh` missing or signed out, does not fail it: `problems` says so and the
    /// workspaces are listed with what is known locally.
    pub fn refresh(&self, project: String) -> Result<RefreshResult, WorkspaceError> {
        self.manager.refresh(project)
    }

    /// Branches on GitHub (as of the last `refresh`) that have no workspace here: what "Open
    /// locally" can offer. Base is left out.
    pub fn remote_branches(&self, project: String) -> Result<Vec<String>, WorkspaceError> {
        self.manager.remote_branches(project)
    }

    // ───────────────────────────── the buttons ─────────────────────────────

    /// Start work: a new branch from base as GitHub has it (from the parent's branch for a
    /// variant), in a new worktree; the new workspace becomes the current one. The branch is
    /// named for what it is: `studio/<ticket>-<title>`, `studio/<title>`, `variant/<title>`.
    /// A ticket can have one workspace only (`AlreadyExists`). With
    /// `input.carry_base_edits`, the unsaved changes in the project's folder move into the
    /// new workspace: that is "the first edit on main starts a branch".
    pub fn start_work(&self, project: String, input: StartWork) -> Result<Workspace, WorkspaceError> {
        self.manager.start_work(project, input)
    }

    /// Save: commits every unsaved change on the workspace's branch, then pushes the branch,
    /// so it is on GitHub from the first Save. `message` None writes one from the changed
    /// files. The commit stands even when the push does not happen; `SaveResult.push` says
    /// what happened to it (no remote, a teammate's commits to pull first, offline). With
    /// nothing to commit, Save only pushes what is not pushed yet. Refused with `Conflicts`
    /// while files of a stopped update are unresolved.
    pub fn save(&self, project: String, workspace: String, message: Option<String>) -> Result<SaveResult, WorkspaceError> {
        self.manager.save(project, workspace, message)
    }

    /// Share: pushes the branch and opens a pull request to base (to the parent's branch for
    /// a variant), or returns the one that is already open. Refuses with `UnsavedChanges`
    /// when there are unsaved changes: ask to save first. `title` None uses the workspace's
    /// title with the ticket key in front; `body` None is empty (captures are a later
    /// phase). Needs `gh` (`GitHubUnavailable`).
    pub fn share(&self, project: String, workspace: String, title: Option<String>, body: Option<String>, draft: bool) -> Result<PullRequest, WorkspaceError> {
        self.manager.share(project, workspace, title, body, draft)
    }

    /// Sign off: approves the pull request and squash-merges it into base, then removes the
    /// workspace (dev server, worktree, the local branch, the branch on GitHub) and brings
    /// the project's folder up to date. Refuses with `UnsavedChanges` while work is not on
    /// GitHub and with `NoPullRequest` when nothing is shared. When checks are pending or
    /// failing, or a reviewer requested changes, it refuses with `ConfirmationNeeded` (the
    /// message says which) unless `confirm`. Returns the merged pull request; the workspace
    /// is gone from `list_workspaces` afterwards. Needs `gh`.
    pub fn sign_off(&self, project: String, workspace: String, confirm: bool) -> Result<PullRequest, WorkspaceError> {
        self.manager.sign_off(project, workspace, confirm)
    }

    /// Update from main: fetches base and merges its new commits into this workspace (the
    /// parent's branch for a variant). Unsaved changes stay unsaved. On a conflict nothing is
    /// lost: `outcome` is `Conflicts`, `conflicts` lists the files in plain words, and the
    /// workspace stays `update_in_progress` until `continue_update` or `abort_update`. After
    /// a clean update a branch that is on GitHub is pushed again.
    pub fn update_from_base(&self, project: String, workspace: String) -> Result<UpdateResult, WorkspaceError> {
        self.manager.update_from_base(project, workspace)
    }

    /// Keep: lands a variant in its parent workspace. Unsaved changes in the variant are
    /// committed first, then its branch is merged into the parent's. Clean: the variant is
    /// discarded (worktree, dev server, branch) and the parent becomes current. On a conflict
    /// nothing is lost or discarded: `outcome` is `Conflicts` and the parent is
    /// `update_in_progress` (finish with `resolve_conflict` and `continue_update` on the
    /// parent, then `discard` the variant; or `abort_update`). A variant of base is refused
    /// (`BaseIsReadOnly`): share it as a pull request.
    pub fn keep_variant(&self, project: String, variant: String) -> Result<UpdateResult, WorkspaceError> {
        self.manager.keep_variant(project, variant)
    }

    /// Pull: brings a teammate's commits on this same branch into the workspace
    /// (`Workspace.incoming` says how many are waiting). Conflicts work as in
    /// `update_from_base`.
    pub fn pull(&self, project: String, workspace: String) -> Result<UpdateResult, WorkspaceError> {
        self.manager.pull(project, workspace)
    }

    /// Decides one conflicted file of a stopped update: `KeepMine` (this workspace's
    /// version), `TakeTheirs` (main's, or the teammate's), or `AsEdited` (the file as it is
    /// in the folder now, after a person or an agent edited it; refused while it still has
    /// conflict markers). `path` is `Conflict.path`. Returns the conflicts that remain; when
    /// none do, call `continue_update`.
    pub fn resolve_conflict(&self, project: String, workspace: String, path: String, resolution: Resolution) -> Result<Vec<Conflict>, WorkspaceError> {
        self.manager.resolve_conflict(project, workspace, path, resolution)
    }

    /// Finishes a stopped update once every conflict is resolved, and pushes again when the
    /// branch is on GitHub. With conflicts left it refuses with `Conflicts`.
    pub fn continue_update(&self, project: String, workspace: String) -> Result<UpdateResult, WorkspaceError> {
        self.manager.continue_update(project, workspace)
    }

    /// Gives up a stopped update: the workspace is exactly as it was before it, unsaved
    /// changes included.
    pub fn abort_update(&self, project: String, workspace: String) -> Result<Workspace, WorkspaceError> {
        self.manager.abort_update(project, workspace)
    }

    /// Park: keeps the branch, stops the dev server and frees the worktree. `unsaved` says
    /// what to do with unsaved changes: `Ask` refuses with `UnsavedChanges` so the UI can
    /// ask, `Save` saves them first, `Discard` throws them away. Refused with `Conflicts`
    /// while an update is stopped. Returns the workspace, now `Parked`.
    pub fn park(&self, project: String, workspace: String, unsaved: UnsavedChoice) -> Result<Workspace, WorkspaceError> {
        self.manager.park(project, workspace, unsaved)
    }

    /// Resume: checks a parked workspace's branch out again in its worktree, and starts its
    /// dev server when asked (dependencies are installed again first).
    pub fn resume(&self, project: String, workspace: String, start_dev_server: bool) -> Result<Workspace, WorkspaceError> {
        self.manager.resume(project, workspace, start_dev_server)
    }

    /// Open locally: a workspace for a branch that exists already: a teammate's or a cloud
    /// agent's on GitHub (see `remote_branches`), or a local one. Fetches it first. A branch
    /// that already has a workspace returns that workspace, resumed when it was parked. To
    /// open a workspace in an editor, use its `path`.
    pub fn open_locally(&self, project: String, branch: String, start_dev_server: bool) -> Result<Workspace, WorkspaceError> {
        self.manager.open_locally(project, branch, start_dev_server)
    }

    /// Attaches a workspace to a ticket (None detaches) and, with `title`, renames it. The
    /// branch keeps its name.
    pub fn set_ticket(&self, project: String, workspace: String, ticket: Option<String>, title: Option<String>) -> Result<Workspace, WorkspaceError> {
        self.manager.set_ticket(project, workspace, ticket, title)
    }

    /// Discard the workspace: stops its dev server and deletes its worktree and local branch.
    /// When that would lose unsaved changes or commits that are not on GitHub, it refuses
    /// with `ConfirmationNeeded` (with the counts, and a message to show) unless `confirm`.
    /// The branch on GitHub and a pull request are left alone.
    pub fn discard(&self, project: String, workspace: String, confirm: bool) -> Result<(), WorkspaceError> {
        self.manager.discard(project, workspace, confirm)
    }

    /// Discard unsaved changes and keep the workspace: changed files go back to the last
    /// commit and new files are deleted. `paths` (as in `ChangedFile.path`) empty means all.
    /// Refuses with `ConfirmationNeeded` unless `confirm`. Works on base too.
    pub fn discard_changes(&self, project: String, workspace: String, paths: Vec<String>, confirm: bool) -> Result<Workspace, WorkspaceError> {
        self.manager.discard_changes(project, workspace, paths, confirm)
    }

    // ───────────────────────────── dev servers ─────────────────────────────

    /// Starts the workspace's dev server (base can have one too) and returns at once with
    /// its state, `Installing` or `Starting`; `WorkspaceListener.dev_server_changed` says
    /// when it is `Running` (its port accepts connections; open `DevServer.url`) or
    /// `Failed`. Dependencies are installed first when `node_modules` is missing. Already
    /// running: returns it as it is. `DevServer` error when the project has no dev command.
    pub fn start_dev_server(&self, project: String, workspace: String) -> Result<DevServer, WorkspaceError> {
        self.manager.start_dev_server(project, workspace)
    }

    /// Stops the dev server and everything it started; returns once it is gone (at most a
    /// few seconds).
    pub fn stop_dev_server(&self, project: String, workspace: String) -> Result<DevServer, WorkspaceError> {
        self.manager.stop_dev_server(project, workspace)
    }

    /// Stops the dev server and starts it again, on a new port.
    pub fn restart_dev_server(&self, project: String, workspace: String) -> Result<DevServer, WorkspaceError> {
        self.manager.restart_dev_server(project, workspace)
    }

    /// The dev server's state now.
    pub fn dev_server(&self, project: String, workspace: String) -> Result<DevServer, WorkspaceError> {
        self.manager.dev_server(project, workspace)
    }

    /// The last `max_lines` lines the dev server printed (stdout, stderr and the install
    /// before it), oldest first. The core keeps the last 500.
    pub fn dev_server_output(&self, project: String, workspace: String, max_lines: u32) -> Result<Vec<String>, WorkspaceError> {
        self.manager.dev_server_output(project, workspace, max_lines)
    }

    /// Stops every dev server. Call it when the app quits.
    pub fn shutdown(&self) {
        self.manager.shutdown();
    }
}
