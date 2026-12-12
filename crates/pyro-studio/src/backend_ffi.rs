//! What the Swift shell sees of Backend mode (UniFFI): one `Backend` object. Structured results
//! cross as JSON text in the shapes of `backend::*` (serde), errors as `BackendFfiError`.
//!
//! Call the blocking ones off the main thread (they run `psql`, `curl`, or wait for a preview).
//! Nothing here calls the real Robodev service unless the host's `TokenProvider` returns a token
//! and the project's link file names an API URL.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crate::backend::api::RobodevApi;
use crate::backend::client::TokenSource;
use crate::backend::data::{Format, PageRequest};
use crate::backend::envs::{self, ShareOptions};
use crate::backend::logs::{LogListener, LogLine, LogQuery, Tailer};
use crate::backend::migrations;
use crate::backend::{apis, project, DataEdit, Options, Where};

#[derive(Debug, uniffi::Error)]
pub enum BackendFfiError {
    /// `code` is the `BackendError` kind: NotAvailable, ReadOnly, ConfirmationNeeded, Invalid,
    /// NotFound, Api, Database, ToolMissing, Io.
    Failed { code: String, message: String },
}

impl std::fmt::Display for BackendFfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendFfiError::Failed { message, .. } => f.write_str(message),
        }
    }
}
impl std::error::Error for BackendFfiError {}

impl From<crate::backend::BackendError> for BackendFfiError {
    fn from(e: crate::backend::BackendError) -> Self {
        BackendFfiError::Failed { code: e.code().into(), message: e.message() }
    }
}

type R<T> = Result<T, BackendFfiError>;

fn fail(code: &str, message: impl Into<String>) -> BackendFfiError {
    BackendFfiError::Failed { code: code.into(), message: message.into() }
}

fn json<T: serde::Serialize>(v: &T) -> R<String> {
    serde_json::to_string(v).map_err(|e| fail("Io", e.to_string()))
}

fn parse<T: serde::de::DeserializeOwned>(s: &str) -> R<T> {
    serde_json::from_str(s).map_err(|e| fail("Invalid", format!("Bad request: {e}")))
}

/// The app owns Robodev sign-in and hands the token over here. `None`: signed out.
#[uniffi::export(with_foreign)]
pub trait TokenProvider: Send + Sync {
    fn token(&self) -> Option<String>;
}

struct Bridge(Arc<dyn TokenProvider>);
impl TokenSource for Bridge {
    fn token(&self) -> Option<String> {
        self.0.token()
    }
}

/// Told on background threads: hop to the main thread before touching views.
#[uniffi::export(with_foreign)]
pub trait BackendListener: Send + Sync {
    /// A step of Share waiting for the preview ("Waiting for pr-12").
    fn share_progress(&self, workspace: String, step: String);
    /// New log lines (JSON array of `LogLine`) of an environment being followed.
    fn log_lines(&self, workspace: String, env: String, lines_json: String);
}

struct LogBridge {
    workspace: String,
    listener: Arc<dyn BackendListener>,
}
impl LogListener for LogBridge {
    fn lines(&self, env: String, lines: Vec<LogLine>) {
        if let Ok(j) = serde_json::to_string(&lines) {
            self.listener.log_lines(self.workspace.clone(), env, j);
        }
    }
}

/// A name/value pair for the dev server's environment.
#[derive(uniffi::Record)]
pub struct EnvVar {
    pub name: String,
    pub value: String,
}

#[derive(uniffi::Object)]
pub struct Backend {
    core: Arc<crate::backend::Backend>,
    listener: RwLock<Option<Arc<dyn BackendListener>>>,
    tailers: Mutex<HashMap<String, Tailer>>,
}

fn where_of(s: &str) -> Where {
    if s.is_empty() || s == "local" { Where::Local } else { Where::Env(s.to_string()) }
}

impl Backend {
    fn project_at(&self, root: &str) -> R<project::RobodevProject> {
        project::detect(&PathBuf::from(root)).ok_or_else(|| fail("NotAvailable", "This folder is not a Robodev project (no robodev/.robodev)."))
    }
    fn api_for(&self, p: &project::RobodevProject) -> Arc<dyn RobodevApi> {
        Arc::new(self.core.project_client(p))
    }
}

