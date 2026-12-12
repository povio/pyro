//! The `/v1` shapes Studio shows and the `RobodevApi` trait over them.
//!
//! Verified against `robodev-lite` (packages/runtime/src/mcp/environment-tools.ts,
//! backup-tools.ts, packages/cli/src/{logs,migrations,db,api,projects}.ts, apps/be/src/backups):
//! the environment, backup, restore, migrations-state, connection and request-log shapes and the
//! route paths. **Assumed** (the CLI uses them but no type is exported, so the field names are
//! read from usage): `Deployment`, `Secret`, `CreatedProject`. Every field is optional on read so
//! a newer Starbase never breaks Studio.
//!
//! An *environment* has its own project id (`EnvironmentView.id`): the CLI sends environment-
//! scoped calls to `/v1/projects/<environment id>/...` (packages/cli/src/index.ts
//! `resolveEnvironmentTarget`). The trait therefore takes an environment id for everything but
//! `environments` and `create_preview`, which take the project id.

use serde::{Deserialize, Serialize};

use super::Result;

/// What kind of place an environment is, for the read-only rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvClass {
    /// The workspace's own local database and dev server.
    Local,
    /// A `pr-N` preview.
    Preview,
    /// A standard environment that is not the default (staging, qa, ...).
    Staging,
    /// The default environment (`isDefault`).
    Production,
}

