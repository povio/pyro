//! Workspaces on real git: a temporary repository with a bare "remote", no network, no `gh`
//! (one test uses a fake `gh` script). A "teammate" is a second clone of the remote.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::workspace::{
    ChangeStatus, ConflictKind, DevServer, DevServerStatus, Manager, Options, PackageManager, PullRequestState, PushOutcome, Resolution, StartWork, UnsavedChoice, UpdateOutcome, WorkspaceError, WorkspaceKind,
    WorkspaceListener, WorkspaceStatus,
};

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A temporary folder, removed when dropped.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pyro-studio-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // macOS: /var is a link to /private/var, and git prints the real path.
        Temp(dir.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} in {}: {}", dir.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

/// A project folder cloned from a bare remote with one commit on `main`, and a manager.
struct Fixture {
    temp: Temp,
    manager: Manager,
    project: String,
    repo: PathBuf,
    remote: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        Self::with_gh(None)
    }

    fn with_gh(gh: Option<String>) -> Fixture {
        let temp = Temp::new();
        let remote = temp.0.join("remote.git");
        let repo = temp.0.join("acme-app");
        git(&temp.0, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        git(&temp.0, &["clone", "-q", "remote.git", "acme-app"]);
        for (key, value) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")] {
            git(&repo, &["config", key, value]);
        }
        write(&repo, "pricing.txt", "title: Pricing\npadding: 16\ncolor: blue\n");
        write(&repo, "README.md", "# Acme\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "First"]);
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["remote", "set-head", "origin", "main"]);
        let manager = Manager::new(Options { data_dir: Some(temp.0.join("data")), git: None, gh: Some(gh.unwrap_or_else(|| "gh-is-not-installed-here".into())) });
        let project = manager.open_project(repo.to_string_lossy().into_owned()).unwrap().id;
        Fixture { temp, manager, project, repo, remote }
    }

    fn start(&self, title: &str, ticket: Option<&str>) -> (String, PathBuf) {
        let ws = self.manager.start_work(self.project.clone(), StartWork { title: title.into(), ticket: ticket.map(str::to_string), ..Default::default() }).unwrap();
        let path = PathBuf::from(ws.path.clone().unwrap());
        (ws.id, path)
    }

    fn ws(&self, id: &str) -> pyro_studio::workspace::Workspace {
        self.manager.workspace(self.project.clone(), id.into()).unwrap()
    }

    /// A second clone of the remote: someone else's machine.
    fn teammate(&self) -> PathBuf {
        let dir = self.temp.0.join("teammate");
        if !dir.exists() {
            git(&self.temp.0, &["clone", "-q", "remote.git", "teammate"]);
            for (key, value) in [("user.name", "Mate"), ("user.email", "mate@example.com"), ("commit.gpgsign", "false")] {
                git(&dir, &["config", key, value]);
            }
        }
        git(&dir, &["fetch", "-q", "origin"]);
        dir
    }

    /// The teammate commits a change of `file` on `branch` and pushes it.
    fn teammate_pushes(&self, branch: &str, file: &str, text: &str) {
        let dir = self.teammate();
        git(&dir, &["checkout", "-q", "-B", branch, &format!("origin/{branch}")]);
        write(&dir, file, text);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", &format!("Teammate changes {file}")]);
        git(&dir, &["push", "-q", "origin", branch]);
    }
}