#[uniffi::export]
impl Backend {
    /// `data_dir`: the Studio data dir (`Workspaces.data_dir()`).
    #[uniffi::constructor]
    pub fn new(data_dir: String) -> Arc<Backend> {
        Arc::new(Backend { core: Arc::new(crate::backend::Backend::new(Options { data_dir: PathBuf::from(data_dir), ..Default::default() })), listener: RwLock::new(None), tailers: Mutex::new(HashMap::new()) })
    }

    /// Puts `backend.*` on the assistant's action bus (the same code the Backend views call).
    pub fn attach(&self, assistant: Arc<crate::assistant_ffi::Assistant>, workspaces: Arc<crate::workspace_ffi::Workspaces>) {
        let core = assistant.core_for_boards();
        crate::backend::actions::register(core.bus(), self.core.clone(), workspaces.manager());
    }

    pub fn set_token_provider(&self, provider: Option<Arc<dyn TokenProvider>>) {
        self.core.set_token_source(provider.map(|p| Arc::new(Bridge(p)) as Arc<dyn TokenSource>));
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn BackendListener>>) {
        *self.listener.write().unwrap_or_else(|e| e.into_inner()) = listener;
    }

    /// `{"signed_in":bool,"postgres":bool}`
    pub fn status(&self) -> String {
        serde_json::json!({ "signed_in": self.core.signed_in(), "postgres": self.core.postgres_available() }).to_string()
    }

    // projects
    /// The `RobodevProject` as JSON, or None when the folder has no `robodev/.robodev`.
    pub fn detect_project(&self, root: String) -> Option<String> {
        project::detect(&PathBuf::from(root)).and_then(|p| serde_json::to_string(&p).ok())
    }
    pub fn link_project(&self, root: String, project_id: String, api_url: Option<String>) -> R<()> {
        Ok(project::link(&PathBuf::from(root), &project_id, api_url.as_deref())?)
    }
    pub fn unlink_project(&self, root: String) -> R<bool> {
        Ok(project::unlink(&PathBuf::from(root))?)
    }
    /// The signed-in user's Robodev projects (`[ProjectSummary]`), for "open from Projects".
    pub fn list_projects(&self, api_url: Option<String>) -> R<String> {
        json(&self.core.client(api_url.as_deref()).list_projects()?)
    }
    /// Creates a Robodev project. Without `confirm` it fails with `ConfirmationNeeded`.
    pub fn create_project(&self, api_url: Option<String>, name: String, organization_id: Option<String>, confirm: bool) -> R<String> {
        json(&self.core.create_project(api_url.as_deref(), &name, organization_id.as_deref(), confirm)?)
    }

    // local database
    /// Hook: call when a workspace is created or resumed. Returns `WorkspaceDb` JSON.
    pub fn prepare_workspace(&self, root: String, project_key: String, workspace: String, base_workspace: String, workspace_dir: String, base_dir: String) -> R<String> {
        let p = self.project_at(&root)?;
        json(&self.core.prepare_workspace(&p, &project_key, &workspace, &base_workspace, &PathBuf::from(workspace_dir), &PathBuf::from(base_dir))?)
    }
    /// Hook: merge into the dev server's environment (`DATABASE_URL`).
    pub fn dev_server_env(&self, project_key: String, workspace: String) -> R<Vec<EnvVar>> {
        Ok(self.core.dev_server_env(&project_key, &workspace)?.into_iter().map(|(name, value)| EnvVar { name, value }).collect())
    }
    /// Hook: call from Discard. Park needs no call.
    pub fn discard_workspace(&self, project_key: String, workspace: String) -> R<bool> {
        Ok(self.core.discard_workspace(&project_key, &workspace)?)
    }
    /// Hook: call at quit.
    pub fn shutdown(&self) {
        for (_, mut t) in self.tailers.lock().unwrap_or_else(|e| e.into_inner()).drain() {
            t.stop();
        }
        self.core.shutdown();
    }

