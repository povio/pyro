//! Checkpoints: the workspace's files at the start of a run, kept as a commit under a hidden
//! ref (`refs/pyro-studio/checkpoints/<thread>/<n>`), so a rollback can put them back.
//!
//! The commit is made from a temporary index: the user's index, branch and stash are not
//! touched. It holds what `git add -A` would stage (tracked files, and untracked files that are
//! not ignored). Ignored files (build output, `node_modules`) are neither saved nor restored.
//! A restore writes the saved files back, deletes files that were created since, and leaves the
//! user's index alone.
//!
//! Runs git the way `workspace::git` does: the same `PATH`, signal reset and per-repository
//! write lock, and `GIT_OPTIONAL_LOCKS=0` for reads.

use std::collections::HashSet;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::workspace::git::{default_signals, is_read_only, repo_lock, tool_path, Out};

static DIFFS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct Checkpoints {
    git: String,
    path: std::ffi::OsString,
}

impl Default for Checkpoints {
    fn default() -> Self {
        Checkpoints { git: "git".into(), path: tool_path() }
    }
}

pub fn ref_name(thread: &str, number: u32) -> String {
    format!("refs/pyro-studio/checkpoints/{thread}/{number}")
}

impl Checkpoints {
    fn run(&self, dir: &Path, args: &[&str], env: &[(&str, &OsStr)], stdin: Option<&[u8]>) -> Out {
        let lock = (!is_read_only(args)).then(|| repo_lock(dir));
        let _turn = lock.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
        let mut c = Command::new(&self.git);
        c.current_dir(dir)
            .env("PATH", &self.path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
        for (k, v) in env {
            c.env(k, v);
        }
        default_signals(&mut c);
        c.args(args);
        let spawned = c.spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return Out { ok: false, stdout: String::new(), stderr: format!("git could not be run: {e}") },
        };
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            use std::io::Write;
            let _ = pipe.write_all(data);
        }
        match child.wait_with_output() {
            Ok(o) => Out { ok: o.status.success(), stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned() },
            Err(e) => Out { ok: false, stdout: String::new(), stderr: format!("git failed: {e}") },
        }
    }

    fn ok(&self, dir: &Path, args: &[&str], env: &[(&str, &OsStr)]) -> Result<String, String> {
        let out = self.run(dir, args, env, None);
        if out.ok { Ok(out.stdout.trim().to_string()) } else { Err(format!("git {} failed: {}", args.first().copied().unwrap_or(""), out.problem())) }
    }

    /// The repository's top folder, or None when `cwd` is not in one.
    pub fn toplevel(&self, cwd: &Path) -> Option<PathBuf> {
        let out = self.run(cwd, &["rev-parse", "--show-toplevel"], &[], None);
        out.ok.then(|| PathBuf::from(out.stdout.trim()))
    }

    /// A tree of the whole working folder, built in a throwaway index.
    fn snapshot_tree(&self, top: &Path, tag: &str) -> Result<String, String> {
        let index = self.ok(top, &["rev-parse", "--git-path", &format!("pyro-studio-index-{tag}-{}", std::process::id())], &[])?;
        let index = if Path::new(&index).is_absolute() { PathBuf::from(index) } else { top.join(index) };
        let env: [(&str, &OsStr); 1] = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            // Start from HEAD so files that are tracked but match an ignore rule are kept.
            if self.run(top, &["rev-parse", "-q", "--verify", "HEAD"], &[], None).ok {
                self.ok(top, &["read-tree", "HEAD"], &env)?;
            }
            self.ok(top, &["add", "-A", "--", "."], &env)?;
            self.ok(top, &["write-tree"], &env)
        })();
        let _ = std::fs::remove_file(&index);
        result
    }

    /// Saves the working folder under the checkpoint's ref and returns the ref. `Ok(None)` when
    /// `cwd` is not in a git repository (there is nothing to save).
    pub fn create(&self, cwd: &Path, thread: &str, number: u32) -> Result<Option<String>, String> {
        let Some(top) = self.toplevel(cwd) else { return Ok(None) };
        let tree = self.snapshot_tree(&top, &format!("c{number}"))?;
        let ident: [(&str, &OsStr); 4] = [("GIT_AUTHOR_NAME", "Pyro Studio".as_ref()), ("GIT_AUTHOR_EMAIL", "studio@pyro.invalid".as_ref()), ("GIT_COMMITTER_NAME", "Pyro Studio".as_ref()), ("GIT_COMMITTER_EMAIL", "studio@pyro.invalid".as_ref())];
        let message = format!("pyro-studio checkpoint {thread} {number}");
        let head = self.run(&top, &["rev-parse", "-q", "--verify", "HEAD"], &[], None);
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message.as_str()];
        let head_sha = head.stdout.trim().to_string();
        if head.ok {
            args.extend(["-p", head_sha.as_str()]);
        }
        let commit = self.ok(&top, &args, &ident)?;
        let name = ref_name(thread, number);
        self.ok(&top, &["update-ref", &name, &commit], &[])?;
        Ok(Some(name))
    }

    /// Puts the files back as the checkpoint saved them.
    pub fn restore(&self, cwd: &Path, git_ref: &str) -> Result<(), String> {
        let top = self.toplevel(cwd).ok_or_else(|| format!("{} is not in a git repository any more.", cwd.display()))?;
        if !self.run(&top, &["rev-parse", "-q", "--verify", &format!("{git_ref}^{{tree}}")], &[], None).ok {
            return Err("The saved point is gone from the repository.".into());
        }
        let saved: HashSet<String> = self.ok(&top, &["ls-tree", "-r", "-z", "--name-only", git_ref], &[])?.split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect();
        // Files that exist now and are not in the saved tree were made since: remove them.
        let now = self.run(&top, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], &[], None);
        let mut newer: Vec<String> = now.stdout.split('\0').filter(|s| !s.is_empty() && !saved.contains(*s)).map(str::to_string).collect();
        newer.sort();
        newer.dedup();
        let index = self.ok(&top, &["rev-parse", "--git-path", &format!("pyro-studio-index-r-{}", std::process::id())], &[])?;
        let index = if Path::new(&index).is_absolute() { PathBuf::from(index) } else { top.join(index) };
        let env: [(&str, &OsStr); 1] = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            self.ok(&top, &["read-tree", git_ref], &env)?;
            self.ok(&top, &["checkout-index", "-a", "-f", "-q"], &env).map(|_| ())
        })();
        let _ = std::fs::remove_file(&index);
        result?;
        for rel in newer {
            let file = top.join(&rel);
            if std::fs::remove_file(&file).is_ok() {
                // Empty folders that held only that file go too.
                let mut dir = file.parent();
                while let Some(d) = dir {
                    if d == top || std::fs::remove_dir(d).is_err() {
                        break;
                    }
                    dir = d.parent();
                }
            }
        }
        Ok(())
    }

    /// The unified diff from a checkpoint to another one (`to_ref`), or to the files as they are
    /// now (None). Text only; binary files show as "Binary files differ".
    pub fn diff(&self, cwd: &Path, from_ref: &str, to_ref: Option<&str>) -> Result<String, String> {
        let top = self.toplevel(cwd).ok_or_else(|| format!("{} is not in a git repository any more.", cwd.display()))?;
        let to = match to_ref {
            Some(r) => r.to_string(),
            // Its own temporary index each time: several diffs may run at once (every run footer asks for one).
            None => self.snapshot_tree(&top, &format!("diff{}", DIFFS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))?,
        };
        let out = self.run(&top, &["diff", "--no-color", "--no-ext-diff", "--no-renames", from_ref, &to, "--"], &[], None);
        if !out.ok {
            return Err(format!("git diff failed: {}", out.problem()));
        }
        Ok(out.stdout)
    }

    /// Removes the refs of checkpoints `from_number` and later (all of them with 0).
    pub fn drop_refs(&self, cwd: &Path, thread: &str, from_number: u32) {
        let Some(top) = self.toplevel(cwd) else { return };
        let prefix = format!("refs/pyro-studio/checkpoints/{thread}/");
        let listed = self.run(&top, &["for-each-ref", "--format=%(refname)", &prefix], &[], None);
        for name in listed.stdout.lines() {
            let number = name.rsplit('/').next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
            if number >= from_number {
                let _ = self.run(&top, &["update-ref", "-d", name], &[], None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").current_dir(dir).args(["-c", "user.name=T", "-c", "user.email=t@e.x", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn create_leaves_index_and_branch_alone_and_restore_puts_files_back() {
        let dir = std::env::temp_dir().join(format!("pst-ckpt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let dir = dir.canonicalize().unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join("sub/b.txt"), "bee\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored.txt\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        // Dirty state: an edit, an untracked file, a staged change.
        std::fs::write(dir.join("a.txt"), "edited\n").unwrap();
        std::fs::write(dir.join("untracked.txt"), "u\n").unwrap();
        std::fs::write(dir.join("sub/b.txt"), "staged\n").unwrap();
        git(&dir, &["add", "sub/b.txt"]);
        let (head, status) = (git(&dir, &["rev-parse", "HEAD"]), git(&dir, &["status", "--porcelain"]));

        let c = Checkpoints::default();
        let r = c.create(&dir, "t1", 1).unwrap().unwrap();
        assert_eq!(r, "refs/pyro-studio/checkpoints/t1/1");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&dir, &["status", "--porcelain"]), status, "index and worktree untouched");
        assert!(git(&dir, &["branch", "--list"]).contains("main"));

        // The "agent" edits, deletes, adds.
        std::fs::write(dir.join("a.txt"), "agent\n").unwrap();
        std::fs::remove_file(dir.join("sub/b.txt")).unwrap();
        std::fs::write(dir.join("sub/new.txt"), "n\n").unwrap();
        std::fs::write(dir.join("ignored.txt"), "keep me\n").unwrap();
        c.restore(&dir, &r).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "edited\n");
        assert_eq!(std::fs::read_to_string(dir.join("sub/b.txt")).unwrap(), "staged\n");
        assert_eq!(std::fs::read_to_string(dir.join("untracked.txt")).unwrap(), "u\n");
        assert!(!dir.join("sub/new.txt").exists());
        assert_eq!(std::fs::read_to_string(dir.join("ignored.txt")).unwrap(), "keep me\n");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);

        c.drop_refs(&dir, "t1", 0);
        assert!(git(&dir, &["for-each-ref", "refs/pyro-studio"]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outside_a_repository_there_is_nothing_to_save() {
        let dir = std::env::temp_dir().join(format!("pst-ckpt-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // temp dirs are not inside a repository on a normal machine; skip if this one is.
        if Checkpoints::default().toplevel(&dir).is_none() {
            assert_eq!(Checkpoints::default().create(&dir, "t", 1).unwrap(), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diffs_asked_at_once_do_not_share_a_temporary_index() {
        let dir = std::env::temp_dir().join(format!("pst-ckpt-par-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        let c = std::sync::Arc::new(Checkpoints::default());
        let r = c.create(&dir, "t1", 1).unwrap().unwrap();
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        let handles: Vec<_> = (0..8).map(|_| { let (c, d, r) = (c.clone(), dir.clone(), r.clone()); std::thread::spawn(move || c.diff(&d, &r, None).unwrap()) }).collect();
        for h in handles {
            let out = h.join().unwrap();
            assert!(out.contains("-one") && out.contains("+two"), "{out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
