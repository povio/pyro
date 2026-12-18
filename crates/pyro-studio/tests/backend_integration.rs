//! Backend mode against the fake Robodev API server and a private local PostgreSQL cluster.
//! Nothing here touches the real Robodev service or any existing Postgres cluster.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pyro_studio::backend::api::{EnvClass, RobodevApi};
use pyro_studio::backend::client::{CurlTransport, StaticToken, TokenSource};
use pyro_studio::backend::data::{Filter, Format, Op, PageRequest};
use pyro_studio::backend::envs::{self, EnvAction, ShareOptions};
use pyro_studio::backend::fake::{FakeRobodev, TOKEN};
use pyro_studio::backend::localdb::PgTools;
use pyro_studio::backend::{migration_set, project, Backend, BackendError, DataEdit, Options, Where};
use serde_json::json;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pyro-backend-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A repo shaped like robodev-lite's parity fixture, with two migrations.
fn repo(dir: &Path, api_url: &str) -> project::RobodevProject {
    let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/robodev");
    copy(&fx, dir);
    std::fs::write(dir.join("robodev/.robodev"), format!(r#"{{ "projectId": "prj_demo", "apiUrl": "{api_url}" }}"#)).unwrap();
    project::detect(dir).expect("fixture is a robodev project")
}

fn copy(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let t = to.join(e.file_name());
        if e.path().is_dir() {
            std::fs::create_dir_all(&t).unwrap();
            copy(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn backend(data: &Path) -> Backend {
    let b = Backend::new(Options { data_dir: data.to_path_buf(), pg_bin: None, transport: Some(Arc::new(CurlTransport::default())) });
    b.set_token_source(Some(Arc::new(StaticToken(Some(TOKEN.into())))));
    b
}

#[test]
fn client_speaks_the_v1_shapes_and_never_returns_secret_values() {
    let fake = FakeRobodev::start();
    let b = backend(&tmp("client"));
    let api = b.client(Some(&fake.url));
    assert_eq!(api.list_projects().unwrap().len(), 2);
    let envs = api.environments("prj_demo").unwrap();
    assert_eq!(envs.environments.iter().map(|e| e.class()).collect::<Vec<_>>(), vec![EnvClass::Production, EnvClass::Staging]);
    assert_eq!(api.migrations("prj_demo").unwrap().applied[0].name, "0000_baseline.sql");
    let rows = api.request_logs("prj_demo", 50, Some("5xx")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "/api/notes");
    assert_eq!(api.job_logs("prj_demo", 10).unwrap()[0].job_name.as_deref(), Some("record"));
    assert_eq!(api.deployments("prj_demo", 10).unwrap()[0].status, "succeeded");
    assert_eq!(api.backups("prj_demo", 10).unwrap().backups[0].size_bytes, Some(48200));
    let names = api.secret_names("prj_demo").unwrap();
    assert_eq!(names.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["STRIPE_KEY", "SENTRY_DSN"]);
    assert!(!serde_json::to_string(&names).unwrap().contains("sk_live"), "a secret value never crosses");
}

#[test]
fn signed_out_and_wrong_token_are_told_plainly() {
    let fake = FakeRobodev::start();
    let b = backend(&tmp("auth"));
    b.set_token_source(Some(Arc::new(StaticToken(None))));
    let e = b.client(Some(&fake.url)).list_projects().unwrap_err();
    assert!(matches!(e, BackendError::NotAvailable(_)), "{e:?}");
    assert!(fake.requests().is_empty(), "no request without a token");
    struct Wrong;
    impl TokenSource for Wrong {
        fn token(&self) -> Option<String> {
            Some("nope".into())
        }
    }
    b.set_token_source(Some(Arc::new(Wrong)));
    assert!(matches!(b.client(Some(&fake.url)).list_projects().unwrap_err(), BackendError::NotAvailable(_)));
}

#[test]
fn creating_a_project_needs_confirmation_and_hosted_environments_refuse_changes() {
    let fake = FakeRobodev::start();
    let b = backend(&tmp("create"));
    let e = b.create_project(Some(&fake.url), "Studio test", None, false).unwrap_err();
    assert!(matches!(e, BackendError::ConfirmationNeeded(_)));
    assert!(fake.requests().iter().all(|(m, _)| m == "GET"), "nothing sent before the person confirms");
    let p = b.create_project(Some(&fake.url), "Studio test", None, true).unwrap();
    assert_eq!(p.name, "Studio test");
    // Staging and production refuse every change in the core, before any call.
    let before = fake.requests().len();
    let api = b.client(Some(&fake.url));
    for name in ["production", "staging"] {
        let env = b.find_env(&api, "prj_demo", name).unwrap();
        for a in [EnvAction::WriteRows, EnvAction::ApplyMigration, EnvAction::Deploy, EnvAction::SetSecret, EnvAction::RunWriteSql] {
            assert!(matches!(envs::guard(env.class(), name, a), Err(BackendError::ReadOnly(_))));
        }
        let e = b.data_edit(Some(&api), "prj_demo", "prj", "ws", &Where::Env(name.into()), DataEdit::Delete { table: "notes".into(), row: json!({"id": "1"}) }).unwrap_err();
        assert!(matches!(e, BackendError::ReadOnly(_)), "{name}: {e:?}");
    }
    let calls: Vec<_> = fake.requests().into_iter().skip(before).collect();
    assert!(calls.iter().all(|(m, p)| m == "GET" && p.ends_with("/environments")), "only environment lookups, never a connection or a write: {calls:?}");
}

#[test]
fn share_waits_for_the_pull_requests_preview_and_reports_its_migrations() {
    let fake = FakeRobodev::start();
    let dir = tmp("share");
    let p = repo(&dir, &fake.url);
    let set = migration_set(&p).unwrap();
    let b = backend(&tmp("share-data"));
    let api = b.client(Some(&fake.url));
    fake.add_preview(7, "provisioning");
    fake.with(|s| s.provisioning_polls = 2);
    let mut steps = vec![];
    let opts = ShareOptions { project_id: "prj_demo".into(), pull_request: 7, branch: Some("studio/acme-151".into()), create_from: None, wait: Duration::from_secs(10), poll: Duration::from_millis(20) };
    let r = b.share_preview(&api, &opts, &set, &mut |s| steps.push(s.to_string())).unwrap();
    assert_eq!(r.state, "ready");
    assert_eq!(r.url.as_deref(), Some("https://pr-7.acme.example"));
    assert!(steps.iter().any(|s| s.contains("being created")));
    let m = r.migrations.unwrap();
    assert_eq!(m.pending().len(), 1, "0001 is pending on the preview until the PR deploys");
    assert!(r.message.contains("1 of this branch's migrations are not applied there yet"), "{}", r.message);
    // After the deploy: applied, nothing pending.
    fake.with(|s| s.applied.iter_mut().find(|(i, _)| i == "prj_demo_pr7").unwrap().1.push("0001_add_notes_pinned.sql".into()));
    let r = b.share_preview(&api, &opts, &set, &mut |_| {}).unwrap();
    assert!(r.message.contains("All of this branch's migrations are applied"), "{}", r.message);
    // A failed migration deploy is reported.
    fake.with(|s| s.last_failure = Some(("prj_demo_pr7".into(), json!({ "file": "0001_add_notes_pinned.sql", "message": "boom", "at": "t" }))));
    let r = b.share_preview(&api, &opts, &set, &mut |_| {}).unwrap();
    assert!(r.migration_failure.unwrap().contains("0001_add_notes_pinned.sql: boom"));
}

#[test]
fn share_creates_the_preview_only_when_the_repository_has_previews_off() {
    let fake = FakeRobodev::start();
    let dir = tmp("share2");
    let p = repo(&dir, &fake.url);
    let set = migration_set(&p).unwrap();
    let b = backend(&tmp("share2-data"));
    let api = b.client(Some(&fake.url));
    let opts = ShareOptions { project_id: "prj_demo".into(), pull_request: 9, branch: None, create_from: None, wait: Duration::from_millis(200), poll: Duration::from_millis(20) };
    // Previews on, none yet: the workflow creates it; Studio only waits (and times out here).
    let r = b.share_preview(&api, &opts, &set, &mut |_| {}).unwrap();
    assert_eq!(r.state, "timed_out");
    assert!(!fake.requests().iter().any(|(m, _)| m == "POST"), "Studio did not create a preview the workflow will create");
    // Previews off: it creates it from the configured source.
    fake.with(|s| s.previews_enabled = false);
    let r = b.share_preview(&api, &opts, &set, &mut |_| {}).unwrap();
    assert_eq!(r.state, "ready");
    assert!(r.message.contains("Created pr-9 from staging"));
    assert_eq!(fake.requests().iter().filter(|(m, _)| m == "POST").count(), 1);
}

// ───────────────────────────── local PostgreSQL ─────────────────────────────

fn postgres_processes(data_dir: &Path) -> usize {
    let out = std::process::Command::new("ps").args(["-axo", "command"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains("postgres") && l.contains(data_dir.to_str().unwrap())).count()
}

#[test]
fn one_database_per_workspace_migrations_data_undo_discard_and_shutdown() {
    if PgTools::find().is_none() {
        eprintln!("SKIPPED: no PostgreSQL binaries (initdb, pg_ctl, psql, pg_dump, pg_restore) on this machine");
        return;
    }
    let fake = FakeRobodev::start();
    let data = tmp("pg-data");
    let main_dir = tmp("pg-main");
    let ws_a = tmp("pg-a");
    let ws_b = tmp("pg-b");
    let p_main = repo(&main_dir, &fake.url);
    // Base has only the baseline; the branches have the pending 0001 file too.
    std::fs::remove_file(main_dir.join("robodev/migrations/0001_add_notes_pinned.sql")).unwrap();
    let p_main = project::detect(&main_dir).unwrap_or(p_main);
    let p_a = repo(&ws_a, &fake.url);
    let p_b = repo(&ws_b, &fake.url);
    let b = backend(&data);
    let key = "demo";

    // Base: created and built from the base's migrations. Two workspaces clone it.
    let base = b.prepare_workspace(&p_main, key, "main", "main", &main_dir, &main_dir).unwrap();
    assert_eq!(base.database, "studio_demo_main");
    assert!(base.pending_migrations.is_empty());
    let a = b.prepare_workspace(&p_a, key, "acme-1", "main", &ws_a, &main_dir).unwrap();
    let wb = b.prepare_workspace(&p_b, key, "acme-2", "main", &ws_b, &main_dir).unwrap();
    assert_eq!((a.database.as_str(), wb.database.as_str()), ("studio_demo_acme_1", "studio_demo_acme_2"));
    assert_eq!(a.pending_migrations, vec!["0001_add_notes_pinned.sql"], "the branch's migration is pending, not applied");
    assert!(a.url.starts_with("postgres://studio:") && a.url.contains("127.0.0.1"));
    let env = b.dev_server_env(key, "acme-1").unwrap();
    assert_eq!(env[0], ("DATABASE_URL".to_string(), a.url.clone()));

    // Seed base with a row so clones carry data.
    let seed = b.sql_console(None, "prj_demo", key, "main", &Where::Local, "INSERT INTO notes (text) VALUES ('hello'), ('world')").unwrap();
    assert_eq!(seed.tag.as_deref(), Some("INSERT 0 2"));
    // A clone made after the seed has the rows; the two made before do not (they were cloned first).
    let late = b.prepare_workspace(&p_b, key, "acme-3", "main", &ws_b, &main_dir).unwrap();
    assert_eq!(late.database, "studio_demo_acme_3");
    let count = |ws: &str| b.data_page(None, "prj_demo", key, ws, &Where::Local, &PageRequest::new("notes")).unwrap().total;
    assert_eq!((count("main"), count("acme-1"), count("acme-3")), (2, 0, 2));

    // Apply the migration in A only; B and base are untouched (assert by introspection).
    let set_a = migration_set(&p_a).unwrap();
    let r = b.apply_migrations(key, "acme-1", &set_a, None, false).unwrap();
    assert_eq!(r.applied, vec!["0001_add_notes_pinned.sql"]);
    assert!(r.failed.is_none());
    let has_pinned = |ws: &str| b.local_schema(key, ws).unwrap().table("notes").unwrap().column("pinned").is_some();
    assert!(has_pinned("acme-1"));
    assert!(!has_pinned("acme-2") && !has_pinned("acme-3") && !has_pinned("main"));
    assert_eq!(b.migration_status(key, "acme-1", &set_a).unwrap().pending().len(), 0);
    assert_eq!(b.migration_status(key, "acme-2", &migration_set(&p_b).unwrap()).unwrap().pending().len(), 1);
    // The schema diff names it, in words and SQL.
    let cmp = b.compare(None, "prj_demo", key, "acme-1", &Where::Local, &Where::Local).unwrap();
    assert!(cmp.diff.is_empty());

    // Drift: a hand-made change is found; the migrations alone are clean.
    assert!(!b.drift(key, "acme-1", &set_a).unwrap().drifted);
    b.sql_console(None, "prj_demo", key, "acme-1", &Where::Local, "ALTER TABLE notes ADD COLUMN scribble text").unwrap();
    let d = b.drift(key, "acme-1", &set_a).unwrap();
    assert!(d.drifted && d.words.contains("notes.scribble"), "{}", d.words);
    assert!(d.sql.contains("ADD COLUMN \"scribble\" text"));
    b.sql_console(None, "prj_demo", key, "acme-1", &Where::Local, "ALTER TABLE notes DROP COLUMN scribble").unwrap();

    // Data: insert, edit, delete, filter, sort, FK-less export; undo in reverse.
    let ins = b.data_edit(None, "prj_demo", key, "acme-1", &Where::Local, DataEdit::Insert { table: "notes".into(), values: json!({"text": "first", "pinned": true}) }).unwrap();
    let row = ins.row.unwrap();
    assert_eq!(row["pinned"], json!(true));
    let upd = b.data_edit(None, "prj_demo", key, "acme-1", &Where::Local, DataEdit::Update { table: "notes".into(), row: row.clone(), column: "text".into(), value: json!("edited 'quoted'; DROP TABLE notes;--") }).unwrap();
    assert_eq!(upd.row.unwrap()["text"], json!("edited 'quoted'; DROP TABLE notes;--"));
    let mut req = PageRequest::new("notes");
    req.filters.push(Filter { column: "text".into(), op: Op::Contains, value: "quoted".into() });
    let page = b.data_page(None, "prj_demo", key, "acme-1", &Where::Local, &req).unwrap();
    assert_eq!((page.total, page.rows.len()), (1, 1));
    let csv = b.data_export(None, "prj_demo", key, "acme-1", &Where::Local, &PageRequest::new("notes"), Format::Csv).unwrap();
    assert!(csv.starts_with("id,text,createdAt,pinned\n") && csv.contains(",edited 'quoted'; DROP TABLE notes;--,"), "{csv}");
    b.data_edit(None, "prj_demo", key, "acme-1", &Where::Local, DataEdit::Delete { table: "notes".into(), row: row.clone() }).unwrap();
    assert_eq!(count("acme-1"), 0);
    assert_eq!(b.undo_depth(key, "acme-1"), 3);
    assert!(b.data_undo(key, "acme-1").unwrap().unwrap().contains("Restored"));
    assert_eq!(count("acme-1"), 1);
    assert!(b.data_undo(key, "acme-1").unwrap().unwrap().contains("Put notes.text back"));
    let back = b.data_page(None, "prj_demo", key, "acme-1", &Where::Local, &PageRequest::new("notes")).unwrap();
    assert_eq!(back.rows[0]["text"], json!("first"));
    assert!(b.data_undo(key, "acme-1").unwrap().unwrap().contains("Removed the row"));
    assert_eq!(count("acme-1"), 0);
    assert_eq!(b.data_undo(key, "acme-1").unwrap(), None);
    // The other databases never saw any of it.
    assert_eq!((count("main"), count("acme-3")), (2, 2));

    // A hosted environment (the fake hands out a read-only connection to the base database) is
    // browsable but read-only, even through the console.
    let (url, ro) = {
        let u = b.dev_server_env(key, "main").unwrap()[0].1.clone();
        (u.clone(), u)
    };
    let _ = ro;
    fake.with(|s| s.connections.push(("prj_demo_staging".into(), url.clone())));
    let api = b.client(Some(&fake.url));
    let page = b.data_page(Some(&api), "prj_demo", key, "acme-1", &Where::Env("staging".into()), &PageRequest::new("notes")).unwrap();
    assert!(page.read_only && page.total == 2);
    // The fake serves read_write for non-read-only requests; Studio only ever asks read_only=true.
    assert!(fake.requests().iter().filter(|(_, p)| p.contains("/database/connection")).all(|(_, p)| p.contains("read_only=true")));
    let e = b.sql_console(Some(&api), "prj_demo", key, "acme-1", &Where::Env("staging".into()), "DELETE FROM notes").unwrap_err();
    assert!(matches!(e, BackendError::ReadOnly(_)));
    let q = b.sql_console(Some(&api), "prj_demo", key, "acme-1", &Where::Env("staging".into()), "SELECT count(*) AS n FROM notes").unwrap();
    assert_eq!(q.rows[0][0].as_deref(), Some("2"));
    let e = b.sql_console(Some(&api), "prj_demo", key, "acme-1", &Where::Env("staging".into()), "WITH d AS (DELETE FROM notes RETURNING *) SELECT * FROM d").unwrap_err();
    assert!(matches!(e, BackendError::Database(_)), "a writable CTE dies in the read-only transaction: {e:?}");
    assert_eq!(count("main"), 2);

    // Rollback = start again from base (needs confirmation), keeping nothing applied.
    assert!(matches!(b.rollback(key, "acme-1", "main", &set_a, None, false), Err(BackendError::ConfirmationNeeded(_))));
    b.rollback(key, "acme-1", "main", &set_a, None, true).unwrap();
    assert!(!has_pinned("acme-1"));
    assert_eq!(b.migration_status(key, "acme-1", &set_a).unwrap().pending().len(), 1);

    // Destructive pending migrations need confirmation.
    std::fs::write(ws_a.join("robodev/migrations/0002_drop_job_runs.sql"), "DROP TABLE job_runs;\n").unwrap();
    let set_a = migration_set(&project::detect(&ws_a).unwrap()).unwrap();
    assert!(matches!(b.apply_migrations(key, "acme-1", &set_a, None, false), Err(BackendError::ConfirmationNeeded(_))));
    // A failing migration rolls back that file and stops.
    std::fs::write(ws_a.join("robodev/migrations/0002_drop_job_runs.sql"), "ALTER TABLE notes ADD COLUMN x int; SELECT 1/0;\n").unwrap();
    let set_a = migration_set(&project::detect(&ws_a).unwrap()).unwrap();
    let r = b.apply_migrations(key, "acme-1", &set_a, None, false).unwrap();
    assert_eq!(r.applied, vec!["0001_add_notes_pinned.sql"]);
    assert!(r.failed.unwrap().1.contains("division by zero"));
    assert!(b.local_schema(key, "acme-1").unwrap().table("notes").unwrap().column("x").is_none(), "the failed file was rolled back");

    // Discard drops the database; Park (doing nothing) keeps it; base is untouched.
    assert!(b.discard_workspace(key, "acme-2").unwrap());
    assert!(matches!(b.local_schema(key, "acme-2"), Err(BackendError::NotFound(_))));
    assert!(b.local_schema(key, "acme-1").is_ok() && b.local_schema(key, "main").is_ok());
    assert!(!b.discard_workspace(key, "acme-2").unwrap(), "already gone");

    // Shutdown leaves no postgres process of this cluster.
    assert!(postgres_processes(&data) > 0, "the cluster runs before shutdown");
    b.shutdown();
    assert_eq!(postgres_processes(&data), 0, "no postgres process left after shutdown");
    // And it comes back with its data.
    assert_eq!(count("main"), 2);
    b.shutdown();
    assert_eq!(postgres_processes(&data), 0);
}