    // schema and migrations
    pub fn local_schema(&self, project_key: String, workspace: String) -> R<String> {
        json(&self.core.local_schema(&project_key, &workspace)?)
    }
    /// A hosted environment's schema (read-only credentials), `Schema` JSON.
    pub fn env_schema(&self, root: String, env: String) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let e = self.core.find_env(api.as_ref(), &p.project_id, &env)?;
        json(&self.core.env_schema(api.as_ref(), &e)?)
    }
    pub fn migration_status(&self, workspace_dir: String, project_key: String, workspace: String) -> R<String> {
        let set = migration_set_at(&workspace_dir)?;
        json(&self.core.migration_status(&project_key, &workspace, &set)?)
    }
    pub fn apply_migrations(&self, workspace_dir: String, project_key: String, workspace: String, through: Option<String>, confirm: bool) -> R<String> {
        let set = migration_set_at(&workspace_dir)?;
        json(&self.core.apply_migrations(&project_key, &workspace, &set, through.as_deref(), confirm)?)
    }
    pub fn rollback(&self, workspace_dir: String, project_key: String, workspace: String, base_workspace: String, keep_through: Option<String>, confirm: bool) -> R<String> {
        let set = migration_set_at(&workspace_dir)?;
        json(&self.core.rollback(&project_key, &workspace, &base_workspace, &set, keep_through.as_deref(), confirm)?)
    }
    pub fn drift(&self, workspace_dir: String, project_key: String, workspace: String) -> R<String> {
        let set = migration_set_at(&workspace_dir)?;
        json(&self.core.drift(&project_key, &workspace, &set)?)
    }
    /// `from`/`to`: `local` or an environment name. Returns `Comparison` JSON (headline, words, SQL).
    pub fn compare_schemas(&self, root: String, project_key: String, workspace: String, from: String, to: String) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        json(&self.core.compare(Some(api.as_ref()), &p.project_id, &project_key, &workspace, &where_of(&from), &where_of(&to))?)
    }
    /// Writes `NNNN_<slug>.sql` into the branch's migrations folder from the local-versus-`against` diff.
    pub fn generate_migration(&self, root: String, project_key: String, workspace: String, against: String, slug: String) -> R<String> {
        let p = self.project_at(&root)?;
        let dir = p.migrations_dir.clone().unwrap_or_else(|| p.backend_dir.join("migrations"));
        let api = self.api_for(&p);
        let c = self.core.compare(Some(api.as_ref()), &p.project_id, &project_key, &workspace, &where_of(&against), &Where::Local)?;
        Ok(migrations::generate(&dir, &slug, &c.diff)?)
    }

    // data
    pub fn data_page(&self, root: String, project_key: String, workspace: String, at: String, request_json: String) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let req: PageRequest = parse(&request_json)?;
        json(&self.core.data_page(Some(api.as_ref()), &p.project_id, &project_key, &workspace, &where_of(&at), &req)?)
    }
    /// `edit_json`: `{"op":"update","table","row","column","value"}`, `{"op":"insert","table","values"}` or `{"op":"delete","table","row"}`.
    pub fn data_edit(&self, root: String, project_key: String, workspace: String, at: String, edit_json: String) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let v: serde_json::Value = parse(&edit_json)?;
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let edit = match v["op"].as_str().unwrap_or("") {
            "update" => DataEdit::Update { table: s("table"), row: v["row"].clone(), column: s("column"), value: v["value"].clone() },
            "insert" => DataEdit::Insert { table: s("table"), values: v["values"].clone() },
            "delete" => DataEdit::Delete { table: s("table"), row: v["row"].clone() },
            other => return Err(fail("Invalid", format!("Unknown edit {other}."))),
        };
        json(&self.core.data_edit(Some(api.as_ref()), &p.project_id, &project_key, &workspace, &where_of(&at), edit)?)
    }
    /// What it undid, or None when there was nothing to undo.
    pub fn data_undo(&self, project_key: String, workspace: String) -> R<Option<String>> {
        Ok(self.core.data_undo(&project_key, &workspace)?)
    }
    pub fn data_undo_depth(&self, project_key: String, workspace: String) -> u32 {
        self.core.undo_depth(&project_key, &workspace) as u32
    }
    pub fn data_export(&self, root: String, project_key: String, workspace: String, at: String, request_json: String, csv: bool) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let req: PageRequest = parse(&request_json)?;
        Ok(self.core.data_export(Some(api.as_ref()), &p.project_id, &project_key, &workspace, &where_of(&at), &req, if csv { Format::Csv } else { Format::Json })?)
    }
    /// A `Console` as JSON: `{columns, rows, tag}` (cells are strings or null).
    pub fn sql_console(&self, root: String, project_key: String, workspace: String, at: String, sql: String) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let c = self.core.sql_console(Some(api.as_ref()), &p.project_id, &project_key, &workspace, &where_of(&at), &sql)?;
        json(&serde_json::json!({ "columns": c.columns, "rows": c.rows, "tag": c.tag }))
    }

    // APIs
    pub fn api_catalogue(&self, root: String) -> R<String> {
        json(&apis::catalogue(&self.project_at(&root)?))
    }
    pub fn saved_requests(&self, root: String) -> R<String> {
        json(&apis::list_requests(&PathBuf::from(root)))
    }
    pub fn save_request(&self, root: String, request_json: String) -> R<()> {
        Ok(apis::save_request(&PathBuf::from(root), &parse(&request_json)?)?)
    }
    pub fn delete_request(&self, root: String, name: String) -> R<bool> {
        Ok(apis::delete_request(&PathBuf::from(root), &name)?)
    }
    /// Sends a request to the workspace's local dev server only (`base_url` must be loopback).
    pub fn try_it(&self, base_url: String, method: String, path: String, body_json: Option<String>) -> R<String> {
        let body = match body_json {
            Some(b) => Some(parse::<serde_json::Value>(&b)?),
            None => None,
        };
        json(&apis::try_it(&crate::backend::client::CurlTransport::default(), &base_url, &method, &path, body.as_ref())?)
    }

    // environments, Share, logs, settings, backups
    /// `[EnvRow]` JSON: local first, then production, staging, previews.
    pub fn environments(&self, root: String, local_url: Option<String>, local_branch: String) -> R<String> {
        let p = self.project_at(&root)?;
        let resp = self.api_for(&p).environments(&p.project_id)?;
        json(&envs::rows(local_url.as_deref(), &local_branch, &resp))
    }
    /// Hook for `Workspaces.share`: after the pull request exists, waits up to `wait_seconds` for
    /// its preview and returns a `PreviewReport` (URL, migration result). Progress goes to the listener.
    pub fn share_preview(&self, root: String, workspace: String, pull_request: u64, branch: Option<String>, create_from: Option<String>, wait_seconds: u32) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let set = crate::backend::migration_set(&p).unwrap_or_default();
        let opts = ShareOptions { project_id: p.project_id.clone(), pull_request, branch, create_from, wait: Duration::from_secs(wait_seconds as u64), poll: Duration::from_secs(3) };
        let listener = self.listener.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut progress = |s: &str| {
            if let Some(l) = &listener {
                l.share_progress(workspace.clone(), s.to_string());
            }
        };
        json(&self.core.share_preview(api.as_ref(), &opts, &set, &mut progress)?)
    }
    pub fn secret_names(&self, root: String, env: String) -> R<String> {
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let e = self.core.find_env(api.as_ref(), &p.project_id, &env)?;
        json(&api.secret_names(&e.id)?)
    }
    pub fn backups(&self, root: String) -> R<String> {
        let p = self.project_at(&root)?;
        json(&self.api_for(&p).backups(&p.project_id, 30)?)
    }
    /// A restore always goes into a new project and needs `confirm`.
    pub fn restore_backup(&self, root: String, backup_id: String, into: String, confirm: bool) -> R<String> {
        if !confirm {
            return Err(fail("ConfirmationNeeded", format!("Restore backup {backup_id} into a new Robodev project called {into}? Your existing project is not changed.")));
        }
        let p = self.project_at(&root)?;
        json(&self.api_for(&p).restore_backup(&p.project_id, &backup_id, &into)?)
    }

    /// Dev server lines (from `WorkspaceListener.dev_server_output`) merged into the workspace's log feed.
    pub fn push_local_logs(&self, project_key: String, workspace: String, lines: Vec<String>) {
        self.core.push_local_logs(&project_key, &workspace, &lines);
    }
    /// `[LogLine]` JSON; `env` empty for local only. `query_json` is a `LogQuery`.
    pub fn logs(&self, root: String, project_key: String, workspace: String, env: String, query_json: String) -> R<String> {
        let q: LogQuery = if query_json.trim().is_empty() { LogQuery::default() } else { parse(&query_json)? };
        if env.is_empty() || env == "local" {
            return json(&self.core.logs(None, &project_key, &workspace, None, &q)?);
        }
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let e = self.core.find_env(api.as_ref(), &p.project_id, &env)?;
        json(&self.core.logs(Some(api.as_ref()), &project_key, &workspace, Some(&e), &q)?)
    }
    /// Starts following a hosted environment's logs; new lines arrive on the listener.
    pub fn follow_logs(&self, root: String, project_key: String, workspace: String, env: String) -> R<()> {
        let listener = self.listener.read().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| fail("Invalid", "Set a listener first."))?;
        let p = self.project_at(&root)?;
        let api = self.api_for(&p);
        let e = self.core.find_env(api.as_ref(), &p.project_id, &env)?;
        let t = Tailer::start(api, e, Duration::from_secs(2), self.core.feed(&project_key, &workspace), Arc::new(LogBridge { workspace: workspace.clone(), listener }));
        if let Some(mut old) = self.tailers.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{workspace}/{env}"), t) {
            old.stop();
        }
        Ok(())
    }
    pub fn stop_following_logs(&self, workspace: String, env: String) {
        if let Some(mut t) = self.tailers.lock().unwrap_or_else(|e| e.into_inner()).remove(&format!("{workspace}/{env}")) {
            t.stop();
        }
    }
}