#[test]
fn open_project_detects_the_repository() {
    let f = Fixture::new();
    write(&f.repo, "package.json", r#"{"scripts":{"dev":"vite"}}"#);
    write(&f.repo, "bun.lock", "");
    let p = f.manager.project(f.project.clone()).unwrap();
    assert_eq!((p.id.as_str(), p.name.as_str(), p.base_branch.as_str()), ("acme-app", "acme-app", "main"));
    assert_eq!(p.package_manager, Some(PackageManager::Bun));
    assert_eq!(p.dev_command.as_deref(), Some("bun run dev --port {port}"));
    assert_eq!(p.current_workspace, "main");
    assert_eq!(p.github, None);

    // A folder inside the repository opens the same project; a plain folder is refused.
    std::fs::create_dir_all(f.repo.join("src")).unwrap();
    assert_eq!(f.manager.open_project(f.repo.join("src").to_string_lossy().into_owned()).unwrap().id, p.id);
    let plain = f.temp.0.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(matches!(f.manager.open_project(plain.to_string_lossy().into_owned()), Err(WorkspaceError::NotARepository { .. })));

    // The list survives a restart of the app.
    let again = Manager::new(Options { data_dir: Some(f.temp.0.join("data")), ..Default::default() });
    assert_eq!(again.list_projects().iter().map(|p| p.id.clone()).collect::<Vec<_>>(), vec!["acme-app"]);

    // Cloning needs gh, and says so in words.
    let err = f.manager.clone_project("povio/acme".into(), None).unwrap_err();
    assert!(matches!(err, WorkspaceError::GitHubUnavailable { .. }), "{err:?}");
    assert!(err.message().contains("not installed"));
}

#[test]
fn start_work_edit_list_and_save() {
    let f = Fixture::new();
    let (id, dir) = f.start("Bulk invites for admins", Some("ACME-151"));
    assert_eq!(id, "acme-151");
    let ws = f.ws(&id);
    assert_eq!(ws.branch, "studio/acme-151-bulk-invites-admins");
    assert_eq!((ws.kind, ws.status, ws.read_only, ws.current), (WorkspaceKind::Ticket, WorkspaceStatus::Active, false, true));
    assert_eq!((ws.ahead, ws.behind, ws.unpushed, ws.incoming, ws.published), (0, 0, 0, 0, false));
    assert!(dir.starts_with(f.temp.0.join("data/worktrees/acme-app")), "{}", dir.display());
    assert_eq!(git(&dir, &["symbolic-ref", "--short", "HEAD"]), ws.branch);

    // A ticket has one workspace.
    let again = f.manager.start_work(f.project.clone(), StartWork { title: "Other".into(), ticket: Some("acme-151".into()), ..Default::default() });
    assert!(matches!(again, Err(WorkspaceError::AlreadyExists { .. })));

    // Edit: unsaved changes with their status. Base stays clean.
    write(&dir, "pricing.txt", "title: Pricing\npadding: 12\ncolor: blue\n");
    write(&dir, "src/invites.txt", "invite\n");
    std::fs::remove_file(dir.join("README.md")).unwrap();
    let ws = f.ws(&id);
    let mut changed: Vec<_> = ws.changed_files.iter().map(|c| (c.path.as_str(), c.status)).collect();
    changed.sort_by_key(|c| c.0);
    assert_eq!(changed, vec![("README.md", ChangeStatus::Deleted), ("pricing.txt", ChangeStatus::Modified), ("src/invites.txt", ChangeStatus::Added)]);
    let list = f.manager.list_workspaces(f.project.clone()).unwrap();
    assert_eq!(list.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), vec!["main", "acme-151"]);
    assert!(list[0].read_only && list[0].changed_files.is_empty() && list[0].kind == WorkspaceKind::Base);

    // Save: one commit, pushed to the remote.
    let saved = f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    assert_eq!(saved.push, PushOutcome::Pushed, "{:?}", saved.push_message);
    assert_eq!(saved.files, 3);
    assert_eq!(saved.message.as_deref(), Some("Update README.md and 2 more files"));
    let ws = f.ws(&id);
    assert!(ws.changed_files.is_empty());
    assert_eq!((ws.ahead, ws.unpushed, ws.published), (1, 0, true));
    assert_eq!(git(&f.remote, &["rev-parse", "--short", &ws.branch]), saved.commit.clone().unwrap());
    assert_eq!(ws.head, saved.commit);

    // Saving with nothing to save is not an error.
    let nothing = f.manager.save(f.project.clone(), id.clone(), Some("Nothing".into())).unwrap();
    assert_eq!((nothing.commit, nothing.push), (None, PushOutcome::UpToDate));

    // A message of your own.
    write(&dir, "pricing.txt", "title: Plans\npadding: 12\ncolor: blue\n");
    let saved = f.manager.save(f.project.clone(), id.clone(), Some("Rename the page".into())).unwrap();
    assert_eq!(saved.message.as_deref(), Some("Rename the page"));
    assert_eq!(git(&f.remote, &["log", "-1", "--format=%s", &ws.branch]), "Rename the page");

    // Sharing without gh fails in words, after the push.
    let err = f.manager.share(f.project.clone(), id.clone(), None, None, false).unwrap_err();
    assert!(matches!(err, WorkspaceError::GitHubUnavailable { .. }), "{err:?}");
    // Base cannot be saved to.
    assert!(matches!(f.manager.save(f.project.clone(), "main".into(), None), Err(WorkspaceError::BaseIsReadOnly { .. })));
}

#[test]
fn first_edit_on_base_moves_into_a_new_workspace() {
    let f = Fixture::new();
    write(&f.repo, "pricing.txt", "title: Pricing\npadding: 8\ncolor: blue\n");
    write(&f.repo, "notes.txt", "new file\n");
    assert_eq!(f.ws("main").changed_files.len(), 2);
    let ws = f.manager.start_work(f.project.clone(), StartWork { title: "Pricing polish".into(), carry_base_edits: true, ..Default::default() }).unwrap();
    assert_eq!((ws.id.as_str(), ws.branch.as_str(), ws.kind), ("pricing-polish", "studio/pricing-polish", WorkspaceKind::Scratch));
    assert_eq!(ws.changed_files.len(), 2);
    let dir = PathBuf::from(ws.path.unwrap());
    assert!(read(&dir, "pricing.txt").contains("padding: 8"));
    assert_eq!(read(&dir, "notes.txt"), "new file\n");
    // Base is clean again.
    assert!(f.ws("main").changed_files.is_empty());
    assert!(read(&f.repo, "pricing.txt").contains("padding: 16"));
    assert!(git(&f.repo, &["stash", "list"]).is_empty());
}

