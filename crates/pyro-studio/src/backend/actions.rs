//! Backend's operations as named actions on the assistant's bus (`backend.*`): agents and the app
//! call the same code. Reads are plain; anything that changes a database, loses data or touches
//! the account is `needs_confirmation`, so an agent's call parks until the person approves it.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use super::data::PageRequest;
use super::{migration_set, project, Backend, BackendError, DataEdit, Where};
use crate::assistant::actions::{ActionBus, ActionError, ActionHandler, ActionInfo, Ctx};
use crate::workspace::{Manager, WorkspaceKind};

struct BackendActions {
    backend: Arc<Backend>,
    manager: Arc<Manager>,
}

fn failed(e: BackendError) -> ActionError {
    ActionError::Failed { code: e.code().into(), message: e.message() }
}

fn invalid(m: impl Into<String>) -> ActionError {
    ActionError::Invalid { message: m.into() }
}

impl BackendActions {
    fn text(&self, p: &Value, ctx: &Ctx, key: &str) -> Option<String> {
        let _ = ctx;
        p.get(key).and_then(|v| v.as_str()).map(str::to_string).filter(|s| !s.is_empty())
    }

    /// Project id, workspace id, repo root, workspace folder, base id and folder.
    fn target(&self, p: &Value, ctx: &Ctx) -> Result<Target, ActionError> {
        let pid = self.text(p, ctx, "project").or_else(|| ctx.defaults.as_ref().map(|d| d.0.clone())).ok_or_else(|| invalid("Missing \"project\"."))?;
        let wid = self.text(p, ctx, "workspace").or_else(|| ctx.defaults.as_ref().map(|d| d.1.clone())).ok_or_else(|| invalid("Missing \"workspace\"."))?;
        let ws = |e: crate::workspace::WorkspaceError| ActionError::Failed { code: "Workspace".into(), message: e.to_string() };
        let project = self.manager.project(pid.clone()).map_err(ws)?;
        let list = self.manager.list_workspaces(pid.clone()).map_err(ws)?;
        let w = list.iter().find(|w| w.id == wid).ok_or_else(|| invalid(format!("No workspace {wid}.")))?;
        let base = list.iter().find(|w| w.kind == WorkspaceKind::Base);
        let dir = w.path.clone().unwrap_or_else(|| project.path.clone());
        Ok(Target {
            root: PathBuf::from(&project.path),
            dir: PathBuf::from(&dir),
            base_id: base.map(|b| b.id.clone()).unwrap_or_else(|| wid.clone()),
            pid,
            wid,
        })
    }

    fn where_of(p: &Value) -> Where {
        match p.get("at").and_then(|v| v.as_str()) {
            None | Some("") | Some("local") => Where::Local,
            Some(n) => Where::Env(n.to_string()),
        }
    }
}

struct Target {
    pid: String,
    wid: String,
    root: PathBuf,
    dir: PathBuf,
    base_id: String,
}

