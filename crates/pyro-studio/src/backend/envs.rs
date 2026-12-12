//! Environments: what is deployed where, the read-only rules, and Share.
//!
//! Verified (`robodev-lite`): production is the default environment (`isDefault`); up to four more
//! standard environments (staging, ...); up to ten `pr-N` previews copied once from a non-production
//! standard environment (structure and auth users, no app rows), 7-day TTL extended by deploys. A
//! preview is created by the pull request's workflow (`.github/workflows/robodev-preview.yml`,
//! committed by Starbase when the repository's preview setting is on): on `opened`, `reopened` and
//! `synchronize` it runs `robodev env preview create --from <env> --pr <n> --branch <ref>
//! --if-missing` and deploys the branch, and a deploy applies the branch's pending migrations
//! (`runtime/src/migrations.ts` "Shared by Starbase (deploy)"). So **Share does not create the
//! preview itself when the repository has previews on**: it waits for it and reports the URL and
//! the migration result. When previews are off it can create the preview (`POST .../previews`,
//! `ifMissing`), after which the first deploy of the pull request brings the migrations.
//! There is no promotion between environments: each is deployed from source.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::api::*;
use super::migrations::{self, MigrationSet, MigrationStatus};
use super::{BackendError, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnvRow {
    pub id: String,
    pub name: String,
    pub class: EnvClass,
    pub url: String,
    pub branch: Option<String>,
    pub last_deploy_at: Option<String>,
    pub last_deploy_status: Option<String>,
    pub databases: Vec<String>,
    /// Previews: `provisioning`, `ready`, `failed`.
    pub preview_status: Option<String>,
    pub pull_request: Option<u64>,
    pub expires_at: Option<String>,
    pub read_only: bool,
}

impl From<&EnvironmentView> for EnvRow {
    fn from(e: &EnvironmentView) -> EnvRow {
        let class = e.class();
        EnvRow {
            id: e.id.clone(),
            name: e.name.clone(),
            class,
            url: e.url.clone(),
            branch: e.branch.clone().or_else(|| e.preview.as_ref().and_then(|p| p.branch.clone())),
            last_deploy_at: e.last_deploy.as_ref().map(|d| d.at.clone()),
            last_deploy_status: e.last_deploy.as_ref().map(|d| d.status.clone()),
            databases: e.databases.clone(),
            preview_status: e.preview.as_ref().map(|p| p.status.clone()),
            pull_request: e.preview.as_ref().map(|p| p.pull_request),
            expires_at: e.preview.as_ref().map(|p| p.expires_at.clone()),
            read_only: !class.writable(),
        }
    }
}

/// The environment list: this workspace's local environment first, then production, the other
/// standard environments, and previews (the order Starbase returns).
pub fn rows(local_url: Option<&str>, local_branch: &str, remote: &EnvironmentsResponse) -> Vec<EnvRow> {
    let mut out = vec![EnvRow {
        id: "local".into(),
        name: "local".into(),
        class: EnvClass::Local,
        url: local_url.unwrap_or("").into(),
        branch: Some(local_branch.into()),
        last_deploy_at: None,
        last_deploy_status: None,
        databases: vec![],
        preview_status: None,
        pull_request: None,
        expires_at: None,
        read_only: false,
    }];
    out.extend(remote.environments.iter().map(EnvRow::from));
    out
}

/// Things someone may ask of an environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvAction {
    ReadRows,
    WriteRows,
    ApplyMigration,
    RunWriteSql,
    Deploy,
    SetSecret,
    DeleteEnvironment,
    RestartWorker,
}

impl EnvAction {
    fn label(self) -> &'static str {
        match self {
            EnvAction::ReadRows => "read rows from",
            EnvAction::WriteRows => "change rows in",
            EnvAction::ApplyMigration => "apply a migration to",
            EnvAction::RunWriteSql => "run a write in",
            EnvAction::Deploy => "deploy to",
            EnvAction::SetSecret => "change a secret in",
            EnvAction::DeleteEnvironment => "delete",
            EnvAction::RestartWorker => "restart",
        }
    }
}