fn migration_set_at(dir: &str) -> R<migrations::MigrationSet> {
    let p = project::detect(&PathBuf::from(dir)).ok_or_else(|| fail("NotAvailable", "This workspace is not a Robodev project."))?;
    crate::backend::migration_set(&p).ok_or_else(|| fail("NotAvailable", "This project has not turned on migrations (no robodev/migrations folder)."))
}

/// A fake Robodev API on a free local port, for the app's `--backendtest` (never the real service).
#[derive(uniffi::Object)]
pub struct FakeRobodevServer {
    fake: Mutex<Option<crate::backend::fake::FakeRobodev>>,
    url: String,
}

#[uniffi::export]
impl FakeRobodevServer {
    #[uniffi::constructor]
    pub fn start() -> Arc<FakeRobodevServer> {
        let fake = crate::backend::fake::FakeRobodev::start();
        let url = fake.url.clone();
        Arc::new(FakeRobodevServer { fake: Mutex::new(Some(fake)), url })
    }
    pub fn url(&self) -> String {
        self.url.clone()
    }
    pub fn token(&self) -> String {
        crate::backend::fake::TOKEN.to_string()
    }
    /// The preview environment the pull request's workflow would create (`status`: ready, provisioning, failed).
    pub fn add_preview(&self, pull_request: u64, status: String) {
        if let Some(f) = self.fake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f.add_preview(pull_request, &status);
        }
    }
    /// The read-only connection string handed out for an environment id (`prj_demo_staging`).
    pub fn set_connection(&self, env_id: String, url: String) {
        if let Some(f) = self.fake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f.with(|s| {
                s.connections.retain(|(i, _)| *i != env_id);
                s.connections.push((env_id, url));
            });
        }
    }
    /// `METHOD /path` of every request so far.
    pub fn requests(&self) -> Vec<String> {
        self.fake.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|f| f.requests().into_iter().map(|(m, p)| format!("{m} {p}")).collect()).unwrap_or_default()
    }
    pub fn stop(&self) {
        self.fake.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}
