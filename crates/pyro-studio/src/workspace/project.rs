//! Projects: what Studio remembers about them (a JSON file) and what it reads from the folder
//! each time (base branch, package manager, dev command).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::git::{on_path, Tools};
use super::{PackageManager, PullRequest, WorkspaceError, WorkspaceKind};

/// What is kept on disk about a project.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ProjectMeta {
    pub id: String,
    pub name: String,
    pub path: String,
    pub base_branch: String,
    #[serde(default)]
    pub dev_command: Option<String>,
    #[serde(default)]
    pub current_workspace: Option<String>,
    #[serde(default)]
    pub added_at: u64,
}

/// What is kept on disk about a workspace. Everything else is read from git when asked.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WorkspaceMeta {
    pub id: String,
    pub project: String,
    pub kind: WorkspaceKind,
    pub title: String,
    #[serde(default)]
    pub ticket: Option<String>,
    /// For a variant: the workspace it is an alternative of.
    #[serde(default)]
    pub parent: Option<String>,
    pub branch: String,
    #[serde(default)]
    pub parked: bool,
    #[serde(default)]
    pub created_at: u64,
    /// The pull request as GitHub last described it (`refresh`, Share).
    #[serde(default)]
    pub pull_request: Option<PullRequest>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Store {
    #[serde(default)]
    pub projects: Vec<ProjectMeta>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceMeta>,
}

impl Store {
    pub fn load(file: &Path) -> Store {
        std::fs::read(file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Writes the file whole, through a temporary file, so a crash cannot leave half of it.
    pub fn save(&self, file: &Path) -> Result<(), WorkspaceError> {
        let io = |e: std::io::Error| WorkspaceError::Storage { message: format!("Studio could not save its project list ({}): {e}", file.display()) };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let tmp = file.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(|e| WorkspaceError::Storage { message: e.to_string() })?;
        std::fs::write(&tmp, json).map_err(io)?;
        std::fs::rename(&tmp, file).map_err(io)
    }
}

/// Lowercase letters, digits and dashes.
pub(crate) fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// The first `words` words of a title that say something, as a slug.
pub(crate) fn short_slug(s: &str, words: usize) -> String {
    const SKIP: [&str; 15] = ["a", "an", "the", "on", "of", "to", "for", "in", "at", "and", "with", "when", "while", "is", "are"];
    slug(s).split('-').filter(|w| !w.is_empty() && !SKIP.contains(w)).take(words).collect::<Vec<_>>().join("-")
}

/// `studio/acme-151-bulk-invites` · `studio/pricing-polish` · `variant/dense-cards`.
pub(crate) fn branch_name_for(kind: WorkspaceKind, title: &str, ticket: Option<&str>) -> String {
    match (kind, ticket) {
        (WorkspaceKind::Variant, _) => {
            let s = short_slug(title, 6);
            format!("variant/{}", if s.is_empty() { "variant".into() } else { s })
        }
        (_, Some(ticket)) => {
            let s = short_slug(title, 3);
            let key = slug(ticket);
            if s.is_empty() { format!("studio/{key}") } else { format!("studio/{key}-{s}") }
        }
        _ => {
            let s = short_slug(title, 4);
            format!("studio/{}", if s.is_empty() { "scratch".into() } else { s })
        }
    }
}

/// The repository's default branch: what `origin` says, else `main`, else `master`, else the
/// branch that is checked out.
pub(crate) fn detect_base_branch(tools: &Tools, dir: &Path) -> String {
    if let Ok(head) = tools.git(dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        if let Some(name) = head.strip_prefix("origin/") {
            return name.to_string();
        }
    }
    for name in ["main", "master"] {
        if tools.ref_exists(dir, &format!("refs/heads/{name}")) || tools.ref_exists(dir, &format!("refs/remotes/origin/{name}")) {
            return name.to_string();
        }
    }
    tools.git(dir, &["symbolic-ref", "--short", "HEAD"]).unwrap_or_else(|_| "main".into())
}

/// The package manager a folder uses, by its lockfile. None when it has no `package.json`.
pub(crate) fn detect_package_manager(dir: &Path) -> Option<PackageManager> {
    let has = |name: &str| dir.join(name).is_file();
    if has("bun.lock") || has("bun.lockb") {
        Some(PackageManager::Bun)
    } else if has("pnpm-lock.yaml") {
        Some(PackageManager::Pnpm)
    } else if has("yarn.lock") {
        Some(PackageManager::Yarn)
    } else if has("package-lock.json") || has("npm-shrinkwrap.json") || has("package.json") {
        Some(PackageManager::Npm)
    } else {
        None
    }
}

/// The `dev` script of `package.json`, if there is one.
pub(crate) fn dev_script(dir: &Path) -> Option<String> {
    let bytes = std::fs::read(dir.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json.get("scripts")?.get("dev")?.as_str().map(str::to_string)
}

/// The command that starts the dev server on `{port}`: the project's own when it set one, else
/// the `dev` script through the package manager.
pub(crate) fn dev_command(dir: &Path, custom: Option<&str>) -> Option<String> {
    if let Some(custom) = custom.filter(|c| !c.trim().is_empty()) {
        return Some(custom.to_string());
    }
    dev_script(dir)?;
    Some(
        match detect_package_manager(dir)? {
            PackageManager::Bun => "bun run dev --port {port}",
            PackageManager::Pnpm => "pnpm run dev --port {port}",
            PackageManager::Yarn => "yarn dev --port {port}",
            PackageManager::Npm => "npm run dev -- --port {port}",
        }
        .to_string(),
    )
}

/// The command that installs dependencies, when `node_modules` is missing: `bun install` when
/// bun is installed and the folder has a bun lockfile, else the detected manager's.
pub(crate) fn install_command(tools: &Tools, dir: &Path) -> Option<String> {
    if !dir.join("package.json").is_file() || dir.join("node_modules").exists() {
        return None;
    }
    let manager = detect_package_manager(dir)?;
    Some(
        match manager {
            PackageManager::Bun if on_path(&tools.path, "bun") => "bun install",
            PackageManager::Bun | PackageManager::Npm => "npm install",
            PackageManager::Pnpm => "pnpm install",
            PackageManager::Yarn => "yarn install",
        }
        .to_string(),
    )
}

/// Where Studio keeps its files when nobody says otherwise.
pub(crate) fn default_data_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join("Library/Application Support/PyroStudio")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(branch_name_for(WorkspaceKind::Ticket, "Bulk invites for the team admins", Some("ACME-151")), "studio/acme-151-bulk-invites-team");
        assert_eq!(branch_name_for(WorkspaceKind::Scratch, "Pricing polish", None), "studio/pricing-polish");
        assert_eq!(branch_name_for(WorkspaceKind::Scratch, "!!!", None), "studio/scratch");
        assert_eq!(branch_name_for(WorkspaceKind::Variant, "Dense cards", None), "variant/dense-cards");
        assert_eq!(slug("  Hello,  World! "), "hello-world");
    }
}
