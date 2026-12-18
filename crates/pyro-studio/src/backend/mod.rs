//! Backend mode's core (phase 12): the Robodev backend of a workspace.
//!
//! Everything here is Rust; `backend_ffi` is what Swift sees. Pieces:
//!
//! * `project`: is this repo a Robodev project (`robodev/.robodev`), and what does it declare;
//! * `api` + `client`: the `/v1` shapes Studio shows (`RobodevApi`), a curl transport, auth from a
//!   host callback or the CLI's own credential file, and the staging/production read-only guard;
//! * `localdb`: a private PostgreSQL cluster under the Studio data dir with one database per
//!   workspace, cloned from the base workspace's database;
//! * `schema`, `migrations`, `data`, `apis`, `envs`, `logs`: what the Backend mode views show;
//! * `fake`: a fake Robodev API server (real TCP, real HTTP) that every test talks to.
//!
//! **Nothing in this module calls the real Robodev service unless a host hands the client a token
//! and a base URL.** Tests use `fake::FakeRobodev` only.

pub mod actions;
pub mod api;
pub mod apis;
pub mod client;
pub mod data;
pub mod envs;
pub mod fake;
pub mod localdb;
pub mod logs;
pub mod migrations;
pub mod project;
pub mod schema;

use std::fmt;

/// Why a Backend call did not happen. `message()` is always a sentence to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendError {
    /// Not a Robodev project, not linked, or not signed in.
    NotAvailable(String),
    /// Staging and production (and previews, for schema changes) are read-only in Studio.
    ReadOnly(String),
    /// A destructive or remote-mutating call that needs `confirm = true`.
    ConfirmationNeeded(String),
    Invalid(String),
    NotFound(String),
    /// The Robodev API answered with an error status.
    Api { status: u16, code: String, message: String },
    /// The local database or one of its tools failed.
    Database(String),
    /// A tool the feature needs is not installed (PostgreSQL, curl).
    ToolMissing(String),
    Io(String),
}