/// The read-only rule, in one place. Reads are fine everywhere (hosted ones through read-only
/// credentials). Anything else is allowed on `Local` only; on a hosted environment it is
/// refused here, whatever the API would allow: staging and production changes go through Git and
/// Robodev's own deploys, previews are deployed by their pull request.
pub fn guard(class: EnvClass, env_name: &str, action: EnvAction) -> Result<()> {
    if action == EnvAction::ReadRows || class == EnvClass::Local {
        return Ok(());
    }
    let what = action.label();
    Err(BackendError::ReadOnly(match class {
        EnvClass::Production => format!("Studio cannot {what} production ({env_name}). Production is read-only here: ship the change through the pull request and Robodev's deploy."),
        EnvClass::Staging => format!("Studio cannot {what} {env_name}. Staging is read-only here: ship the change through the pull request and Robodev's deploy."),
        _ => format!("Studio cannot {what} {env_name}. A preview is deployed by its pull request, so push to the branch instead."),
    }))
}

// ───────────────────────────── Share ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewReport {
    pub pull_request: u64,
    /// `pr-<n>`
    pub name: String,
    /// `waiting`, `provisioning`, `ready`, `failed`, `timed_out`, `not_enabled`.
    pub state: String,
    pub url: Option<String>,
    pub environment: Option<EnvRow>,
    /// The branch's migrations against what the preview has applied (names only are known).
    pub migrations: Option<MigrationStatus>,
    /// The last failed deploy's message on the preview, if any.
    pub migration_failure: Option<String>,
    /// One or two sentences for the workspace's Share card.
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct ShareOptions {
    pub project_id: String,
    pub pull_request: u64,
    pub branch: Option<String>,
    /// Create the preview ourselves when the repository has previews off and none exists. The
    /// source environment: the repository's preview source, else this.
    pub create_from: Option<String>,
    pub wait: Duration,
    pub poll: Duration,
}

/// Waits for (or creates) the preview of a pull request and reports it. `progress` is told each
/// step in words. A preview that is not there yet is not an error: the report says so.
pub fn share_preview(api: &dyn RobodevApi, opts: &ShareOptions, set: &MigrationSet, progress: &mut dyn FnMut(&str)) -> Result<PreviewReport> {
    let name = format!("pr-{}", opts.pull_request);
    let started = Instant::now();
    let mut created_note = String::new();
    let mut tried_create = false;
    loop {
        let resp = api.environments(&opts.project_id)?;
        let env = resp.environments.iter().find(|e| e.name == name && e.kind == "preview").cloned();
        let enabled = resp.repository.previews.as_ref().map(|p| p.enabled).unwrap_or(false);
        match env {
            Some(e) => {
                let status = e.preview.as_ref().map(|p| p.status.clone()).unwrap_or_else(|| "ready".into());
                match status.as_str() {
                    "ready" => return finish_ready(api, &name, opts.pull_request, &e, set, &created_note),
                    "failed" => {
                        let err = e.preview.as_ref().and_then(|p| p.error.clone()).unwrap_or_default();
                        return Ok(PreviewReport {
                            pull_request: opts.pull_request,
                            name,
                            state: "failed".into(),
                            url: None,
                            environment: Some(EnvRow::from(&e)),
                            migrations: None,
                            migration_failure: None,
                            message: format!("The preview could not be created{}. Delete it in Robodev and push again.", if err.is_empty() { String::new() } else { format!(": {err}") }),
                        });
                    }
                    _ => progress(&format!("{name} is being created")),
                }
            }
            None if !enabled => {
                let source = opts.create_from.clone().or_else(|| resp.repository.previews.as_ref().and_then(|p| p.from.clone()));
                if let (Some(from), false) = (source, tried_create) {
                    tried_create = true;
                    progress(&format!("Creating {name} from {from}"));
                    let r = api.create_preview(&opts.project_id, &from, opts.pull_request, opts.branch.as_deref(), None)?;
                    created_note = format!("Created {name} from {from}. The pull request's first deploy brings this branch's migrations. ");
                    for w in r.warnings {
                        progress(&w);
                    }
                    continue;
                }
                if tried_create {
                    progress(&format!("Waiting for {name}"));
                } else {
                    return Ok(PreviewReport {
                        pull_request: opts.pull_request,
                        name,
                        state: "not_enabled".into(),
                        url: None,
                        environment: None,
                        migrations: None,
                        migration_failure: None,
                        message: "Pull request previews are off for this repository. Turn them on in Robodev (Settings, Repository), or pick the environment to copy and Studio will create the preview.".into(),
                    });
                }
            }
            None => progress(&format!("Waiting for the pull request's workflow to create {name}")),
        }
        if started.elapsed() >= opts.wait {
            return Ok(PreviewReport {
                pull_request: opts.pull_request,
                name,
                state: "timed_out".into(),
                url: None,
                environment: None,
                migrations: None,
                migration_failure: None,
                message: "The preview is not ready yet. The pull request's workflow is still running; check again in a minute.".into(),
            });
        }
        std::thread::sleep(opts.poll);
    }
}

