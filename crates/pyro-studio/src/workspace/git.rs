//! Running `git` and `gh`, and reading what they print. No libgit2: Studio does what a person
//! at a terminal would do, so anything it leaves behind can be understood and fixed there.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use super::{ChangeStatus, ChangedFile, WorkspaceError};

/// The programs Studio runs and the `PATH` it runs them with.
#[derive(Clone, Debug)]
pub(crate) struct Tools {
    pub git: String,
    pub gh: String,
    /// `PATH` for child processes: the app's own, plus where developer tools usually are (an
    /// app started from the Dock gets a `PATH` without Homebrew, bun or asdf).
    pub path: OsString,
}

/// What a command printed and whether it succeeded.
pub(crate) struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    /// The command's own words about what went wrong.
    pub fn problem(&self) -> String {
        let err = self.stderr.trim();
        if err.is_empty() { self.stdout.trim().to_string() } else { err.to_string() }
    }
}

/// `PATH` with the usual developer tool directories appended.
pub(crate) fn tool_path() -> OsString {
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let mut extra = vec!["/opt/homebrew/bin".into(), "/usr/local/bin".into(), "/usr/bin".into(), "/bin".into()];
    if let Some(home) = home {
        for rel in [".bun/bin", ".asdf/shims", ".local/bin", ".cargo/bin", ".volta/bin", "Library/pnpm"] {
            extra.push(home.join(rel));
        }
    }
    for dir in extra {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

/// Whether `program` is in one of the directories of `path`.
pub(crate) fn on_path(path: &OsString, program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    std::env::split_paths(path).any(|dir| dir.join(program).is_file())
}

/// Gives a child an empty signal mask and the default action for the signals a host app may
/// block or ignore. Both are inherited across exec, and git ends its own helpers with SIGTERM:
/// with it blocked, `git fetch` waits for ever on a `git-upload-pack` that never exits.
pub(crate) fn default_signals(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `sigprocmask` and `signal` are async-signal-safe; the closure touches nothing else.
    unsafe {
        command.pre_exec(|| {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
                libc::signal(sig, libc::SIG_DFL);
            }
            Ok(())
        });
    }
}

/// The subcommands that only read the repository.
pub(crate) fn is_read_only(args: &[&str]) -> bool {
    let sub = args.first().copied().unwrap_or("");
    match sub {
        "status" | "rev-parse" | "rev-list" | "show-ref" | "for-each-ref" | "log" | "diff" | "show" | "cat-file" | "ls-files" | "merge-base" | "blame" | "describe" | "grep" | "ls-tree" | "name-rev" | "var" | "check-ignore" | "diff-tree" | "diff-files" | "diff-index" | "shortlog" | "count-objects" | "version" => true,
        "remote" => matches!(args.get(1).copied(), Some("get-url" | "-v" | "show") | None),
        "symbolic-ref" => args.iter().filter(|a| !a.starts_with('-')).count() <= 2,
        "worktree" => args.iter().any(|a| *a == "list"),
        "config" => args.iter().any(|a| matches!(*a, "--get" | "--get-all" | "--list" | "-l")),
        "branch" => args.iter().any(|a| matches!(*a, "--list" | "--show-current" | "-r" | "-a" | "--contains")),
        _ => false,
    }
}

/// The lock that orders the writing git commands of one repository (all of its worktrees: they share refs and the object store).
pub(crate) fn repo_lock(dir: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<std::path::PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = common_dir(dir);
    let mut map = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key).or_default().clone()
}

/// The repository's `.git` folder shared by its worktrees, found by reading `.git` files: no process is started.
fn common_dir(dir: &Path) -> std::path::PathBuf {
    let mut at = Some(dir);
    while let Some(d) = at {
        let dot = d.join(".git");
        if dot.is_dir() {
            return dot;
        }
        if let Ok(text) = std::fs::read_to_string(&dot) {
            // `gitdir: <repo>/.git/worktrees/<name>`
            if let Some(g) = text.trim().strip_prefix("gitdir:").map(|g| std::path::PathBuf::from(g.trim())) {
                let g = if g.is_absolute() { g } else { d.join(g) };
                return g.ancestors().find(|a| a.file_name().is_some_and(|n| n == ".git")).map(Path::to_path_buf).unwrap_or(g);
            }
        }
        at = d.parent();
    }
    dir.to_path_buf()
}