#[test]
fn switching_keeps_unsaved_edits() {
    let f = Fixture::new();
    let (a, a_dir) = f.start("First thing", None);
    let (b, b_dir) = f.start("Second thing", None);
    write(&a_dir, "pricing.txt", "a's edit\n");
    write(&b_dir, "pricing.txt", "b's edit\n");
    for id in [&a, &b, &"main".to_string(), &a] {
        let ws = f.manager.select_workspace(f.project.clone(), id.clone()).unwrap();
        assert!(ws.current);
    }
    assert_eq!(f.manager.project(f.project.clone()).unwrap().current_workspace, a);
    assert_eq!(read(&a_dir, "pricing.txt"), "a's edit\n");
    assert_eq!(read(&b_dir, "pricing.txt"), "b's edit\n");
    assert_eq!((f.ws(&a).changed_files.len(), f.ws(&b).changed_files.len(), f.ws("main").changed_files.len()), (1, 1, 0));
    assert!(read(&f.repo, "pricing.txt").contains("padding: 16"));
}

#[test]
fn update_from_main_without_a_conflict() {
    let f = Fixture::new();
    let (id, dir) = f.start("Pricing polish", None);
    write(&dir, "pricing.txt", "title: Pricing\npadding: 12\ncolor: blue\n");
    f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    // An unsaved edit that must survive the update.
    write(&dir, "draft.txt", "unsaved\n");
    write(&dir, "pricing.txt", "title: Pricing\npadding: 12\ncolor: green\n");

    f.teammate_pushes("main", "README.md", "# Acme\nNow with docs.\n");
    // Nothing is known until someone looks.
    assert_eq!(f.ws(&id).behind, 0);
    let refreshed = f.manager.refresh(f.project.clone()).unwrap();
    let ws = refreshed.workspaces.iter().find(|w| w.id == id).unwrap();
    assert_eq!((ws.ahead, ws.behind), (1, 1));
    // gh is missing: said, not fatal.
    assert_eq!(refreshed.problems.len(), 1, "{:?}", refreshed.problems);

    let result = f.manager.update_from_base(f.project.clone(), id.clone()).unwrap();
    assert_eq!((result.outcome, result.commits, result.pushed), (UpdateOutcome::Updated, 1, true));
    assert!(read(&dir, "README.md").contains("Now with docs."));
    let ws = f.ws(&id);
    assert_eq!((ws.behind, ws.unpushed, ws.update_in_progress), (0, 0, false));
    let mut unsaved: Vec<_> = ws.changed_files.iter().map(|c| c.path.as_str()).collect();
    unsaved.sort();
    assert_eq!(unsaved, vec!["draft.txt", "pricing.txt"]);
    assert!(read(&dir, "pricing.txt").contains("color: green"));

    let again = f.manager.update_from_base(f.project.clone(), id).unwrap();
    assert_eq!(again.outcome, UpdateOutcome::UpToDate);
}

#[test]
fn update_from_main_with_a_conflict_can_be_aborted_or_finished() {
    let f = Fixture::new();
    let (id, dir) = f.start("Pricing polish", None);
    write(&dir, "pricing.txt", "title: Pricing\npadding: 12\ncolor: blue\n");
    f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    f.teammate_pushes("main", "pricing.txt", "title: Pricing\npadding: 24\ncolor: blue\n");

    let result = f.manager.update_from_base(f.project.clone(), id.clone()).unwrap();
    assert_eq!(result.outcome, UpdateOutcome::Conflicts);
    assert_eq!(result.conflicts.len(), 1);
    let c = &result.conflicts[0];
    assert_eq!((c.path.as_str(), c.kind, c.places), ("pricing.txt", ConflictKind::BothChanged, 1));
    assert_eq!(c.description, "Both main and this workspace changed pricing.txt in the same place.");
    let ws = f.ws(&id);
    assert!(ws.update_in_progress);
    assert_eq!(ws.conflicts, result.conflicts);
    assert!(ws.changed_files.iter().any(|c| c.path == "pricing.txt" && c.status == ChangeStatus::Conflicted));

    // While it is stopped: no save, no park, no finishing.
    assert!(matches!(f.manager.save(f.project.clone(), id.clone(), None), Err(WorkspaceError::Conflicts { .. })));
    assert!(matches!(f.manager.park(f.project.clone(), id.clone(), UnsavedChoice::Discard), Err(WorkspaceError::Conflicts { .. })));
    match f.manager.continue_update(f.project.clone(), id.clone()) {
        Err(WorkspaceError::Conflicts { files, .. }) => assert_eq!(files, vec!["pricing.txt"]),
        other => panic!("{other:?}"),
    }
    assert!(matches!(f.manager.resolve_conflict(f.project.clone(), id.clone(), "pricing.txt".into(), Resolution::AsEdited), Err(WorkspaceError::Invalid { .. })));

    // Abort: exactly as before.
    let ws = f.manager.abort_update(f.project.clone(), id.clone()).unwrap();
    assert!(!ws.update_in_progress && ws.changed_files.is_empty() && ws.conflicts.is_empty());
    assert_eq!((ws.ahead, ws.behind), (1, 1));
    assert!(read(&dir, "pricing.txt").contains("padding: 12"));

    // Again, and take main's.
    assert_eq!(f.manager.update_from_base(f.project.clone(), id.clone()).unwrap().outcome, UpdateOutcome::Conflicts);
    let left = f.manager.resolve_conflict(f.project.clone(), id.clone(), "pricing.txt".into(), Resolution::TakeTheirs).unwrap();
    assert!(left.is_empty());
    let done = f.manager.continue_update(f.project.clone(), id.clone()).unwrap();
    assert_eq!((done.outcome, done.commits, done.pushed), (UpdateOutcome::Updated, 1, true));
    let ws = f.ws(&id);
    assert!(!ws.update_in_progress && ws.changed_files.is_empty());
    assert_eq!((ws.behind, ws.unpushed), (0, 0));
    assert!(read(&dir, "pricing.txt").contains("padding: 24"));
}