fn finish_ready(api: &dyn RobodevApi, name: &str, pr: u64, e: &EnvironmentView, set: &MigrationSet, note: &str) -> Result<PreviewReport> {
    let state = api.migrations(&e.id).ok();
    let mut failure = None;
    let mut mig = None;
    let mut msg = format!("{note}Preview {name} is ready at {}.", e.url);
    if let Some(s) = &state {
        if s.enabled || !set.files.is_empty() {
            let st = migrations::status_against_remote(set, s);
            let pending = st.pending().len();
            if let Some(f) = &s.last_failure {
                failure = Some(match &f.file {
                    Some(file) => format!("The last deploy stopped on {file}: {}", f.message),
                    None => format!("The last deploy failed: {}", f.message),
                });
                msg.push_str(" Its migrations did not apply.");
            } else if pending == 0 && !set.files.is_empty() {
                msg.push_str(" All of this branch's migrations are applied there.");
            } else if pending > 0 {
                msg.push_str(&format!(" {pending} of this branch's migrations are not applied there yet; the pull request's deploy applies them."));
            }
            mig = Some(st);
        }
    }
    Ok(PreviewReport { pull_request: pr, name: name.into(), state: "ready".into(), url: Some(e.url.clone()), environment: Some(EnvRow::from(e)), migrations: mig, migration_failure: failure, message: msg })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_allows_reads_and_local_writes_only() {
        for a in [EnvAction::WriteRows, EnvAction::ApplyMigration, EnvAction::RunWriteSql, EnvAction::Deploy, EnvAction::SetSecret, EnvAction::DeleteEnvironment, EnvAction::RestartWorker] {
            assert!(guard(EnvClass::Local, "local", a).is_ok());
            for c in [EnvClass::Preview, EnvClass::Staging, EnvClass::Production] {
                let e = guard(c, "x", a).unwrap_err();
                assert!(matches!(e, BackendError::ReadOnly(_)), "{c:?} {a:?}");
            }
        }
        for c in [EnvClass::Preview, EnvClass::Staging, EnvClass::Production] {
            assert!(guard(c, "x", EnvAction::ReadRows).is_ok());
        }
        assert!(guard(EnvClass::Production, "production", EnvAction::Deploy).unwrap_err().message().contains("Production is read-only"));
    }

    #[test]
    fn classes() {
        let mut e = EnvironmentView { name: "production".into(), is_default: true, kind: "standard".into(), ..Default::default() };
        assert_eq!(e.class(), EnvClass::Production);
        e.is_default = false;
        assert_eq!(e.class(), EnvClass::Staging);
        e.kind = "preview".into();
        assert_eq!(e.class(), EnvClass::Preview);
        assert!(EnvRow::from(&e).read_only);
    }
}