impl BackendError {
    pub fn message(&self) -> String {
        match self {
            BackendError::NotAvailable(m)
            | BackendError::ReadOnly(m)
            | BackendError::ConfirmationNeeded(m)
            | BackendError::Invalid(m)
            | BackendError::NotFound(m)
            | BackendError::Database(m)
            | BackendError::ToolMissing(m)
            | BackendError::Io(m) => m.clone(),
            BackendError::Api { message, .. } => message.clone(),
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            BackendError::NotAvailable(_) => "NotAvailable",
            BackendError::ReadOnly(_) => "ReadOnly",
            BackendError::ConfirmationNeeded(_) => "ConfirmationNeeded",
            BackendError::Invalid(_) => "Invalid",
            BackendError::NotFound(_) => "NotFound",
            BackendError::Api { .. } => "Api",
            BackendError::Database(_) => "Database",
            BackendError::ToolMissing(_) => "ToolMissing",
            BackendError::Io(_) => "Io",
        }
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}
impl std::error::Error for BackendError {}

impl From<std::io::Error> for BackendError {
    fn from(e: std::io::Error) -> Self {
        BackendError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, BackendError>;

/// Milliseconds since 1970.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ───────────────────────────── the orchestrator ─────────────────────────────

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use api::{EnvClass, EnvironmentView, RobodevApi};
use client::{CredentialsFile, CurlTransport, RobodevClient, TokenSource, Transport};
use data::{Format, PageRequest, UndoLog};
use envs::{EnvAction, PreviewReport, ShareOptions};
use localdb::{database_name, Conn, LocalDb, PgTools};
use logs::{LogFeed, LogLine, LogQuery};
use migrations::MigrationSet;
use schema::Schema;

#[derive(Default)]
pub struct Options {
    /// Studio's data dir (`Manager::data_dir()`); the cluster lives in `<data_dir>/backend`.
    pub data_dir: PathBuf,
    /// Directory holding the PostgreSQL binaries; default: found on this machine.
    pub pg_bin: Option<PathBuf>,
    pub transport: Option<Arc<dyn Transport>>,
}

/// Which database a data call means.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Where {
    /// This workspace's local database.
    Local,
    /// A hosted environment by name (`pr-12`, `staging`, `production`): read-only.
    Env(String),
}

/// What `prepare_workspace` made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDb {
    pub database: String,
    pub url: String,
    pub cloned_from: String,
    pub pending_migrations: Vec<String>,
}

pub struct Backend {
    data_dir: PathBuf,
    db: Option<LocalDb>,
    tokens: RwLock<Arc<dyn TokenSource>>,
    transport: Arc<dyn Transport>,
    undo: UndoLog,
    feeds: Mutex<HashMap<String, Arc<LogFeed>>>,
}

impl Backend {
    pub fn new(options: Options) -> Backend {
        let tools = options.pg_bin.map(|bin_dir| PgTools { bin_dir }).or_else(PgTools::find);
        let backend_dir = options.data_dir.join("backend");
        let tokens: Arc<dyn TokenSource> = match CredentialsFile::at_default() {
            Some(c) => Arc::new(c),
            None => Arc::new(client::StaticToken(None)),
        };
        Backend {
            db: tools.map(|t| LocalDb::new(&backend_dir, t)),
            data_dir: options.data_dir,
            tokens: RwLock::new(tokens),
            transport: options.transport.unwrap_or_else(|| Arc::new(CurlTransport::default())),
            undo: UndoLog::default(),
            feeds: Mutex::new(HashMap::new()),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The host (the Swift app owns sign-in) supplies the token. `None`: the CLI's
    /// `~/.robodev/credentials.json` is read (read-only) on every call.
    pub fn set_token_source(&self, source: Option<Arc<dyn TokenSource>>) {
        let s = source.or_else(|| CredentialsFile::at_default().map(|c| Arc::new(c) as Arc<dyn TokenSource>)).unwrap_or_else(|| Arc::new(client::StaticToken(None)));
        *self.tokens.write().unwrap_or_else(|e| e.into_inner()) = s;
    }

    pub fn signed_in(&self) -> bool {
        self.tokens.read().unwrap_or_else(|e| e.into_inner()).token().is_some()
    }

    pub fn postgres_available(&self) -> bool {
        self.db.is_some()
    }

    fn localdb(&self) -> Result<&LocalDb> {
        self.db.as_ref().ok_or_else(|| BackendError::ToolMissing("PostgreSQL is not installed. Install it (brew install postgresql@17) so each workspace can have its own local database.".into()))
    }

    pub fn client(&self, api_url: Option<&str>) -> RobodevClient {
        RobodevClient::new(api_url.unwrap_or(""), self.transport.clone(), self.tokens.read().unwrap_or_else(|e| e.into_inner()).clone())
    }

    pub fn project_client(&self, p: &project::RobodevProject) -> RobodevClient {
        self.client(p.api_url.as_deref())
    }

    // ── projects ──

    pub fn detect(&self, root: &Path) -> Option<project::RobodevProject> {
        project::detect(root)
    }

    /// Creating a Robodev project changes the account: it needs `confirm`.
    pub fn create_project(&self, api_url: Option<&str>, name: &str, organization_id: Option<&str>, confirm: bool) -> Result<api::ProjectSummary> {
        if !confirm {
            return Err(BackendError::ConfirmationNeeded(format!("Create a Robodev project called {name}? This creates it in your Robodev account.")));
        }
        if name.trim().is_empty() {
            return Err(BackendError::Invalid("Name the project.".into()));
        }
        self.client(api_url).create_project(name.trim(), organization_id)
    }

    // ── local database lifecycle ──

    /// Gives a workspace its database (cloned from the base's) and says what is pending. The base
    /// workspace's database is created on first use and built from the base's migrations.
    pub fn prepare_workspace(&self, project: &project::RobodevProject, project_key: &str, workspace: &str, base_workspace: &str, workspace_dir: &Path, base_dir: &Path) -> Result<WorkspaceDb> {
        let db = self.localdb()?;
        let psql = db.psql();
        let fresh_base = db.info(project_key, base_workspace).is_none();
        let base = db.ensure_base(project_key, base_workspace)?;
        if fresh_base {
            if let Some(set) = migration_set(&project::detect(base_dir).unwrap_or_else(|| project.clone())) {
                let conn = db.conn(&base.database)?;
                let r = migrations::apply(&psql, &conn, &set, None)?;
                if let Some((f, m)) = r.failed {
                    return Err(BackendError::Database(format!("The base's migration {f} did not apply to its new local database: {m}")));
                }
            }
        }
        let info = if workspace == base_workspace { base } else { db.ensure_workspace(project_key, workspace, base_workspace)? };
        let conn = db.conn(&info.database)?;
        let pending = match migration_set(&project::detect(workspace_dir).unwrap_or_else(|| project.clone())) {
            Some(set) => migrations::local_status(&psql, &conn, &set)?.pending().iter().map(|r| r.name.clone()).collect(),
            None => vec![],
        };
        Ok(WorkspaceDb { url: conn.url(), database: info.database, cloned_from: info.cloned_from, pending_migrations: pending })
    }

    /// Environment variables for the workspace's dev server (`DATABASE_URL`). Hook: merge into
    /// the dev server's environment at start; with Robodev run `robodev dev --database-url "$DATABASE_URL"`.
    pub fn dev_server_env(&self, project_key: &str, workspace: &str) -> Result<Vec<(String, String)>> {
        let url = self.localdb()?.url(project_key, workspace)?;
        Ok(vec![("DATABASE_URL".into(), url)])
    }

    /// Discard: drops the workspace's database. Park keeps it (nothing to call).
    pub fn discard_workspace(&self, project_key: &str, workspace: &str) -> Result<bool> {
        let Some(db) = &self.db else { return Ok(false) };
        self.undo.clear(&database_name(project_key, workspace));
        db.drop_workspace(project_key, workspace)
    }

    /// Stops the private cluster. Idempotent. Call when the app quits.
    pub fn shutdown(&self) {
        if let Some(db) = &self.db {
            let _ = db.stop();
        }
    }

    // ── schema and migrations ──

    fn local_conn(&self, project_key: &str, workspace: &str) -> Result<(Conn, String)> {
        let db = self.localdb()?;
        let name = database_name(project_key, workspace);
        if !db.database_exists(&name)? {
            return Err(BackendError::NotFound("This workspace has no local database yet.".into()));
        }
        Ok((db.conn(&name)?, name))
    }

    pub fn local_schema(&self, project_key: &str, workspace: &str) -> Result<Schema> {
        let (c, _) = self.local_conn(project_key, workspace)?;
        schema::introspect(&self.localdb()?.psql(), &c)
    }

    pub fn migration_status(&self, project_key: &str, workspace: &str, set: &MigrationSet) -> Result<migrations::MigrationStatus> {
        let (c, _) = self.local_conn(project_key, workspace)?;
        migrations::local_status(&self.localdb()?.psql(), &c, set)
    }

    /// Applies this branch's pending migrations to the workspace's database only. Destructive
    /// statements need `confirm`.
    pub fn apply_migrations(&self, project_key: &str, workspace: &str, set: &MigrationSet, through: Option<&str>, confirm: bool) -> Result<migrations::ApplyResult> {
        let (c, name) = self.local_conn(project_key, workspace)?;
        let st = migrations::local_status(&self.localdb()?.psql(), &c, set)?;
        let risky: Vec<String> = st.pending().iter().flat_map(|r| r.warnings.clone()).collect();
        if !risky.is_empty() && !confirm {
            return Err(BackendError::ConfirmationNeeded(format!("These pending migrations lose data in this workspace's database: {}", risky.join("; "))));
        }
        self.undo.clear(&name);
        migrations::apply(&self.localdb()?.psql(), &c, set, through)
    }

    /// Rebuilds the workspace's database from base and re-applies the branch's files up to
    /// `keep_through` (None: leave them all pending). The local database's data is lost: needs `confirm`.
    pub fn rollback(&self, project_key: &str, workspace: &str, base_workspace: &str, set: &MigrationSet, keep_through: Option<&str>, confirm: bool) -> Result<migrations::ApplyResult> {
        if !confirm {
            return Err(BackendError::ConfirmationNeeded("Rolling back starts this workspace's database again from base. Rows you added here are lost.".into()));
        }
        let db = self.localdb()?;
        self.undo.clear(&database_name(project_key, workspace));
        let info = db.reset_workspace(project_key, workspace, base_workspace)?;
        let c = db.conn(&info.database)?;
        match keep_through {
            Some(t) => migrations::apply(&db.psql(), &c, set, Some(t)),
            None => Ok(migrations::ApplyResult::default()),
        }
    }

    pub fn drift(&self, project_key: &str, workspace: &str, set: &MigrationSet) -> Result<migrations::Drift> {
        let (c, _) = self.local_conn(project_key, workspace)?;
        migrations::drift(self.localdb()?, &c, set)
    }

    /// Introspects a hosted environment through read-only credentials.
    pub fn env_schema(&self, api: &dyn RobodevApi, env: &EnvironmentView) -> Result<Schema> {
        let (conn, _) = self.remote_conn(api, env)?;
        schema::introspect(&self.psql_any()?, &conn)
    }

    fn psql_any(&self) -> Result<localdb::Psql> {
        Ok(self.localdb()?.psql())
    }

    fn remote_conn(&self, api: &dyn RobodevApi, env: &EnvironmentView) -> Result<(Conn, EnvClass)> {
        let c = api.read_only_connection(&env.id)?;
        Ok((Conn::from_url(&c.connection_string, true)?, env.class()))
    }

    /// Plain words and SQL for "from" against "to": each side `Where::Local` or an environment.
    pub fn compare(&self, api: Option<&dyn RobodevApi>, project_id: &str, project_key: &str, workspace: &str, from: &Where, to: &Where) -> Result<schema::Comparison> {
        let side = |w: &Where| -> Result<(String, Schema)> {
            match w {
                Where::Local => Ok(("this workspace".to_string(), self.local_schema(project_key, workspace)?)),
                Where::Env(n) => {
                    let api = api.ok_or_else(|| BackendError::NotAvailable("Sign in to Robodev to compare with an environment.".into()))?;
                    let env = self.find_env(api, project_id, n)?;
                    Ok((n.clone(), self.env_schema(api, &env)?))
                }
            }
        };
        let (fname, f) = side(from)?;
        let (tname, t) = side(to)?;
        Ok(schema::compare(&fname, &f, &tname, &t))
    }

    pub fn find_env(&self, api: &dyn RobodevApi, project_id: &str, name: &str) -> Result<EnvironmentView> {
        api.environments(project_id)?.environments.into_iter().find(|e| e.name == name || e.id == name).ok_or_else(|| BackendError::NotFound(format!("No environment named {name} in this project.")))
    }

    // ── data ──

    fn data_target(&self, api: Option<&dyn RobodevApi>, project_id: &str, project_key: &str, workspace: &str, w: &Where) -> Result<(Conn, EnvClass, String)> {
        match w {
            Where::Local => {
                let (c, name) = self.local_conn(project_key, workspace)?;
                Ok((c, EnvClass::Local, name))
            }
            Where::Env(n) => {
                let api = api.ok_or_else(|| BackendError::NotAvailable("Sign in to Robodev to browse an environment.".into()))?;
                let env = self.find_env(api, project_id, n)?;
                envs::guard(env.class(), n, EnvAction::ReadRows)?;
                let (c, class) = self.remote_conn(api, &env)?;
                Ok((c, class, format!("remote:{n}")))
            }
        }
    }

    pub fn data_page(&self, api: Option<&dyn RobodevApi>, project_id: &str, project_key: &str, workspace: &str, w: &Where, req: &PageRequest) -> Result<data::Page> {
        let (c, class, _) = self.data_target(api, project_id, project_key, workspace, w)?;
        let psql = self.psql_any()?;
        let s = schema::introspect(&psql, &c)?;
        data::page(&psql, &c, &s, class, req)
    }

    pub fn data_export(&self, api: Option<&dyn RobodevApi>, project_id: &str, project_key: &str, workspace: &str, w: &Where, req: &PageRequest, format: Format) -> Result<String> {
        let (c, class, _) = self.data_target(api, project_id, project_key, workspace, w)?;
        let psql = self.psql_any()?;
        let s = schema::introspect(&psql, &c)?;
        data::export(&psql, &c, &s, class, req, format)
    }

    /// `edit` on a hosted environment is refused by the guard before any connection is made.
    pub fn data_edit(&self, api: Option<&dyn RobodevApi>, project_id: &str, project_key: &str, workspace: &str, w: &Where, edit: DataEdit) -> Result<data::EditResult> {
        if let Where::Env(n) = w {
            let class = match api {
                Some(a) => self.find_env(a, project_id, n)?.class(),
                None => EnvClass::Production,
            };
            envs::guard(class, n, EnvAction::WriteRows)?;
        }
        let (c, class, name) = self.data_target(api, project_id, project_key, workspace, w)?;
        let psql = self.psql_any()?;
        let s = schema::introspect(&psql, &c)?;
        match edit {
            DataEdit::Update { table, row, column, value } => data::update_cell(&psql, &c, &s, class, &self.undo, &name, &table, &row, &column, &value),
            DataEdit::Insert { table, values } => data::insert_row(&psql, &c, &s, class, &self.undo, &name, &table, &values),
            DataEdit::Delete { table, row } => data::delete_row(&psql, &c, &s, class, &self.undo, &name, &table, &row),
        }
    }

    pub fn data_undo(&self, project_key: &str, workspace: &str) -> Result<Option<String>> {
        let (c, name) = self.local_conn(project_key, workspace)?;
        let psql = self.psql_any()?;
        let s = schema::introspect(&psql, &c)?;
        data::undo_last(&psql, &c, &s, EnvClass::Local, &self.undo, &name)
    }

    pub fn undo_depth(&self, project_key: &str, workspace: &str) -> usize {
        self.undo.depth(&database_name(project_key, workspace))
    }

    pub fn sql_console(&self, api: Option<&dyn RobodevApi>, project_id: &str, project_key: &str, workspace: &str, w: &Where, sql: &str) -> Result<localdb::Console> {
        let (c, class, _) = self.data_target(api, project_id, project_key, workspace, w)?;
        data::console(&self.psql_any()?, &c, class, sql)
    }

    // ── logs ──

    pub fn feed(&self, project_key: &str, workspace: &str) -> Arc<LogFeed> {
        self.feeds.lock().unwrap_or_else(|e| e.into_inner()).entry(format!("{project_key}/{workspace}")).or_default().clone()
    }

    /// The dev server's new output lines (from `WorkspaceListener::dev_server_output`).
    pub fn push_local_logs(&self, project_key: &str, workspace: &str, lines: &[String]) -> Vec<LogLine> {
        self.feed(project_key, workspace).push_local(lines)
    }

    /// Fetches the remote rows of one environment into the workspace's feed, then queries it.
    pub fn logs(&self, api: Option<&dyn RobodevApi>, project_key: &str, workspace: &str, env: Option<&EnvironmentView>, q: &LogQuery) -> Result<Vec<LogLine>> {
        let feed = self.feed(project_key, workspace);
        if let (Some(api), Some(e)) = (api, env) {
            let mut lines = vec![];
            for r in api.request_logs(&e.id, 200, None)? {
                lines.extend(logs::from_request(&e.name, &r));
            }
            for r in api.job_logs(&e.id, 100)? {
                lines.extend(logs::from_job(&e.name, &r));
            }
            for d in api.deployments(&e.id, 20)? {
                lines.extend(logs::from_deploy(&e.name, &d));
            }
            feed.add(lines);
        }
        Ok(logs::query(&feed.all(), q))
    }

    // ── Share ──

    /// Hook for `Manager::share`, called after the pull request exists: waits for the pull
    /// request's preview and reports its URL and migration result.
    pub fn share_preview(&self, api: &dyn RobodevApi, opts: &ShareOptions, set: &MigrationSet, progress: &mut dyn FnMut(&str)) -> Result<PreviewReport> {
        envs::share_preview(api, opts, set, progress)
    }
}

/// A change to one row.
#[derive(Clone, Debug)]
pub enum DataEdit {
    Update { table: String, row: Value, column: String, value: Value },
    Insert { table: String, values: Value },
    Delete { table: String, row: Value },
}

/// The migration files of a project, or None when it has not opted in (no `migrations/` folder).
pub fn migration_set(p: &project::RobodevProject) -> Option<MigrationSet> {
    p.migrations_dir.as_ref().map(|d| migrations::collect(d))
}