#[test]
fn conflict_keep_mine_and_edited_by_hand() {
    let f = Fixture::new();
    let (id, dir) = f.start("Pricing polish", None);
    write(&dir, "pricing.txt", "title: Pricing\npadding: 12\ncolor: blue\n");
    write(&dir, "README.md", "# Acme, mine\n");
    f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    f.teammate_pushes("main", "pricing.txt", "title: Pricing\npadding: 24\ncolor: blue\n");
    f.teammate_pushes("main", "README.md", "# Acme, theirs\n");

    let result = f.manager.update_from_base(f.project.clone(), id.clone()).unwrap();
    assert_eq!((result.outcome, result.commits, result.conflicts.len()), (UpdateOutcome::Conflicts, 2, 2));
    let left = f.manager.resolve_conflict(f.project.clone(), id.clone(), "pricing.txt".into(), Resolution::KeepMine).unwrap();
    assert_eq!(left.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["README.md"]);
    write(&dir, "README.md", "# Acme, ours together\n");
    assert!(f.manager.resolve_conflict(f.project.clone(), id.clone(), "README.md".into(), Resolution::AsEdited).unwrap().is_empty());
    // Save finishes a resolved update too.
    let saved = f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    assert_eq!(saved.push, PushOutcome::Pushed);
    assert!(saved.message.unwrap().starts_with("Update from main"));
    assert!(read(&dir, "pricing.txt").contains("padding: 12"));
    assert_eq!(read(&dir, "README.md"), "# Acme, ours together\n");
    let ws = f.ws(&id);
    assert_eq!((ws.update_in_progress, ws.behind, ws.unpushed), (false, 0, 0));
}

#[test]
fn pull_a_teammates_commits() {
    let f = Fixture::new();
    let (id, dir) = f.start("Shared work", None);
    write(&dir, "a.txt", "mine\n");
    f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    let branch = f.ws(&id).branch;
    f.teammate_pushes(&branch, "b.txt", "theirs\n");

    // A local commit while the teammate's is not here: Save commits, and says pull first.
    write(&dir, "c.txt", "mine again\n");
    let saved = f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    assert!(saved.commit.is_some());
    assert_eq!(saved.push, PushOutcome::PullFirst);
    let ws = f.ws(&id);
    assert_eq!((ws.unpushed, ws.incoming), (1, 1));

    let pulled = f.manager.pull(f.project.clone(), id.clone()).unwrap();
    assert_eq!((pulled.outcome, pulled.commits, pulled.pushed), (UpdateOutcome::Updated, 1, true));
    assert_eq!(read(&dir, "b.txt"), "theirs\n");
    let ws = f.ws(&id);
    assert_eq!((ws.unpushed, ws.incoming), (0, 0));
    assert_eq!(f.manager.pull(f.project.clone(), id).unwrap().outcome, UpdateOutcome::UpToDate);
}

#[test]
fn park_and_resume() {
    let f = Fixture::new();
    let (id, dir) = f.start("Pricing polish", None);
    write(&dir, "pricing.txt", "parked edit\n");

    // Unsaved changes: the UI has to ask.
    match f.manager.park(f.project.clone(), id.clone(), UnsavedChoice::Ask) {
        Err(WorkspaceError::UnsavedChanges { count, .. }) => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }
    let ws = f.manager.park(f.project.clone(), id.clone(), UnsavedChoice::Save).unwrap();
    assert_eq!((ws.status, ws.path.clone(), ws.current), (WorkspaceStatus::Parked, None, false));
    assert_eq!((ws.ahead, ws.unpushed, ws.published), (1, 0, true));
    assert!(!dir.exists());
    assert!(git(&f.repo, &["branch", "--list", &ws.branch]).contains(&ws.branch));
    // Parked: nothing to save, no dev server.
    assert!(matches!(f.manager.save(f.project.clone(), id.clone(), None), Err(WorkspaceError::Parked { .. })));
    assert!(matches!(f.manager.start_dev_server(f.project.clone(), id.clone()), Err(WorkspaceError::Parked { .. })));
    assert_eq!(f.manager.list_workspaces(f.project.clone()).unwrap().len(), 2);

    let ws = f.manager.resume(f.project.clone(), id.clone(), false).unwrap();
    assert_eq!(ws.status, WorkspaceStatus::Active);
    assert_eq!(read(&dir, "pricing.txt"), "parked edit\n");
    assert!(ws.changed_files.is_empty());

    // Park and throw the edit away.
    write(&dir, "pricing.txt", "thrown away\n");
    f.manager.park(f.project.clone(), id.clone(), UnsavedChoice::Discard).unwrap();
    f.manager.resume(f.project.clone(), id, false).unwrap();
    assert_eq!(read(&dir, "pricing.txt"), "parked edit\n");
}

