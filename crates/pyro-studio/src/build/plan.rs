//! `plan.json`: the change plan of a work item. Ordered changes (screen, component, API,
//! database, copy), database planning as structured data with a SQL preview, and quick screens
//! (a planned screen that does not exist yet, as a wireframe an agent can be asked to build).
//! The shapes follow the prototype's `ChangePlan` (`model/plan.ts`): a status, items with
//! optional `effects` (a path into the app spec and the value it should have).
//!
//! ```json
//! { "card": "PYRO-1", "status": "draft",
//!   "changes": [ { "id": "c1", "kind": "screen", "target": "/pricing", "description": "Annual toggle",
//!                  "status": "planned", "commits": [], "states": [], "criteria": [0] } ],
//!   "database": { "dialect": "postgres", "tables": [] }, "screens": [] }
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{work_dir, write_atomic};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Screen,
    Component,
    Api,
    Database,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStatus {
    Planned,
    InProgress,
    Built,
}

/// A change to the app spec: `path` into it, and what the value should be (prototype `Effect`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub path: Vec<String>,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanChange {
    pub id: String,
    pub kind: ChangeKind,
    /// A route (`/pricing`), a State (`state:pricing-annual`), a file or folder, a table.
    pub target: String,
    pub description: String,
    pub status: ChangeStatus,
    #[serde(default)]
    pub commits: Vec<String>,
    #[serde(default)]
    pub states: Vec<String>,
    /// Acceptance criteria (indexes into the brief) this change serves.
    #[serde(default)]
    pub criteria: Vec<u32>,
    #[serde(default)]
    pub effects: Vec<Effect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    Approved,
    ChangesRequested,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    #[default]
    Postgres,
    Mysql,
    Sqlite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Create,
    Alter,
    Drop,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub table: String,
    pub column: String,
    #[serde(default)]
    pub on_delete: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnPlan {
    pub name: String,
    /// `uuid`, `text`, `int`, `bigint`, `bool`, `timestamp`, `json`, `numeric(10,2)`, `varchar(80)`.
    pub ty: String,
    /// Create: the column is added; Alter: its type/null/default change; Drop.
    pub action: Action,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub primary_key: bool,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub references: Option<Reference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePlan {
    pub name: String,
    pub action: Action,
    pub columns: Vec<ColumnPlan>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabasePlan {
    pub dialect: Dialect,
    pub tables: Vec<TablePlan>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenComponent {
    /// A component of the project's palette (`Button`, `PricingCard`).
    pub component: String,
    #[serde(default)]
    pub props: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenSection {
    pub name: String,
    pub components: Vec<ScreenComponent>,
}

/// A planned screen: a State that does not exist yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuickScreen {
    pub id: String,
    pub route: String,
    pub title: String,
    pub sections: Vec<ScreenSection>,
    /// The State this screen becomes once built.
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangePlan {
    pub card: String,
    pub status: PlanStatus,
    pub changes: Vec<PlanChange>,
    #[serde(default)]
    pub database: DatabasePlan,
    #[serde(default)]
    pub screens: Vec<QuickScreen>,
    #[serde(default)]
    pub note: Option<String>,
}

impl ChangePlan {
    pub fn new(card: &str) -> ChangePlan {
        ChangePlan { card: card.into(), status: PlanStatus::Draft, changes: vec![], database: DatabasePlan::default(), screens: vec![], note: None }
    }

    pub fn add_change(&mut self, kind: ChangeKind, target: &str, description: &str) -> String {
        let id = format!("c{}", self.changes.iter().filter_map(|c| c.id.trim_start_matches('c').parse::<u32>().ok()).max().unwrap_or(0) + 1);
        self.changes.push(PlanChange { id: id.clone(), kind, target: target.into(), description: description.into(), status: ChangeStatus::Planned, commits: vec![], states: vec![], criteria: vec![], effects: vec![] });
        id
    }

    pub fn set_status(&mut self, id: &str, status: ChangeStatus) -> bool {
        self.changes.iter_mut().find(|c| c.id == id).map(|c| c.status = status).is_some()
    }

    /// Adds a quick screen and the plan change that builds it.
    pub fn add_quick_screen(&mut self, screen: QuickScreen) -> String {
        let id = self.add_change(ChangeKind::Screen, &screen.route, &format!("New screen: {}", screen.title));
        self.screens.retain(|s| s.id != screen.id);
        self.screens.push(screen);
        id
    }
}

pub fn plan_file(worktree: &Path, key: &str) -> std::path::PathBuf {
    work_dir(worktree, key).join("plan.json")
}

pub fn read_plan(worktree: &Path, key: &str) -> Option<ChangePlan> {
    std::fs::read_to_string(plan_file(worktree, key)).ok().and_then(|t| serde_json::from_str(&t).ok())
}

pub fn write_plan(worktree: &Path, plan: &ChangePlan) -> std::io::Result<()> {
    write_atomic(&plan_file(worktree, &plan.card), &(serde_json::to_string_pretty(plan).unwrap_or_default() + "\n"))
}

// ───────────────────────────── the app spec (prototype model/spec.ts) ─────────────────────────────

/// The value at `path` (object keys or array indexes).
pub fn get_at<'a>(root: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(root, |cur, k| match cur {
        Value::Object(m) => m.get(k),
        Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// Sets the value at `path`, creating objects on the way.
pub fn set_at(root: &mut Value, path: &[String], value: Value) {
    let Some((head, rest)) = path.split_first() else {
        *root = value;
        return;
    };
    if !root.is_object() && !root.is_array() {
        *root = Value::Object(Default::default());
    }
    match root {
        Value::Object(m) => set_at(m.entry(head.clone()).or_insert(Value::Null), rest, value),
        Value::Array(a) => {
            if let Ok(i) = head.parse::<usize>() {
                if i >= a.len() {
                    a.resize(i + 1, Value::Null);
                }
                set_at(&mut a[i], rest, value);
            }
        }
        _ => {}
    }
}

pub fn paths_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y)
}

/// The app as it will be once every effect of the plan is applied to `now`.
pub fn planned_spec(now: &Value, plan: &ChangePlan) -> Value {
    let mut out = now.clone();
    for e in plan.changes.iter().flat_map(|c| &c.effects) {
        set_at(&mut out, &e.path, e.value.clone());
    }
    out
}

// ───────────────────────────── database planning ─────────────────────────────

/// The project's SQL dialect: from the Prisma schema, Drizzle config or the database driver in
/// `package.json`; PostgreSQL when nothing says.
pub fn detect_dialect(root: &Path) -> Dialect {
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_default().to_lowercase();
    let prisma = read("prisma/schema.prisma");
    for (needle, d) in [("provider = \"mysql\"", Dialect::Mysql), ("provider = \"sqlite\"", Dialect::Sqlite), ("provider = \"postgresql\"", Dialect::Postgres)] {
        if prisma.contains(needle) {
            return d;
        }
    }
    let drizzle = ["drizzle.config.ts", "drizzle.config.js"].iter().map(|f| read(f)).collect::<String>();
    for (needle, d) in [("mysql", Dialect::Mysql), ("sqlite", Dialect::Sqlite), ("postgres", Dialect::Postgres)] {
        if drizzle.contains(needle) {
            return d;
        }
    }
    let pkg = read("package.json");
    if pkg.contains("\"mysql2\"") || pkg.contains("\"mysql\"") {
        Dialect::Mysql
    } else if pkg.contains("\"better-sqlite3\"") || pkg.contains("\"sqlite3\"") {
        Dialect::Sqlite
    } else {
        Dialect::Postgres
    }
}

fn q(d: Dialect, name: &str) -> String {
    match d {
        Dialect::Mysql => format!("`{name}`"),
        _ => format!("\"{name}\""),
    }
}

fn sql_type(d: Dialect, ty: &str) -> String {
    let t = ty.to_lowercase();
    let (base, args) = match t.split_once('(') {
        Some((b, a)) => (b.trim().to_string(), format!("({a}")),
        None => (t.clone(), String::new()),
    };
    let mapped = match (d, base.as_str()) {
        (Dialect::Postgres, "bool") => "boolean",
        (Dialect::Postgres, "timestamp") => "timestamptz",
        (Dialect::Postgres, "json") => "jsonb",
        (Dialect::Postgres, "int") => "integer",
        (Dialect::Mysql, "uuid") => "char(36)",
        (Dialect::Mysql, "bool") => "tinyint(1)",
        (Dialect::Mysql, "timestamp") => "datetime",
        (Dialect::Mysql, "int") => "int",
        (Dialect::Sqlite, "uuid" | "text" | "timestamp" | "json" | "varchar") => "text",
        (Dialect::Sqlite, "int" | "bigint" | "bool") => "integer",
        (Dialect::Sqlite, "numeric") => "numeric",
        _ => return format!("{base}{args}"),
    };
    if base == "varchar" || base == "numeric" { format!("{mapped}{args}") } else { mapped.to_string() }
}

fn column_def(d: Dialect, c: &ColumnPlan) -> String {
    let mut s = format!("{} {}", q(d, &c.name), sql_type(d, &c.ty));
    if c.primary_key {
        s.push_str(" PRIMARY KEY");
    } else if !c.nullable {
        s.push_str(" NOT NULL");
    }
    if c.unique && !c.primary_key {
        s.push_str(" UNIQUE");
    }
    if let Some(def) = &c.default {
        s.push_str(&format!(" DEFAULT {def}"));
    }
    if let Some(r) = &c.references {
        s.push_str(&format!(" REFERENCES {}({})", q(d, &r.table), q(d, &r.column)));
        if let Some(od) = &r.on_delete {
            s.push_str(&format!(" ON DELETE {}", od.to_uppercase()));
        }
    }
    s
}

/// The migration, as SQL text. Tables are created in an order that satisfies the references.
pub fn sql_preview(plan: &DatabasePlan) -> String {
    let d = plan.dialect;
    let mut out = String::new();
    let creating: Vec<&TablePlan> = plan.tables.iter().filter(|t| t.action == Action::Create).collect();
    let mut ordered: Vec<&TablePlan> = vec![];
    let mut left = creating.clone();
    while !left.is_empty() {
        let before = left.len();
        let mut i = 0;
        while i < left.len() {
            let t = left[i];
            let ready = t.columns.iter().filter_map(|c| c.references.as_ref()).all(|r| r.table == t.name || ordered.iter().any(|o| o.name == r.table) || !creating.iter().any(|c| c.name == r.table));
            if ready {
                ordered.push(left.remove(i));
            } else {
                i += 1;
            }
        }
        if left.len() == before {
            ordered.append(&mut left);
        }
    }
    for t in ordered {
        out.push_str(&format!("CREATE TABLE {} (\n", q(d, &t.name)));
        let defs: Vec<String> = t.columns.iter().filter(|c| c.action != Action::Drop).map(|c| format!("  {}", column_def(d, c))).collect();
        out.push_str(&defs.join(",\n"));
        out.push_str("\n);\n\n");
    }
    for t in plan.tables.iter().filter(|t| t.action == Action::Alter) {
        for c in &t.columns {
            let tbl = q(d, &t.name);
            match c.action {
                Action::Create => out.push_str(&format!("ALTER TABLE {tbl} ADD COLUMN {};\n", column_def(d, c))),
                Action::Drop => out.push_str(&format!("ALTER TABLE {tbl} DROP COLUMN {};\n", q(d, &c.name))),
                Action::Alter => match d {
                    Dialect::Postgres => {
                        out.push_str(&format!("ALTER TABLE {tbl} ALTER COLUMN {} TYPE {};\n", q(d, &c.name), sql_type(d, &c.ty)));
                        out.push_str(&format!("ALTER TABLE {tbl} ALTER COLUMN {} {} NOT NULL;\n", q(d, &c.name), if c.nullable { "DROP" } else { "SET" }));
                    }
                    Dialect::Mysql => out.push_str(&format!("ALTER TABLE {tbl} MODIFY COLUMN {};\n", column_def(d, c))),
                    Dialect::Sqlite => out.push_str(&format!("-- SQLite cannot alter column {} in place: recreate {} and copy the rows.\n", c.name, t.name)),
                },
            }
        }
    }
    for t in plan.tables.iter().filter(|t| t.action == Action::Drop) {
        out.push_str(&format!("DROP TABLE {};\n", q(d, &t.name)));
    }
    out.trim_end().to_string() + "\n"
}

/// What to tell an agent to build a quick screen.
pub fn screen_prompt(card: &str, s: &QuickScreen) -> String {
    let mut p = format!("Build the screen \"{}\" at route {} for {card}.\nIt does not exist yet. Sections, top to bottom:\n", s.title, s.route);
    for sec in &s.sections {
        let comps: Vec<String> = sec.components.iter().map(|c| if c.props.is_null() { c.component.clone() } else { format!("{} {}", c.component, c.props) }).collect();
        p.push_str(&format!("- {}: {}\n", sec.name, comps.join(", ")));
    }
    p.push_str("Use the project's own components where they exist. Save a State for the screen when it works.\n");
    p
}
