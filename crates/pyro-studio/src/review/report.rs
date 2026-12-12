//! The review report for Share: for each screen (a State at a size, or a frame of an edit
//! session) a before picture, an after picture and their diff, written to a folder, and a
//! Markdown section for the pull request body.
//!
//! ## Pictures in a pull request
//!
//! `gh` has no image upload, and GitHub offers no API for the drag-and-drop upload the web page
//! uses. What works with `gh` and `git` alone: **an orphan branch** (`pyro-studio-review` by
//! default) that holds the pictures under `<key>/`, pushed next to the work branch. The pull
//! request body links them as `https://github.com/<owner>/<repo>/blob/<branch>/<key>/<file>?raw=true`,
//! which GitHub renders in a pull request for anyone who can read the repository (private
//! repositories included). Why this and not the others:
//!
//! * committing them to the work branch puts binary files in the diff of every pull request and
//!   in the history of the repository;
//! * release assets need a release (and a tag) per pull request, and their URLs are public only
//!   for public repositories;
//! * the orphan branch touches nothing the reviewers read, can be deleted whenever, and needs only
//!   a `git push`.
//!
//! The branch is written with git plumbing (a temporary index, `commit-tree`), so the working
//! tree and the current branch are never touched. **Off by default**: [`Attach::Off`] writes the
//! report to the folder and puts a text summary in the pull request. [`Attach::OrphanBranch`]
//! publishes the pictures (and pushes), and is what a person chooses in Share's settings.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::capture::{decode_png, Image};
use super::diff::{diff, side_by_side, Diff, Options, Rect};

/// One screen to compare.
#[derive(Clone, Debug)]
pub struct Pair {
    /// What it is called in the report (`home@1280x800`, `Home, error (480 x 360)`).
    pub name: String,
    pub before: Option<Image>,
    pub after: Option<Image>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Changed,
    Unchanged,
    /// There is no before picture: the screen is new.
    Added,
    /// There is no after picture: the screen is gone.
    Removed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub status: Status,
    pub percent: f64,
    pub changed_pixels: u64,
    pub boxes: Vec<Rect>,
    pub size_changed: bool,
    pub before_size: (u32, u32),
    pub after_size: (u32, u32),
    /// Files in the report folder (empty for unchanged screens).
    pub before_file: Option<String>,
    pub after_file: Option<String>,
    pub diff_file: Option<String>,
    pub side_by_side_file: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub dir: PathBuf,
    pub entries: Vec<Entry>,
}

impl Report {
    pub fn changed(&self) -> Vec<&Entry> {
        self.entries.iter().filter(|e| e.status != Status::Unchanged).collect()
    }
}

fn file_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '@' || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    s.trim_matches('-').to_owned()
}

fn write_png(dir: &Path, name: &str, img: &Image) -> Result<String, String> {
    std::fs::write(dir.join(name), img.to_png()).map_err(|e| format!("cannot write {name}: {e}"))?;
    Ok(name.to_owned())
}

/// Compares the pairs and writes before, after, diff and side-by-side PNGs of every screen that
/// changed to `dir`, plus `report.json`. Screens are in the order given.
pub fn build(pairs: &[Pair], dir: &Path, opts: &Options) -> Result<Report, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut entries = Vec::new();
    for p in pairs {
        let f = file_name(&p.name);
        let mut e = Entry {
            name: p.name.clone(),
            status: Status::Unchanged,
            percent: 0.0,
            changed_pixels: 0,
            boxes: vec![],
            size_changed: false,
            before_size: p.before.as_ref().map_or((0, 0), |i| (i.width, i.height)),
            after_size: p.after.as_ref().map_or((0, 0), |i| (i.width, i.height)),
            before_file: None,
            after_file: None,
            diff_file: None,
            side_by_side_file: None,
        };
        match (&p.before, &p.after) {
            (Some(b), Some(a)) => {
                let d: Diff = diff(b, a, opts);
                if d.is_identical() {
                    entries.push(e);
                    continue;
                }
                e.status = Status::Changed;
                e.percent = d.percent;
                e.changed_pixels = d.changed;
                e.boxes = d.boxes.clone();
                e.size_changed = d.size_changed;
                e.before_file = Some(write_png(dir, &format!("{f}.before.png"), b)?);
                e.after_file = Some(write_png(dir, &format!("{f}.after.png"), a)?);
                e.diff_file = Some(write_png(dir, &format!("{f}.diff.png"), &d.image)?);
                e.side_by_side_file = Some(write_png(dir, &format!("{f}.side-by-side.png"), &side_by_side(b, a, &d.image))?);
            }
            (None, Some(a)) => {
                e.status = Status::Added;
                e.after_file = Some(write_png(dir, &format!("{f}.after.png"), a)?);
            }
            (Some(b), None) => {
                e.status = Status::Removed;
                e.before_file = Some(write_png(dir, &format!("{f}.before.png"), b)?);
            }
            (None, None) => continue,
        }
        entries.push(e);
    }
    let report = Report { dir: dir.to_owned(), entries };
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("report.json"), json + "\n").map_err(|e| format!("cannot write report.json: {e}"))?;
    Ok(report)
}