impl Target {
    fn set(&self) -> Result<super::migrations::MigrationSet, ActionError> {
        let p = project::detect(&self.dir).ok_or_else(|| failed(BackendError::NotAvailable("This workspace is not a Robodev project.".into())))?;
        migration_set(&p).ok_or_else(|| failed(BackendError::NotAvailable("This project has not turned on migrations.".into())))
    }
    fn project(&self) -> Result<project::RobodevProject, ActionError> {
        project::detect(&self.root).ok_or_else(|| failed(BackendError::NotAvailable("This folder is not a Robodev project.".into())))
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, ActionError> {
    serde_json::to_value(v).map_err(|e| ActionError::Failed { code: "Io".into(), message: e.to_string() })
}

/// One statement that cannot change anything (SELECT, SHOW, EXPLAIN without ANALYZE; no CTE writes).
fn is_read_only_sql(sql: &str) -> bool {
    let s = sql.trim().trim_end_matches(';').trim().to_lowercase();
    if s.contains(';') {
        return false;
    }
    let first = s.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
    matches!(first, "select" | "show" | "values") || (first == "explain" && !s.contains("analyze"))
}

impl ActionHandler for BackendActions {
    fn perform(&self, name: &str, p: &Value, ctx: &Ctx) -> Result<Value, ActionError> {
        let confirm = ctx.approved || p.get("confirm").and_then(|v| v.as_bool()).unwrap_or(false);
        let t = self.target(p, ctx);
        match name {
            "backend.schema" => {
                let t = t?;
                to_json(&self.backend.local_schema(&t.pid, &t.wid).map_err(failed)?)
            }
            "backend.migration_status" => {
                let t = t?;
                to_json(&self.backend.migration_status(&t.pid, &t.wid, &t.set()?).map_err(failed)?)
            }
            "backend.query" => {
                let t = t?;
                let sql = self.text(p, ctx, "sql").ok_or_else(|| invalid("Missing \"sql\"."))?;
                let at = Self::where_of(p);
                if !is_read_only_sql(&sql) {
                    return Err(failed(BackendError::ReadOnly("backend.query is read-only: it runs one SELECT, SHOW or EXPLAIN. Use backend.edit_data to change rows.".into())));
                }
                let proj = t.project()?;
                let api = self.backend.project_client(&proj);
                let c = self.backend.sql_console(Some(&api), &proj.project_id, &t.pid, &t.wid, &at, &sql).map_err(failed)?;
                Ok(json!({ "columns": c.columns, "rows": c.rows, "tag": c.tag }))
            }
            "backend.apply_migrations" => {
                let t = t?;
                let through = self.text(p, ctx, "through");
                to_json(&self.backend.apply_migrations(&t.pid, &t.wid, &t.set()?, through.as_deref(), confirm).map_err(failed)?)
            }
            "backend.rollback" => {
                let t = t?;
                let keep = self.text(p, ctx, "keep_through");
                to_json(&self.backend.rollback(&t.pid, &t.wid, &t.base_id, &t.set()?, keep.as_deref(), confirm).map_err(failed)?)
            }
            "backend.edit_data" => {
                let t = t?;
                let proj = t.project()?;
                let api = self.backend.project_client(&proj);
                let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
                let edit = match p["op"].as_str().unwrap_or("") {
                    "update" => DataEdit::Update { table: s("table"), row: p["row"].clone(), column: s("column"), value: p["value"].clone() },
                    "insert" => DataEdit::Insert { table: s("table"), values: p["values"].clone() },
                    "delete" => DataEdit::Delete { table: s("table"), row: p["row"].clone() },
                    other => return Err(invalid(format!("\"{other}\" is not an edit (update, insert, delete)."))),
                };
                to_json(&self.backend.data_edit(Some(&api), &proj.project_id, &t.pid, &t.wid, &Self::where_of(p), edit).map_err(failed)?)
            }
            "backend.data_page" => {
                let t = t?;
                let proj = t.project()?;
                let api = self.backend.project_client(&proj);
                let mut req = PageRequest::new(&self.text(p, ctx, "table").ok_or_else(|| invalid("Missing \"table\"."))?);
                if let Some(l) = p["limit"].as_u64() {
                    req.limit = l.min(500) as u32;
                }
                to_json(&self.backend.data_page(Some(&api), &proj.project_id, &t.pid, &t.wid, &Self::where_of(p), &req).map_err(failed)?)
            }
            "backend.restore_backup" => {
                let t = t?;
                if !confirm {
                    return Err(failed(BackendError::ConfirmationNeeded("Restore this backup into a new Robodev project? Your existing project is not changed.".into())));
                }
                let proj = t.project()?;
                let id = self.text(p, ctx, "backup").ok_or_else(|| invalid("Missing \"backup\"."))?;
                let into = self.text(p, ctx, "into").ok_or_else(|| invalid("Missing \"into\"."))?;
                let api = self.backend.project_client(&proj);
                use super::api::RobodevApi;
                to_json(&api.restore_backup(&proj.project_id, &id, &into).map_err(failed)?)
            }
            "backend.create_project" => {
                let name = self.text(p, ctx, "name").ok_or_else(|| invalid("Missing \"name\"."))?;
                let url = self.text(p, ctx, "api_url");
                to_json(&self.backend.create_project(url.as_deref(), &name, self.text(p, ctx, "organization").as_deref(), confirm).map_err(failed)?)
            }
            other => Err(ActionError::Unknown { message: format!("No backend action {other}.") }),
        }
    }
}

/// Registers `backend.*` on the bus.
pub fn register(bus: &ActionBus, backend: Arc<Backend>, manager: Arc<Manager>) {
    let h: Arc<dyn ActionHandler> = Arc::new(BackendActions { backend, manager });
    let props = |extra: &[(&str, &str, &str)]| {
        let mut m = serde_json::Map::new();
        m.insert("project".into(), json!({"type": "string", "description": "The project id. Defaults to this thread's project."}));
        m.insert("workspace".into(), json!({"type": "string", "description": "The workspace id. Defaults to this thread's workspace."}));
        for (k, ty, d) in extra {
            let mut o = serde_json::Map::new();
            if *ty != "json" {
                o.insert("type".into(), json!(ty));
            }
            o.insert("description".into(), json!(d));
            m.insert((*k).into(), Value::Object(o));
        }
        json!({"type": "object", "properties": m, "required": []})
    };
    let mut d = |name: &str, desc: &str, extra: &[(&str, &str, &str)], destructive: bool, confirm: bool, read_only: bool| {
        let schema = props(extra);
        bus.register(ActionInfo { name: name.into(), description: desc.into(), params_schema_json: schema.to_string(), destructive, needs_confirmation: confirm, read_only, host: false }, schema, h.clone());
    };
    let at = ("at", "string", "local (default) or an environment name such as staging.");
    d("backend.schema", "The tables, columns, keys and relations of this workspace's local database.", &[], false, false, true);
    d("backend.migration_status", "Which of the branch's migration files are applied or pending in this workspace's database.", &[], false, false, true);
    d("backend.query", "Run one read-only SELECT, SHOW or EXPLAIN against the local database or a hosted environment (read-only).", &[("sql", "string", "The statement."), at], false, false, true);
    d("backend.data_page", "Rows of one table, paged.", &[("table", "string", "Table name."), ("limit", "integer", "Rows (max 500)."), at], false, false, true);
    d("backend.apply_migrations", "Apply this branch's pending migrations to this workspace's local database only (not to any other workspace or environment).", &[("through", "string", "Apply up to and including this file; all when omitted."), ("confirm", "boolean", "Allow migrations that lose data.")], false, true, false);
    d("backend.rollback", "Rebuild this workspace's local database from base and re-apply the branch's migrations up to a file. Rows added in this workspace are lost.", &[("keep_through", "string", "Re-apply up to this file; none when omitted."), ("confirm", "boolean", "Required.")], true, true, false);
    d("backend.edit_data", "Insert, update or delete a row in this workspace's local database (hosted environments refuse).", &[("op", "string", "update, insert or delete."), ("table", "string", "Table."), ("row", "json", "The row's primary key as an object (update, delete)."), ("column", "string", "Column (update)."), ("value", "json", "New value (update)."), ("values", "json", "Column values (insert)."), at], true, true, false);
    d("backend.restore_backup", "Restore a Robodev backup into a NEW project; the existing one is not changed.", &[("backup", "string", "Backup id."), ("into", "string", "Name of the new project."), ("confirm", "boolean", "Required.")], true, true, false);
    d("backend.create_project", "Create a Robodev project in the signed-in account.", &[("name", "string", "Project name."), ("api_url", "string", "Robodev API URL (default: the service)."), ("organization", "string", "Organization id."), ("confirm", "boolean", "Required.")], false, true, false);
}