#[test]
fn discard_asks_before_losing_work() {
    let f = Fixture::new();
    // Nothing to lose: no confirmation needed.
    let (empty, empty_dir) = f.start("Empty", None);
    f.manager.discard(f.project.clone(), empty.clone(), false).unwrap();
    assert!(!empty_dir.exists());
    assert!(matches!(f.manager.workspace(f.project.clone(), empty), Err(WorkspaceError::NotFound { .. })));
    assert!(git(&f.repo, &["branch", "--list", "studio/empty"]).is_empty());

    let (id, dir) = f.start("Pricing polish", None);
    let branch = f.ws(&id).branch;
    write(&dir, "pricing.txt", "saved\n");
    f.manager.save(f.project.clone(), id.clone(), None).unwrap();
    // Everything is on the remote: nothing to lose either, but add unsaved and unpushed work.
    write(&dir, "pricing.txt", "committed, not pushed\n");
    git(&dir, &["commit", "-q", "-am", "Local only"]);
    write(&dir, "new.txt", "unsaved\n");
    match f.manager.discard(f.project.clone(), id.clone(), false) {
        Err(WorkspaceError::ConfirmationNeeded { unsaved, unpushed, message }) => {
            assert_eq!((unsaved, unpushed), (1, 1));
            assert_eq!(message, "Discarding \"Pricing polish\" throws away 1 unsaved change and 1 commit that is not on GitHub. This cannot be undone.");
        }
        other => panic!("{other:?}"),
    }
    assert!(dir.exists());

    // Discarding only the unsaved changes keeps the workspace.
    assert!(matches!(f.manager.discard_changes(f.project.clone(), id.clone(), vec![], false), Err(WorkspaceError::ConfirmationNeeded { unsaved: 1, .. })));
    write(&dir, "pricing.txt", "another unsaved\n");
    let ws = f.manager.discard_changes(f.project.clone(), id.clone(), vec!["new.txt".into()], true).unwrap();
    assert_eq!(ws.changed_files.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["pricing.txt"]);
    let ws = f.manager.discard_changes(f.project.clone(), id.clone(), vec![], true).unwrap();
    assert!(ws.changed_files.is_empty());
    assert_eq!(read(&dir, "pricing.txt"), "committed, not pushed\n");

    // Still one commit that is not pushed.
    assert!(matches!(f.manager.discard(f.project.clone(), id.clone(), false), Err(WorkspaceError::ConfirmationNeeded { unsaved: 0, unpushed: 1, .. })));
    f.manager.discard(f.project.clone(), id.clone(), true).unwrap();
    assert!(!dir.exists());
    assert!(git(&f.repo, &["branch", "--list", &branch]).is_empty());
    assert_eq!(f.manager.list_workspaces(f.project.clone()).unwrap().len(), 1);
    // The branch on the remote is left alone.
    assert!(!git(&f.remote, &["branch", "--list", &branch]).is_empty());
    assert!(matches!(f.manager.discard(f.project.clone(), "main".into(), true), Err(WorkspaceError::BaseIsReadOnly { .. })));
}

#[test]
fn open_a_teammates_branch_locally_and_make_a_variant() {
    let f = Fixture::new();
    let mate = f.teammate();
    git(&mate, &["checkout", "-q", "-b", "robodev/acme-163", "origin/main"]);
    write(&mate, "agent.txt", "by the agent\n");
    git(&mate, &["add", "-A"]);
    git(&mate, &["commit", "-q", "-m", "Agent work"]);
    git(&mate, &["push", "-q", "origin", "robodev/acme-163"]);

    f.manager.refresh(f.project.clone()).unwrap();
    assert_eq!(f.manager.remote_branches(f.project.clone()).unwrap(), vec!["robodev/acme-163"]);
    let ws = f.manager.open_locally(f.project.clone(), "robodev/acme-163".into(), false).unwrap();
    assert_eq!((ws.id.as_str(), ws.ahead, ws.unpushed, ws.published), ("acme-163", 1, 0, true));
    let dir = PathBuf::from(ws.path.unwrap());
    assert_eq!(read(&dir, "agent.txt"), "by the agent\n");
    assert!(f.manager.remote_branches(f.project.clone()).unwrap().is_empty());
    // Opening it again gives the same workspace.
    assert_eq!(f.manager.open_locally(f.project.clone(), "robodev/acme-163".into(), false).unwrap().id, "acme-163");
    let ws = f.manager.set_ticket(f.project.clone(), "acme-163".into(), Some("ACME-163".into()), Some("Agent's work".into())).unwrap();
    assert_eq!((ws.kind, ws.title.as_str(), ws.ticket.as_deref()), (WorkspaceKind::Ticket, "Agent's work", Some("ACME-163")));

    // A variant starts from its parent's branch and is compared with it.
    let variant = f.manager.start_work(f.project.clone(), StartWork { title: "Dense cards".into(), parent: Some("acme-163".into()), ..Default::default() }).unwrap();
    assert_eq!((variant.kind, variant.branch.as_str(), variant.base.as_str(), variant.ahead), (WorkspaceKind::Variant, "variant/dense-cards", "robodev/acme-163", 0));
    assert_eq!(read(Path::new(&variant.path.unwrap()), "agent.txt"), "by the agent\n");
    assert!(matches!(f.manager.open_locally(f.project.clone(), "no/such".into(), false), Err(WorkspaceError::NotFound { .. })));
}

