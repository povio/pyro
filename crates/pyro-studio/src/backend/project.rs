//! Is this repo a Robodev project, and what does it declare?
//!
//! Verified from `packages/cli/src/{config,dev-project}.ts` and `runtime/src/deploy-files.ts`:
//! * the link file is `robodev/.robodev` (canonical) or `.robodev` at the root (legacy), JSON
//!   `{ projectId, apiUrl, projectApiUrl?, frontend?, ignore? }`;
//! * the backend directory is the first of `robodev/`, the root, `packages/be` that holds a
//!   `database.ts`; `api/`, `jobs/`, `hooks/`, `sockets/`, `mcp/` live in it;
//! * opt-in migrations are `robodev/migrations/NNNN_name.sql` (the `robodev/` layout only);
//! * `robodev.dev.json` next to `database.ts` holds local-dev settings;
//! * Starbase commits `.github/workflows/robodev-starbase.yml` (deploys) and
//!   `robodev-preview.yml` (PR previews) into linked repositories.
//!
//! Backend mode exists only when the link file exists (design-tool.md section 4).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{BackendError, Result};

/// Where the backend code of a project lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// `robodev/`
    Robodev,
    /// The repository root.
    Root,
    /// `packages/be`
    PackagesBe,
}

impl Layout {
    pub fn label(self) -> &'static str {
        match self {
            Layout::Robodev => "robodev",
            Layout::Root => "root",
            Layout::PackagesBe => "packages/be",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DatabaseDecl {
    /// `defineDatabase({ name })`.
    pub name: String,
    /// The `pgTable("...")` names found in `database.ts`.
    pub tables: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RobodevProject {
    /// The repository (or worktree) folder.
    pub root: PathBuf,
    pub project_id: String,
    pub api_url: Option<String>,
    pub layout: Layout,
    /// Absolute path of the backend directory.
    pub backend_dir: PathBuf,
    /// Always PostgreSQL: Robodev's database is Postgres (embedded locally, hosted per environment).
    pub database_kind: String,
    pub databases: Vec<DatabaseDecl>,
    /// Absolute path of `migrations/`, when the project has migrations on (`robodev` layout and the folder exists).
    pub migrations_dir: Option<PathBuf>,
    pub api_dir: Option<PathBuf>,
    pub jobs_dir: Option<PathBuf>,
    pub hooks_dir: Option<PathBuf>,
    pub sockets_dir: Option<PathBuf>,
    pub mcp_dir: Option<PathBuf>,
    pub has_dev_settings: bool,
    /// `.github/workflows/robodev-preview.yml` is committed: a pull request gets its own `pr-N`.
    pub preview_workflow: bool,
    pub deploy_workflow: bool,
}

const LINK_CANONICAL: &str = "robodev/.robodev";
const LINK_LEGACY: &str = ".robodev";

fn read_link(root: &Path) -> Option<Value> {
    for rel in [LINK_CANONICAL, LINK_LEGACY] {
        if let Ok(text) = std::fs::read_to_string(root.join(rel)) {
            if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(&text) {
                return Some(v);
            }
        }
    }
    None
}

fn candidates(root: &Path) -> [(PathBuf, Layout); 3] {
    [(root.join("robodev"), Layout::Robodev), (root.to_path_buf(), Layout::Root), (root.join("packages").join("be"), Layout::PackagesBe)]
}

/// Quoted names after `needle(` : `pgTable("notes"`, `name: "app"`.
fn quoted_after(text: &str, needle: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(i) = rest.find(needle) {
        rest = &rest[i + needle.len()..];
        let trimmed = rest.trim_start();
        if let Some(q) = trimmed.chars().next().filter(|c| matches!(c, '"' | '\'' | '`')) {
            let body = &trimmed[1..];
            if let Some(end) = body.find(q) {
                out.push(body[..end].to_string());
            }
        }
    }
    out
}

fn parse_databases(source: &str) -> Vec<DatabaseDecl> {
    // `defineDatabase({ name: "app", tables: {...} })`; a project may export several.
    let tables = quoted_after(source, "pgTable(");
    let names = quoted_after(source, "name:");
    let name = names.first().cloned().unwrap_or_else(|| "app".into());
    vec![DatabaseDecl { name, tables }]
}

/// Reads the project in `root` (a repo or a worktree). `None` when there is no link file or no
/// backend: Backend mode does not exist for it.
pub fn detect(root: &Path) -> Option<RobodevProject> {
    let link = read_link(root)?;
    let project_id = link.get("projectId").and_then(Value::as_str)?.to_string();
    let api_url = link.get("apiUrl").and_then(Value::as_str).map(String::from);
    let (backend_dir, layout) = candidates(root).into_iter().find(|(d, _)| d.join("database.ts").is_file())?;
    let source = std::fs::read_to_string(backend_dir.join("database.ts")).unwrap_or_default();
    let sub = |n: &str| Some(backend_dir.join(n)).filter(|p| p.is_dir());
    let migrations_dir = if layout == Layout::Robodev { sub("migrations") } else { None };
    Some(RobodevProject {
        root: root.to_path_buf(),
        project_id,
        api_url,
        layout,
        database_kind: "postgresql".into(),
        databases: parse_databases(&source),
        migrations_dir,
        api_dir: sub("api"),
        jobs_dir: sub("jobs"),
        hooks_dir: sub("hooks"),
        sockets_dir: sub("sockets"),
        mcp_dir: sub("mcp"),
        has_dev_settings: backend_dir.join("robodev.dev.json").is_file(),
        preview_workflow: root.join(".github/workflows/robodev-preview.yml").is_file(),
        deploy_workflow: root.join(".github/workflows/robodev-starbase.yml").is_file(),
        backend_dir,
    })
}

/// Writes `robodev/.robodev` (what `robodev link <projectId>` writes), keeping any other keys
/// already in the file. The folder needs no `database.ts` yet: a freshly created project has none.
pub fn link(root: &Path, project_id: &str, api_url: Option<&str>) -> Result<()> {
    if project_id.trim().is_empty() {
        return Err(BackendError::Invalid("A Robodev project id is needed to link.".into()));
    }
    let path = root.join(LINK_CANONICAL);
    let mut v = read_link(root).unwrap_or_else(|| json!({}));
    v["projectId"] = json!(project_id.trim());
    match api_url {
        Some(u) => v["apiUrl"] = json!(u),
        None => {
            if v.get("apiUrl").is_none() {
                v["apiUrl"] = json!(super::client::DEFAULT_API_URL);
            }
        }
    }
    std::fs::create_dir_all(path.parent().expect("has parent"))?;
    let mut text = serde_json::to_string_pretty(&v).map_err(|e| BackendError::Io(e.to_string()))?;
    text.push('\n');
    std::fs::write(&path, text)?;
    // The legacy file would shadow nothing (canonical wins) but would confuse people.
    let legacy = root.join(LINK_LEGACY);
    if legacy.is_file() {
        let _ = std::fs::remove_file(legacy);
    }
    Ok(())
}

/// Removes the link file. The project's code stays.
pub fn unlink(root: &Path) -> Result<bool> {
    let mut removed = false;
    for rel in [LINK_CANONICAL, LINK_LEGACY] {
        let p = root.join(rel);
        if p.is_file() {
            std::fs::remove_file(p)?;
            removed = true;
        }
    }
    Ok(removed)
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::path::{Path, PathBuf};

    /// A repo shaped like `robodev-lite/parity/fixture` plus a migrations folder and workflows.
    pub fn robodev_repo(dir: &Path) -> PathBuf {
        let w = |rel: &str, text: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        w("robodev/.robodev", r#"{ "projectId": "prj_demo", "apiUrl": "http://127.0.0.1:1" }"#);
        w("robodev/database.ts", include_str!("../../tests/fixtures/robodev/robodev/database.ts"));
        w("robodev/api/notes.ts", include_str!("../../tests/fixtures/robodev/robodev/api/notes.ts"));
        w("robodev/api/notes/[id].ts", include_str!("../../tests/fixtures/robodev/robodev/api/notes/[id].ts"));
        w("robodev/api/echo.ts", include_str!("../../tests/fixtures/robodev/robodev/api/echo.ts"));
        w("robodev/api/health.ts", include_str!("../../tests/fixtures/robodev/robodev/api/health.ts"));
        w("robodev/jobs/record.ts", include_str!("../../tests/fixtures/robodev/robodev/jobs/record.ts"));
        w("robodev/migrations/0000_baseline.sql", include_str!("../../tests/fixtures/robodev/robodev/migrations/0000_baseline.sql"));
        w("robodev/migrations/0001_add_notes_pinned.sql", include_str!("../../tests/fixtures/robodev/robodev/migrations/0001_add_notes_pinned.sql"));
        w(".github/workflows/robodev-preview.yml", "name: Robodev preview\n");
        dir.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-backend-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn detects_a_robodev_project() {
        let d = tmp("detect");
        fixtures::robodev_repo(&d);
        let p = detect(&d).expect("project");
        assert_eq!(p.project_id, "prj_demo");
        assert_eq!(p.layout, Layout::Robodev);
        assert_eq!(p.databases[0].name, "app");
        assert_eq!(p.databases[0].tables, vec!["notes", "job_runs"]);
        assert!(p.migrations_dir.is_some() && p.api_dir.is_some() && p.jobs_dir.is_some());
        assert!(p.sockets_dir.is_none());
        assert!(p.preview_workflow && !p.deploy_workflow);
        assert_eq!(p.database_kind, "postgresql");
    }

    #[test]
    fn needs_the_link_file_and_a_backend() {
        let d = tmp("nolink");
        std::fs::create_dir_all(d.join("robodev")).unwrap();
        std::fs::write(d.join("robodev/database.ts"), "export default {}").unwrap();
        assert!(detect(&d).is_none(), "no link file");
        std::fs::write(d.join("robodev/.robodev"), "not json").unwrap();
        assert!(detect(&d).is_none(), "bad link file");
        std::fs::write(d.join("robodev/.robodev"), r#"{"projectId":"p"}"#).unwrap();
        assert!(detect(&d).is_some());
        std::fs::remove_file(d.join("robodev/database.ts")).unwrap();
        assert!(detect(&d).is_none(), "no database.ts");
    }

    #[test]
    fn legacy_root_layout_and_packages_be() {
        let d = tmp("legacy");
        std::fs::write(d.join(".robodev"), r#"{"projectId":"p1"}"#).unwrap();
        std::fs::create_dir_all(d.join("packages/be")).unwrap();
        std::fs::write(d.join("packages/be/database.ts"), "defineDatabase({ name: 'tiny', tables: { a } }); pgTable('a', {})").unwrap();
        let p = detect(&d).unwrap();
        assert_eq!(p.layout, Layout::PackagesBe);
        assert_eq!(p.databases[0].name, "tiny");
        assert!(p.migrations_dir.is_none(), "migrations are a robodev-layout feature");
    }

    #[test]
    fn link_and_unlink_round_trip_and_keep_other_keys() {
        let d = tmp("link");
        std::fs::create_dir_all(d.join("robodev")).unwrap();
        std::fs::write(d.join("robodev/.robodev"), r#"{"projectId":"old","ignore":["apps/mobile"]}"#).unwrap();
        link(&d, "prj_new", Some("https://example.test")).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(d.join("robodev/.robodev")).unwrap()).unwrap();
        assert_eq!(v["projectId"], "prj_new");
        assert_eq!(v["apiUrl"], "https://example.test");
        assert_eq!(v["ignore"][0], "apps/mobile");
        assert!(unlink(&d).unwrap());
        assert!(!unlink(&d).unwrap());
        assert!(link(&d, " ", None).is_err());
    }
}