impl EnvClass {
    /// May Studio change data or schema there? Only on the local database.
    pub fn writable(self) -> bool {
        matches!(self, EnvClass::Local)
    }
    pub fn label(self) -> &'static str {
        match self {
            EnvClass::Local => "local",
            EnvClass::Preview => "preview",
            EnvClass::Staging => "staging",
            EnvClass::Production => "production",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct LastDeploy {
    pub at: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewInfo {
    pub pull_request: u64,
    pub branch: Option<String>,
    pub source: String,
    /// `provisioning`, `ready` or `failed`.
    pub status: String,
    pub error: Option<String>,
    pub ttl_days: u32,
    pub expires_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvironmentView {
    pub id: String,
    pub name: String,
    /// `standard` or `preview`.
    pub kind: String,
    pub is_default: bool,
    pub url: String,
    pub branch: Option<String>,
    pub created_at: String,
    pub copied_from: Option<String>,
    pub last_deploy: Option<LastDeploy>,
    pub databases: Vec<String>,
    pub preview: Option<PreviewInfo>,
}

impl EnvironmentView {
    pub fn class(&self) -> EnvClass {
        if self.kind == "preview" {
            EnvClass::Preview
        } else if self.is_default {
            EnvClass::Production
        } else {
            EnvClass::Staging
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewsSummary {
    pub enabled: bool,
    pub from: Option<String>,
    pub trigger: String,
    pub label: String,
    pub ttl_days: u32,
    /// `committed`, `missing` or `customized`.
    pub workflow: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RepositoryInfo {
    pub linked: bool,
    pub branch_deploys: String,
    pub preview_cleanup: Option<String>,
    pub previews: Option<PreviewsSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvironmentsResponse {
    pub environments: Vec<EnvironmentView>,
    pub limit: u32,
    pub preview_limit: Option<u32>,
    pub previews_available: Option<bool>,
    pub repository: RepositoryInfo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewCreateResponse {
    pub created: bool,
    pub environment: EnvironmentView,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AppliedRow {
    pub name: String,
    pub applied_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct LastFailure {
    pub file: Option<String>,
    pub code: Option<String>,
    pub message: String,
    pub at: String,
}

/// `GET /v1/projects/:id/migrations`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MigrationsState {
    pub enabled: bool,
    pub enabled_at: Option<String>,
    pub applied: Vec<AppliedRow>,
    pub last_failure: Option<LastFailure>,
}

/// `GET /v1/projects/:id/database/connection[?read_only=true]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ConnectionBody {
    pub connection_string: String,
    pub database_page_url: String,
    pub database_name: String,
    pub environment: String,
    /// `read_write` or `read_only`.
    pub access: String,
}

/// A row of `GET /v1/projects/:id/logs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RequestLogRow {
    pub id: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub duration_ms: f64,
    pub at: String,
    pub request_id: Option<String>,
    pub error: Option<String>,
    pub error_message: Option<String>,
    pub via: Option<String>,
    pub tool: Option<String>,
    pub console: Vec<String>,
}

/// A row of `GET /v1/projects/:id/handler-logs?source=job`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct JobLogRow {
    pub id: String,
    pub at: String,
    pub job_id: Option<String>,
    pub job_name: Option<String>,
    pub job_status: Option<String>,
    pub duration_ms: Option<f64>,
    pub lines: Vec<String>,
}

/// A row of `GET /v1/projects/:id/deploy-logs`. Field names assumed from `robodev logs --deploy`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Deployment {
    pub id: String,
    pub status: String,
    pub at: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub source: Option<String>,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupDatabase {
    pub name: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupSummaryBody {
    pub databases: Vec<BackupDatabase>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupView {
    pub id: String,
    /// `running`, `succeeded` or `failed`.
    pub status: String,
    /// `nightly` or `manual`.
    pub trigger: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub size_bytes: Option<u64>,
    pub summary: Option<BackupSummaryBody>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupList {
    pub configured: bool,
    pub reason: Option<String>,
    pub health: Option<String>,
    pub last_success_at: Option<String>,
    pub backups: Vec<BackupView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RestoreView {
    pub id: String,
    pub status: String,
    pub step: Option<String>,
    pub name: Option<String>,
    pub target_project_id: Option<String>,
    pub target_project_url: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

/// A secret as the list route returns it: the name only. A value never crosses this boundary:
/// deserialisation ignores any `value` field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SecretName {
    pub name: String,
    pub updated_at: Option<String>,
}

/// `GET /v1/projects` entries (CLI `ListedProject`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub api_url: String,
}

/// What Studio asks of Robodev. Every method takes ids the caller got from `environments`.
/// The client (`client::RobodevClient`) implements it over HTTP; tests use the same client
/// against `fake::FakeRobodev`.
pub trait RobodevApi: Send + Sync {
    /// `GET /v1/projects`.
    fn list_projects(&self) -> Result<Vec<ProjectSummary>>;
    /// `POST /v1/projects`: mutating, account level. Callers confirm first.
    fn create_project(&self, name: &str, organization_id: Option<&str>) -> Result<ProjectSummary>;
    /// `GET /v1/projects/:id/environments`.
    fn environments(&self, project_id: &str) -> Result<EnvironmentsResponse>;
    /// `POST /v1/projects/:id/environments/previews`.
    fn create_preview(&self, project_id: &str, from: &str, pull_request: u64, branch: Option<&str>, ttl_days: Option<u32>) -> Result<PreviewCreateResponse>;
    /// `GET /v1/projects/:envId/migrations`.
    fn migrations(&self, env_id: &str) -> Result<MigrationsState>;
    /// `GET /v1/projects/:envId/database/connection?read_only=true`. Only read-only credentials
    /// are ever requested by Studio.
    fn read_only_connection(&self, env_id: &str) -> Result<ConnectionBody>;
    /// `GET /v1/projects/:envId/logs?limit=&status=`.
    fn request_logs(&self, env_id: &str, limit: u32, status: Option<&str>) -> Result<Vec<RequestLogRow>>;
    /// `GET /v1/projects/:envId/handler-logs?source=job&limit=`.
    fn job_logs(&self, env_id: &str, limit: u32) -> Result<Vec<JobLogRow>>;
    /// `GET /v1/projects/:envId/deploy-logs`.
    fn deployments(&self, env_id: &str, limit: u32) -> Result<Vec<Deployment>>;
    /// `GET /v1/projects/:envId/secrets`: names only.
    fn secret_names(&self, env_id: &str) -> Result<Vec<SecretName>>;
    /// `GET /v1/projects/:id/backups?limit=`.
    fn backups(&self, project_id: &str, limit: u32) -> Result<BackupList>;
    /// `POST /v1/projects/:id/backups/:backupId/restore`: always into a new project.
    fn restore_backup(&self, project_id: &str, backup_id: &str, into: &str) -> Result<RestoreView>;
}