/// A stand-in for the GitHub CLI: answers `pr view`, `pr create`, `pr review` and `pr merge`
/// from a file beside it, and "merges" by pushing the branch to main in the bare remote.
const FAKE_GH: &str = r#"#!/bin/sh
state="$(dirname "$0")/pr-state"
echo "$@" >> "$(dirname "$0")/gh-calls"
case "$1 $2" in
  "pr view")
    if [ ! -f "$state" ]; then echo 'no pull requests found for branch "'"$3"'"' >&2; exit 1; fi
    echo '{"number":7,"url":"https://github.com/acme/app/pull/7","title":"Pricing polish","state":"'"$(cat "$state")"'","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"},{"status":"IN_PROGRESS","conclusion":""}]}'
    ;;
  "pr create") echo OPEN > "$state"; echo "https://github.com/acme/app/pull/7" ;;
  "pr review") exit 1 ;;
  "pr merge")
    branch=$(git for-each-ref --format='%(refname:short)' refs/heads/studio | head -1)
    git push -q origin "$branch:main" && echo MERGED > "$state"
    ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#;

#[test]
fn share_and_sign_off_through_gh() {
    use std::os::unix::fs::PermissionsExt;
    let bin = Temp::new();
    let gh = bin.0.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let f = Fixture::with_gh(Some(gh.to_string_lossy().into_owned()));
    let (id, dir) = f.start("Pricing polish", None);
    let branch = f.ws(&id).branch;

    // Nothing to share yet; then unsaved changes have to be saved first.
    assert!(matches!(f.manager.share(f.project.clone(), id.clone(), None, None, false), Err(WorkspaceError::Invalid { .. })));
    write(&dir, "pricing.txt", "title: Pricing\npadding: 12\ncolor: blue\n");
    assert!(matches!(f.manager.share(f.project.clone(), id.clone(), None, None, false), Err(WorkspaceError::UnsavedChanges { count: 1, .. })));
    assert!(matches!(f.manager.sign_off(f.project.clone(), id.clone(), true), Err(WorkspaceError::UnsavedChanges { .. })));
    git(&dir, &["commit", "-q", "-am", "Tighter padding"]);

    // Share pushes and opens the pull request; a second Share returns the same one.
    let pr = f.manager.share(f.project.clone(), id.clone(), None, Some("Body".into()), false).unwrap();
    assert_eq!((pr.number, pr.state, pr.url.as_str()), (7, PullRequestState::Open, "https://github.com/acme/app/pull/7"));
    assert_eq!(git(&f.remote, &["log", "-1", "--format=%s", &branch]), "Tighter padding");
    assert_eq!(f.manager.share(f.project.clone(), id.clone(), None, None, false).unwrap(), pr);
    let calls = read(&bin.0, "gh-calls");
    assert_eq!(calls.matches("pr create").count(), 1, "{calls}");
    assert!(calls.contains(&format!("pr create --base main --head {branch} --title Pricing polish --body Body")), "{calls}");
    assert_eq!(f.ws(&id).pull_request, Some(pr));

    // A check is still running: sign off asks first.
    match f.manager.sign_off(f.project.clone(), id.clone(), false) {
        Err(WorkspaceError::ConfirmationNeeded { message, .. }) => assert_eq!(message, "Sign off anyway? On this pull request checks are still running."),
        other => panic!("{other:?}"),
    }
    let merged = f.manager.sign_off(f.project.clone(), id.clone(), true).unwrap();
    assert_eq!(merged.state, PullRequestState::Merged);
    // The workspace is gone, and the project's folder has the work.
    assert!(!dir.exists());
    assert!(git(&f.repo, &["branch", "--list", &branch]).is_empty());
    assert!(git(&f.remote, &["branch", "--list", &branch]).is_empty());
    assert_eq!(f.manager.list_workspaces(f.project.clone()).unwrap().len(), 1);
    assert!(read(&f.repo, "pricing.txt").contains("padding: 12"));
}

#[derive(Default)]
struct Recorder {
    states: Mutex<Vec<(String, DevServerStatus)>>,
    lines: Mutex<Vec<String>>,
    changed: AtomicU32,
}