/// Compares two folders of captures (`<state>@<w>x<h>.png`, as `capture_name` names them) by file name.
pub fn pairs_from_dirs(before: &Path, after: &Path) -> Result<Vec<Pair>, String> {
    let names = |d: &Path| -> std::collections::BTreeSet<String> {
        std::fs::read_dir(d).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.ends_with(".png")).collect()
    };
    let (nb, na) = (names(before), names(after));
    let read = |d: &Path, n: &str, present: bool| -> Result<Option<Image>, String> {
        if !present {
            return Ok(None);
        }
        let bytes = std::fs::read(d.join(n)).map_err(|e| format!("cannot read {n}: {e}"))?;
        decode_png(&bytes).map(Some).map_err(|e| format!("{n}: {e}"))
    };
    nb.union(&na).map(|n| Ok(Pair { name: n.trim_end_matches(".png").to_owned(), before: read(before, n, nb.contains(n))?, after: read(after, n, na.contains(n))? })).collect()
}

// ───────────────────────────── the pull request ─────────────────────────────

/// Where the pictures of the report go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attach {
    /// Nothing is pushed: the Markdown has a text summary and says where the report folder is.
    Off,
    /// Push the pictures to an orphan branch of `remote` and link them.
    OrphanBranch { remote: String, branch: String },
}

impl Attach {
    pub fn orphan_branch() -> Attach {
        Attach::OrphanBranch { remote: "origin".into(), branch: "pyro-studio-review".into() }
    }
}

/// `owner/repo` of a GitHub remote URL (`git@github.com:o/r.git`, `https://github.com/o/r`).
pub fn github_slug(url: &str) -> Option<String> {
    let u = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let tail = u.split("github.com").nth(1)?.trim_start_matches([':', '/']);
    let mut parts = tail.split('/');
    let (o, r) = (parts.next()?, parts.next()?);
    (!o.is_empty() && !r.is_empty()).then(|| format!("{o}/{r}"))
}