impl Tools {
    fn command(&self, program: &str, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("PATH", &self.path)
            // Never wait for a person at a terminal that is not there.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("LC_ALL", "C")
            // A read never takes `index.lock` (status would otherwise refresh the index and make a commit in the same worktree fail).
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null());
        default_signals(&mut c);
        c
    }

    /// Runs git in `dir`; a failure to run or a non-zero exit comes back in `Out`.
    pub fn git_try(&self, dir: &Path, args: &[&str]) -> Out {
        // Commands that write run one at a time per repository; reads go straight through (they take no locks).
        let lock = (!is_read_only(args)).then(|| repo_lock(dir));
        let _turn = lock.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
        match self.command(&self.git, dir).args(args).output() {
            Ok(o) => Out {
                ok: o.status.success(),
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            },
            Err(e) => Out { ok: false, stdout: String::new(), stderr: format!("git could not be run: {e}") },
        }
    }

    /// Runs git in `dir` and returns what it printed, trimmed.
    pub fn git(&self, dir: &Path, args: &[&str]) -> Result<String, WorkspaceError> {
        let out = self.git_try(dir, args);
        if out.ok {
            Ok(out.stdout.trim().to_string())
        } else {
            Err(WorkspaceError::Git { message: format!("git {} failed: {}", args.first().copied().unwrap_or(""), out.problem()) })
        }
    }

    /// Runs the GitHub CLI in `dir`. Missing and signed-out are told apart from other failures.
    pub fn gh(&self, dir: &Path, args: &[&str]) -> Result<String, WorkspaceError> {
        if !on_path(&self.path, &self.gh) {
            return Err(WorkspaceError::GitHubUnavailable {
                message: "The GitHub CLI (gh) is not installed. Install it with `brew install gh`, then run `gh auth login`.".into(),
            });
        }
        let o = self
            .command(&self.gh, dir)
            .args(args)
            .output()
            .map_err(|e| WorkspaceError::GitHubUnavailable { message: format!("The GitHub CLI (gh) could not be run: {e}") })?;
        let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
        if o.status.success() {
            return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string());
        }
        let lower = stderr.to_lowercase();
        if lower.contains("gh auth login") || lower.contains("not logged in") || lower.contains("authentication") {
            return Err(WorkspaceError::GitHubUnavailable { message: "You are not signed in to GitHub. Run `gh auth login` in a terminal, then try again.".into() });
        }
        Err(WorkspaceError::GitHub { message: stderr.trim().to_string() })
    }

    pub fn ref_exists(&self, dir: &Path, full_ref: &str) -> bool {
        self.git_try(dir, &["show-ref", "--verify", "--quiet", full_ref]).ok
    }

    pub fn has_remote(&self, dir: &Path) -> bool {
        self.git_try(dir, &["remote", "get-url", "origin"]).ok
    }

    /// (commits only `a` has, commits only `b` has).
    pub fn ahead_behind(&self, dir: &Path, a: &str, b: &str) -> (u32, u32) {
        let out = self.git_try(dir, &["rev-list", "--left-right", "--count", &format!("{a}...{b}")]);
        let mut it = out.stdout.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
        (it.next().unwrap_or(0), it.next().unwrap_or(0))
    }

    /// Unsaved changes in a worktree: what `git status` lists, untracked files one by one.
    pub fn status(&self, dir: &Path) -> Vec<ChangedFile> {
        let out = self.git_try(dir, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
        parse_status(&out.stdout)
    }

    /// Whether a merge (Update from main, or Pull) is waiting to be finished in `dir`.
    pub fn merging(&self, dir: &Path) -> bool {
        self.git_try(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).ok
    }
}

/// Parses `git status --porcelain=v1 -z`.
pub(crate) fn parse_status(z: &str) -> Vec<ChangedFile> {
    let mut out = Vec::new();
    let mut parts = z.split('\0');
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let (x, y) = (entry.as_bytes()[0] as char, entry.as_bytes()[1] as char);
        let path = entry[3..].to_string();
        let mut old_path = None;
        let status = match (x, y) {
            ('?', '?') => ChangeStatus::Added,
            ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => ChangeStatus::Conflicted,
            ('R', _) | (_, 'R') | ('C', _) => {
                old_path = parts.next().map(str::to_string);
                ChangeStatus::Renamed
            }
            ('A', _) => ChangeStatus::Added,
            ('D', _) | (_, 'D') => ChangeStatus::Deleted,
            _ => ChangeStatus::Modified,
        };
        out.push(ChangedFile { path, status, old_path });
    }
    out
}