impl WorkspaceListener for Recorder {
    fn projects_changed(&self) {}
    fn workspaces_changed(&self, _project: String) {
        self.changed.fetch_add(1, Ordering::SeqCst);
    }
    fn dev_server_changed(&self, _project: String, workspace: String, server: DevServer) {
        self.states.lock().unwrap().push((workspace, server.status));
    }
    fn dev_server_output(&self, _project: String, _workspace: String, lines: Vec<String>) {
        self.lines.lock().unwrap().extend(lines);
    }
    fn progress(&self, _project: String, _workspace: String, _step: String) {}
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn connects(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300)).is_ok()
}

/// A dev command that prints a line and then listens on the port it is given.
const FAKE_DEV: &str = "echo \"fake dev server on {port} (PORT=$PORT)\"; exec python3 -u -m http.server {port} --bind 127.0.0.1";

#[test]
fn dev_servers_start_become_ready_and_stop() {
    if !Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: python3 is needed for the fake dev server");
        return;
    }
    let f = Fixture::new();
    let recorder = Arc::new(Recorder::default());
    f.manager.set_listener(Some(recorder.clone()));
    // No dev command: said in words.
    assert!(matches!(f.manager.start_dev_server(f.project.clone(), "main".into()), Err(WorkspaceError::DevServer { .. })));
    f.manager.set_dev_command(f.project.clone(), Some(FAKE_DEV.into())).unwrap();

    let (a, _) = f.start("First thing", None);
    let (b, b_dir) = f.start("Second thing", None);
    assert!(recorder.changed.load(Ordering::SeqCst) >= 2);
    let started = f.manager.start_dev_server(f.project.clone(), a.clone()).unwrap();
    assert_eq!(started.status, DevServerStatus::Starting);
    f.manager.start_dev_server(f.project.clone(), b.clone()).unwrap();
    wait_for("both servers", || [&a, &b].iter().all(|id| f.ws(id).dev_server.status == DevServerStatus::Running));
    let (sa, sb) = (f.ws(&a).dev_server, f.ws(&b).dev_server);
    let (pa, pb) = (sa.port.unwrap(), sb.port.unwrap());
    assert_ne!(pa, pb);
    assert_eq!(sa.url.as_deref(), Some(format!("http://localhost:{pa}/").as_str()));
    assert!(connects(pa) && connects(pb));
    // Starting a running server changes nothing.
    assert_eq!(f.manager.start_dev_server(f.project.clone(), a.clone()).unwrap().port, Some(pa));

    // Output is kept and sent to the listener.
    let expected = format!("fake dev server on {pa} (PORT={pa})");
    wait_for("output", || recorder.lines.lock().unwrap().contains(&expected));
    let output = f.manager.dev_server_output(f.project.clone(), a.clone(), 100).unwrap();
    assert!(output.contains(&expected), "{output:?}");
    assert!(recorder.states.lock().unwrap().contains(&(a.clone(), DevServerStatus::Running)));

    // Switching workspaces leaves both servers and an unsaved edit alone.
    write(&b_dir, "pricing.txt", "unsaved in b\n");
    f.manager.select_workspace(f.project.clone(), a.clone()).unwrap();
    f.manager.select_workspace(f.project.clone(), b.clone()).unwrap();
    assert!(connects(pa) && connects(pb));
    assert_eq!(read(&b_dir, "pricing.txt"), "unsaved in b\n");

    // Restart: a new process; stop: the port is closed.
    let pid = sa.pid.unwrap();
    f.manager.restart_dev_server(f.project.clone(), a.clone()).unwrap();
    wait_for("restart", || f.ws(&a).dev_server.status == DevServerStatus::Running);
    let again = f.ws(&a).dev_server;
    assert_ne!(again.pid.unwrap(), pid);
    assert!(!connects(pa) || again.port == Some(pa));
    let stopped = f.manager.stop_dev_server(f.project.clone(), a.clone()).unwrap();
    assert_eq!((stopped.status, stopped.url, stopped.pid), (DevServerStatus::Stopped, None, None));
    assert!(!connects(again.port.unwrap()));
    assert!(connects(pb));

    // Parking stops the workspace's server.
    f.manager.park(f.project.clone(), b.clone(), UnsavedChoice::Discard).unwrap();
    assert_eq!(f.ws(&b).dev_server.status, DevServerStatus::Stopped);
    assert!(!connects(pb));
}

#[test]
fn a_dev_server_that_exits_is_failed() {
    let f = Fixture::new();
    write(&f.repo, "package.json", r#"{"scripts":{"dev":"exit 3"}}"#);
    write(&f.repo, "package-lock.json", "{}");
    write(&f.repo, ".gitignore", "node_modules\n");
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "-q", "-m", "A package"]);
    // The command wins over package.json; the install (npm, by lockfile) is skipped once
    // node_modules is there.
    f.manager.set_dev_command(f.project.clone(), Some("echo starting; echo oops >&2; exit 3".into())).unwrap();
    std::fs::create_dir_all(f.repo.join("node_modules")).unwrap();
    f.manager.start_dev_server(f.project.clone(), "main".into()).unwrap();
    wait_for("failure", || f.ws("main").dev_server.status == DevServerStatus::Failed);
    let server = f.ws("main").dev_server;
    assert_eq!(server.message.as_deref(), Some("The dev server stopped by itself (exit code 3). See the output."));
    let output = f.manager.dev_server_output(f.project.clone(), "main".into(), 10).unwrap();
    assert!(output.contains(&"starting".to_string()) && output.contains(&"oops".to_string()), "{output:?}");
    // A failed server can be started again.
    f.manager.set_dev_command(f.project.clone(), Some("sleep 30".into())).unwrap();
    assert_eq!(f.manager.start_dev_server(f.project.clone(), "main".into()).unwrap().status, DevServerStatus::Starting);
    assert_eq!(f.manager.stop_dev_server(f.project.clone(), "main".into()).unwrap().status, DevServerStatus::Stopped);
}