fn git(dir: &Path, args: &[&str], env: &[(&str, &Path)], stdin: Option<&[u8]>) -> Result<String, String> {
    use std::io::Write;
    let mut c = Command::new("git");
    c.current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").args(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    if stdin.is_some() {
        c.stdin(std::process::Stdio::piped());
    }
    let mut child = c.spawn().map_err(|e| format!("git did not start: {e}"))?;
    if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
        si.write_all(data).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Commits the files of `report` under `<key>/` on `branch` (an orphan branch, created when it
/// does not exist) with git plumbing and pushes it to `remote`; the repository's working tree,
/// index and checked-out branch are untouched. Returns the commit and each file's `?raw=true` URL
/// (`None` for a remote that is not on GitHub: the commit is then local only).
pub fn publish_images(repo: &Path, report: &Report, key: &str, remote: &str, branch: &str, push: bool) -> Result<(String, std::collections::BTreeMap<String, String>), String> {
    let gitdir = git(repo, &["rev-parse", "--absolute-git-dir"], &[], None)?;
    let index = Path::new(&gitdir).join(format!("pyro-review-index-{}", std::process::id()));
    let _ = std::fs::remove_file(&index);
    let env = [("GIT_INDEX_FILE", index.as_path())];
    let full = format!("refs/heads/{branch}");
    let parent = git(repo, &["rev-parse", "--verify", "-q", &full], &[], None).ok().filter(|s| !s.is_empty());
    let result = (|| {
        if parent.is_some() {
            git(repo, &["read-tree", &full], &env, None)?;
        }
        for e in &report.entries {
            for f in [&e.before_file, &e.after_file, &e.diff_file, &e.side_by_side_file].into_iter().flatten() {
                let blob = git(repo, &["hash-object", "-w", "--", &report.dir.join(f).to_string_lossy()], &[], None)?;
                git(repo, &["update-index", "--add", "--cacheinfo", &format!("100644,{blob},{key}/{f}")], &env, None)?;
            }
        }
        let tree = git(repo, &["write-tree"], &env, None)?;
        let mut args = vec!["commit-tree", tree.as_str(), "-m", "Review pictures"];
        if let Some(p) = &parent {
            args.extend(["-p", p.as_str()]);
        }
        let commit = git(repo, &args, &[("GIT_AUTHOR_NAME", Path::new("Pyro Studio")), ("GIT_AUTHOR_EMAIL", Path::new("studio@pyro.invalid")), ("GIT_COMMITTER_NAME", Path::new("Pyro Studio")), ("GIT_COMMITTER_EMAIL", Path::new("studio@pyro.invalid"))], None)?;
        git(repo, &["update-ref", &full, &commit], &[], None)?;
        if push {
            git(repo, &["push", remote, &format!("{full}:{full}")], &[], None)?;
        }
        Ok::<String, String>(commit)
    })();
    let _ = std::fs::remove_file(&index);
    let commit = result?;
    let slug = git(repo, &["remote", "get-url", remote], &[], None).ok().and_then(|u| github_slug(&u));
    let mut urls = std::collections::BTreeMap::new();
    if let Some(slug) = slug {
        for e in &report.entries {
            for f in [&e.before_file, &e.after_file, &e.diff_file, &e.side_by_side_file].into_iter().flatten() {
                urls.insert(f.clone(), format!("https://github.com/{slug}/blob/{branch}/{key}/{f}?raw=true"));
            }
        }
    }
    Ok((commit, urls))
}

/// The Markdown section for the pull request body. `urls`: file name to image URL (from
/// [`publish_images`]); with none the section is text only and points at `report.dir`.
pub fn markdown(report: &Report, urls: &std::collections::BTreeMap<String, String>) -> String {
    let changed = report.changed();
    let mut m = String::from("## Visual review\n\n");
    if changed.is_empty() {
        m.push_str(&format!("No visual change in {} screen{}.\n", report.entries.len(), if report.entries.len() == 1 { "" } else { "s" }));
        return m;
    }
    m.push_str(&format!("{} of {} screen{} changed.\n\n", changed.len(), report.entries.len(), if report.entries.len() == 1 { "" } else { "s" }));
    m.push_str("| Screen | Change | Area |\n| --- | --- | --- |\n");
    for e in &changed {
        let what = match e.status {
            Status::Changed if e.size_changed => format!("{:.2}% of pixels, size {}x{} to {}x{}", e.percent, e.before_size.0, e.before_size.1, e.after_size.0, e.after_size.1),
            Status::Changed => format!("{:.2}% of pixels", e.percent),
            Status::Added => "new screen".into(),
            Status::Removed => "screen removed".into(),
            Status::Unchanged => String::new(),
        };
        let area = match e.boxes.as_slice() {
            [] => String::new(),
            [b] => format!("{}x{} at ({}, {})", b.width, b.height, b.x, b.y),
            bs => format!("{} regions", bs.len()),
        };
        m.push_str(&format!("| {} | {what} | {area} |\n", e.name.replace('|', "\\|")));
    }
    m.push('\n');
    if urls.is_empty() {
        m.push_str(&format!("Before, after and diff pictures are in `{}` (not attached: attaching pictures is off).\n", report.dir.display()));
        return m;
    }
    for e in &changed {
        m.push_str(&format!("<details><summary>{}</summary>\n\n", e.name));
        if let Some(u) = e.side_by_side_file.as_ref().and_then(|f| urls.get(f)) {
            m.push_str(&format!("![{} before, after, diff]({u})\n\n", e.name));
        } else {
            for (label, f) in [("before", &e.before_file), ("after", &e.after_file)] {
                if let Some(u) = f.as_ref().and_then(|f| urls.get(f)) {
                    m.push_str(&format!("{label}:\n\n![{} {label}]({u})\n\n", e.name));
                }
            }
        }
        m.push_str("</details>\n\n");
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_slugs() {
        assert_eq!(github_slug("git@github.com:povio/pyro.git").as_deref(), Some("povio/pyro"));
        assert_eq!(github_slug("https://github.com/povio/pyro").as_deref(), Some("povio/pyro"));
        assert_eq!(github_slug("/tmp/bare.git"), None);
    }

    #[test]
    fn text_only_markdown() {
        let report = Report {
            dir: PathBuf::from("/tmp/r"),
            entries: vec![
                Entry { name: "home@480x360".into(), status: Status::Changed, percent: 1.5, changed_pixels: 10, boxes: vec![Rect { x: 1, y: 2, width: 3, height: 4 }], size_changed: false, before_size: (480, 360), after_size: (480, 360), before_file: None, after_file: None, diff_file: None, side_by_side_file: None },
                Entry { name: "about@480x360".into(), status: Status::Unchanged, percent: 0.0, changed_pixels: 0, boxes: vec![], size_changed: false, before_size: (0, 0), after_size: (0, 0), before_file: None, after_file: None, diff_file: None, side_by_side_file: None },
            ],
        };
        let m = markdown(&report, &Default::default());
        assert!(m.contains("1 of 2 screens changed"), "{m}");
        assert!(m.contains("| home@480x360 | 1.50% of pixels | 3x4 at (1, 2) |"));
        assert!(m.contains("attaching pictures is off"));
        assert!(!m.contains("!["));
    }
}