/// `owner/name` from a GitHub remote URL (https or ssh), if it is one.
pub(crate) fn github_repo(url: &str) -> Option<String> {
    let rest = url.trim().split("github.com").nth(1)?;
    let rest = rest.trim_start_matches([':', '/']).trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut it = rest.split('/');
    let (owner, name) = (it.next()?, it.next()?);
    (!owner.is_empty() && !name.is_empty() && it.next().is_none()).then(|| format!("{owner}/{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_entries() {
        let files = parse_status(" M a.txt\0?? new/b.txt\0R  c2.txt\0c.txt\0UU both.txt\0 D gone.txt\0");
        let got: Vec<_> = files.iter().map(|f| (f.path.as_str(), f.status, f.old_path.as_deref())).collect();
        assert_eq!(
            got,
            vec![
                ("a.txt", ChangeStatus::Modified, None),
                ("new/b.txt", ChangeStatus::Added, None),
                ("c2.txt", ChangeStatus::Renamed, Some("c.txt")),
                ("both.txt", ChangeStatus::Conflicted, None),
                ("gone.txt", ChangeStatus::Deleted, None),
            ]
        );
    }

    #[test]
    fn github_urls() {
        assert_eq!(github_repo("git@github.com:povio/pyro.git").as_deref(), Some("povio/pyro"));
        assert_eq!(github_repo("https://github.com/povio/pyro").as_deref(), Some("povio/pyro"));
        assert_eq!(github_repo("/tmp/remote.git"), None);
    }

    #[test]
    fn read_only_commands_are_told_apart() {
        for a in [&["status", "--porcelain"][..], &["rev-parse", "HEAD"], &["remote", "get-url", "origin"], &["symbolic-ref", "--short", "HEAD"], &["worktree", "list"]] {
            assert!(is_read_only(a), "{a:?}");
        }
        for a in [&["add", "-A"][..], &["commit", "-m", "x"], &["symbolic-ref", "HEAD", "refs/heads/x"], &["worktree", "add", "x"], &["remote", "add", "o", "u"], &["stash", "push"]] {
            assert!(!is_read_only(a), "{a:?}");
        }
    }

    /// Status polling in a tight loop (from several threads, as the changes poll, Build's evidence scan and the sidebar do) while
    /// Save-style add and commit run in the same worktree: nothing fails on `index.lock`.
    #[test]
    fn polling_status_never_blocks_a_commit() {
        let base = std::env::temp_dir().join(format!("studio-git-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let tools = Tools { git: "git".into(), gh: "gh".into(), path: tool_path() };
        let run = |dir: &Path, args: &[&str]| tools.git(dir, args).unwrap_or_else(|e| panic!("{e:?}"));
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.name", "T"]);
        run(&repo, &["config", "user.email", "t@e.x"]);
        run(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "0\n").unwrap();
        run(&repo, &["add", "-A"]);
        run(&repo, &["commit", "-q", "-m", "init"]);
        let wt = base.join("wt");
        run(&repo, &["worktree", "add", "-q", "-b", "work", &wt.to_string_lossy()]);
        // Many files so that refreshing the index takes long enough for a race to show.
        for n in 0..300 {
            std::fs::write(wt.join(format!("f{n}.txt")), "x\n").unwrap();
        }
        run(&wt, &["add", "-A"]);
        run(&wt, &["commit", "-q", "-m", "files"]);

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pollers: Vec<_> = (0..3)
            .map(|_| {
                let (tools, wt, stop) = (tools.clone(), wt.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut bad = Vec::new();
                    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                        let out = tools.git_try(&wt, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
                        if !out.ok {
                            bad.push(out.problem());
                        }
                    }
                    bad
                })
            })
            .collect();
        let mut failures = Vec::new();
        for round in 0..25 {
            // Touch the files' timestamps so each status has an index to refresh.
            for n in 0..300 {
                std::fs::write(wt.join(format!("f{n}.txt")), format!("{round}\n")).unwrap();
            }
            for args in [&["add", "-A"][..], &["commit", "-q", "-m", "round"]] {
                if let Err(e) = tools.git(&wt, args) {
                    failures.push(format!("{e:?}"));
                }
            }
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        for p in pollers {
            failures.extend(p.join().unwrap());
        }
        let _ = std::fs::remove_dir_all(&base);
        assert!(failures.is_empty(), "git failed while polling: {failures:?}");
    }
}