/// A host app may block or ignore SIGTERM (the Swift app does); git then never sees its own helpers
/// end. The first push of a new branch is where that showed: Save hung for good.
#[test]
fn save_finishes_when_the_host_ignores_sigterm() {
    // Process-wide, so the other tests in this binary run under it too. That is the point.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
    // Leaked, so a hang fails the test instead of hanging it on the fixture's drop.
    let f: &'static Fixture = Box::leak(Box::new(Fixture::new()));
    let (id, dir) = f.start("Signals", Some("ACME-900"));
    write(&dir, "pricing.txt", "title: Pricing\npadding: 20\n");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(f.manager.save(f.project.clone(), id, None)).ok());
    let saved = rx.recv_timeout(Duration::from_secs(30)).expect("save did not finish").unwrap();
    assert_eq!(saved.push, PushOutcome::Pushed);
}

#[test]
fn keep_a_variant_merges_it_into_its_parent_and_discards_it() {
    let f = Fixture::new();
    let (parent, parent_dir) = f.start("Cards", None);
    let variant = f.manager.start_work(f.project.clone(), StartWork { title: "Dense".into(), parent: Some(parent.clone()), ..Default::default() }).unwrap();
    let vdir = PathBuf::from(variant.path.clone().unwrap());
    // Unsaved in the variant, and unsaved in the parent (it must stay unsaved).
    write(&vdir, "pricing.txt", "title: Pricing\npadding: 4\ncolor: blue\n");
    write(&parent_dir, "notes.txt", "parent scratch\n");
    let result = f.manager.keep_variant(f.project.clone(), variant.id.clone()).unwrap();
    assert_eq!((result.outcome, result.commits), (UpdateOutcome::Updated, 1));
    assert_eq!(read(&parent_dir, "pricing.txt"), "title: Pricing\npadding: 4\ncolor: blue\n");
    assert_eq!(read(&parent_dir, "notes.txt"), "parent scratch\n");
    let ids: Vec<String> = f.manager.list_workspaces(f.project.clone()).unwrap().into_iter().map(|w| w.id).collect();
    assert_eq!(ids, vec!["main".to_string(), parent.clone()]);
    assert!(!vdir.exists());
    assert!(git(&f.repo, &["branch", "--list", &variant.branch]).is_empty());
    assert_eq!(f.manager.project(f.project.clone()).unwrap().current_workspace, parent);
    // A workspace that is not a variant cannot be kept; neither can a variant of base.
    assert!(matches!(f.manager.keep_variant(f.project.clone(), parent.clone()), Err(WorkspaceError::Invalid { .. })));
    let of_base = f.manager.start_work(f.project.clone(), StartWork { title: "Of main".into(), parent: Some("main".into()), ..Default::default() }).unwrap();
    assert_eq!(of_base.kind, WorkspaceKind::Scratch);
}

#[test]
fn keep_a_conflicting_variant_stops_in_the_parent_and_keeps_the_variant() {
    let f = Fixture::new();
    let (parent, parent_dir) = f.start("Cards", None);
    let variant = f.manager.start_work(f.project.clone(), StartWork { title: "Dense".into(), parent: Some(parent.clone()), ..Default::default() }).unwrap();
    let vdir = PathBuf::from(variant.path.clone().unwrap());
    write(&parent_dir, "pricing.txt", "title: Pricing\npadding: 24\ncolor: blue\n");
    f.manager.save(f.project.clone(), parent.clone(), Some("Parent padding".into())).unwrap();
    write(&vdir, "pricing.txt", "title: Pricing\npadding: 4\ncolor: blue\n");
    let result = f.manager.keep_variant(f.project.clone(), variant.id.clone()).unwrap();
    assert_eq!(result.outcome, UpdateOutcome::Conflicts);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "pricing.txt");
    assert!(f.ws(&parent).update_in_progress);
    // The variant is still there, its work committed.
    assert!(vdir.exists());
    assert_eq!(f.ws(&variant.id).changed_files.len(), 0);
    // Resolve in favour of the variant, finish, then discard the variant.
    f.manager.resolve_conflict(f.project.clone(), parent.clone(), "pricing.txt".into(), Resolution::TakeTheirs).unwrap();
    f.manager.continue_update(f.project.clone(), parent.clone()).unwrap();
    assert_eq!(read(&parent_dir, "pricing.txt"), "title: Pricing\npadding: 4\ncolor: blue\n");
    f.manager.discard(f.project.clone(), variant.id.clone(), true).unwrap();
}
