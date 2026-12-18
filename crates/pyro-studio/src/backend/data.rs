//! The data browser: paged rows with sort and filter, counts, foreign-key navigation, cell
//! edit / insert / delete with undo (local database only), CSV/JSON export, and the SQL console.
//!
//! Rules (design-tool.md section 4 "Safety"): writes only to **local** databases; previews and
//! hosted environments are read-only (reads use the read-only credentials the API hands out, and
//! the session is `default_transaction_read_only`); staging and production rows are shown the same
//! way the plan says ("read-only on an environment"), with columns that look like secrets
//! (`password`, `token`, `secret`, `key`, `hash`) masked. Every identifier comes from the
//! introspected schema, never from the caller's text; every value travels as a psql variable
//! (`:'name'`, escaped by libpq) cast through `jsonb_populate_record`, so it is typed by the
//! column. One change is one statement, so one transaction.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::api::EnvClass;
use super::localdb::{quote_ident, Conn, Console, Psql};
use super::schema::{self, Schema, Table};
use super::{BackendError, Result};

pub const MAX_PAGE: u32 = 500;
pub const UNDO_DEPTH: usize = 20;
pub const EXPORT_ROW_CAP: u32 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Gt,
    Contains,
    IsNull,
    NotNull,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filter {
    pub column: String,
    pub op: Op,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    pub table: String,
    pub offset: u32,
    pub limit: u32,
    /// `(column, descending)`.
    pub sort: Option<(String, bool)>,
    pub filters: Vec<Filter>,
}

impl PageRequest {
    pub fn new(table: &str) -> PageRequest {
        PageRequest { table: table.into(), offset: 0, limit: 50, sort: None, filters: vec![] }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub primary_key: bool,
    pub nullable: bool,
    /// `(table, column)` this column points at, for navigation.
    pub references: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub table: String,
    pub columns: Vec<ColumnInfo>,
    /// One JSON object per row; columns in `columns` order.
    pub rows: Vec<Value>,
    /// Rows matching the filters.
    pub total: i64,
    pub offset: u32,
    pub limit: u32,
    pub read_only: bool,
}

fn looks_secret(column: &str) -> bool {
    let l = column.to_lowercase();
    ["password", "passwd", "secret", "token", "api_key", "apikey", "hash", "private_key"].iter().any(|w| l.contains(w))
}

fn column_infos(t: &Table) -> Vec<ColumnInfo> {
    t.columns
        .iter()
        .map(|c| ColumnInfo {
            name: c.name.clone(),
            data_type: c.data_type.clone(),
            primary_key: t.primary_key.contains(&c.name),
            nullable: c.nullable,
            references: t.foreign_keys.iter().find(|f| f.columns.len() == 1 && f.columns[0] == c.name).map(|f| (f.ref_table.clone(), f.ref_columns[0].clone())),
        })
        .collect()
}

fn table_of<'a>(schema: &'a Schema, name: &str) -> Result<&'a Table> {
    schema.table(name).ok_or_else(|| BackendError::NotFound(format!("There is no table called {name}.")))
}

/// WHERE clause and its parameters for a request.
fn where_clause(t: &Table, filters: &[Filter]) -> Result<(String, Vec<(String, String)>)> {
    let mut parts = vec![];
    let mut params = vec![];
    for (i, f) in filters.iter().enumerate() {
        let col = t.column(&f.column).ok_or_else(|| BackendError::Invalid(format!("{} has no column called {}.", t.name, f.column)))?;
        let q = quote_ident(&col.name);
        let p = format!("f{i}");
        let part = match f.op {
            Op::IsNull => format!("{q} IS NULL"),
            Op::NotNull => format!("{q} IS NOT NULL"),
            Op::Eq => format!("{q}::text = :'{p}'"),
            Op::Ne => format!("{q}::text IS DISTINCT FROM :'{p}'"),
            Op::Contains => format!("{q}::text ILIKE '%' || replace(replace(replace(:'{p}', '\\', '\\\\'), '%', '\\%'), '_', '\\_') || '%'"),
            // The column's own type (from the catalog) casts the value, so 10 > 9 as numbers.
            Op::Lt => format!("{q} < (:'{p}')::{}", col.data_type),
            Op::Gt => format!("{q} > (:'{p}')::{}", col.data_type),
        };
        if !matches!(f.op, Op::IsNull | Op::NotNull) {
            params.push((p, f.value.clone()));
        }
        parts.push(part);
    }
    Ok((if parts.is_empty() { String::new() } else { format!(" WHERE {}", parts.join(" AND ")) }, params))
}

fn as_refs(p: &[(String, String)]) -> Vec<(&str, &str)> {
    p.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
}

/// One page of a table.
pub fn page(psql: &Psql, conn: &Conn, schema: &Schema, class: EnvClass, req: &PageRequest) -> Result<Page> {
    let t = table_of(schema, &req.table)?;
    let (wh, params) = where_clause(t, &req.filters)?;
    let order = match &req.sort {
        Some((c, desc)) => {
            let col = t.column(c).ok_or_else(|| BackendError::Invalid(format!("{} has no column called {c}.", t.name)))?;
            format!(" ORDER BY {} {}", quote_ident(&col.name), if *desc { "DESC NULLS LAST" } else { "ASC NULLS FIRST" })
        }
        None if !t.primary_key.is_empty() => format!(" ORDER BY {}", t.primary_key.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ")),
        None => String::new(),
    };
    let limit = req.limit.clamp(1, MAX_PAGE);
    let total_sql = format!("SELECT count(*) AS n FROM {}{wh}", quote_ident(&t.name));
    let total = psql.query_json(conn, &total_sql, &as_refs(&params))?[0]["n"].as_i64().unwrap_or(0);
    let cols = t.columns.iter().map(|c| quote_ident(&c.name)).collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT {cols} FROM {}{wh}{order} LIMIT {limit} OFFSET {}", quote_ident(&t.name), req.offset);
    let mut rows = psql.query_json(conn, &sql, &as_refs(&params))?;
    if !class.writable() {
        if let Some(a) = rows.as_array_mut() {
            for r in a {
                if let Some(o) = r.as_object_mut() {
                    for (k, v) in o.iter_mut() {
                        if looks_secret(k) && !v.is_null() {
                            *v = json!("\u{2022}\u{2022}\u{2022}");
                        }
                    }
                }
            }
        }
    }
    Ok(Page { table: t.name.clone(), columns: column_infos(t), rows: rows.as_array().cloned().unwrap_or_default(), total, offset: req.offset, limit, read_only: !class.writable() })
}

/// The exact row count of a table.
pub fn count(psql: &Psql, conn: &Conn, schema: &Schema, table: &str) -> Result<i64> {
    let t = table_of(schema, table)?;
    Ok(psql.query_json(conn, &format!("SELECT count(*) AS n FROM {}", quote_ident(&t.name)), &[])?[0]["n"].as_i64().unwrap_or(0))
}

/// Follows a foreign key from a row's cell: the request that shows the row it points at.
pub fn follow(schema: &Schema, table: &str, column: &str, value: &Value) -> Result<PageRequest> {
    let t = table_of(schema, table)?;
    let fk = t.foreign_keys.iter().find(|f| f.columns.len() == 1 && f.columns[0] == column).ok_or_else(|| BackendError::Invalid(format!("{table}.{column} does not point at another table.")))?;
    let mut req = PageRequest::new(&fk.ref_table);
    req.filters.push(Filter { column: fk.ref_columns[0].clone(), op: Op::Eq, value: text_of(value) });
    Ok(req)
}

/// The rows of other tables that point at one row: `(request, how many columns match)`.
pub fn referencing(schema: &Schema, table: &str, row: &Value) -> Vec<PageRequest> {
    let mut out = vec![];
    for t in &schema.tables {
        for f in t.foreign_keys.iter().filter(|f| f.ref_table == table && f.columns.len() == 1) {
            if let Some(v) = row.get(&f.ref_columns[0]).filter(|v| !v.is_null()) {
                let mut req = PageRequest::new(&t.name);
                req.filters.push(Filter { column: f.columns[0].clone(), op: Op::Eq, value: text_of(v) });
                out.push(req);
            }
        }
    }
    out
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ───────────────────────────── edits and undo ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Update { table: String, pk: Value, column: String, old: Value },
    Insert { table: String, pk: Value },
    Delete { table: String, row: Value },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditResult {
    /// The row after the change (None after a delete).
    pub row: Option<Value>,
    /// What the change did, in a sentence, for the undo button.
    pub summary: String,
}

/// Undo stacks per database, in memory: closing Studio forgets them, as an editor would.
#[derive(Default)]
pub struct UndoLog {
    stacks: Mutex<BTreeMap<String, Vec<Edit>>>,
}

impl UndoLog {
    fn push(&self, db: &str, e: Edit) {
        let mut s = self.stacks.lock().unwrap_or_else(|x| x.into_inner());
        let v = s.entry(db.to_string()).or_default();
        v.push(e);
        if v.len() > UNDO_DEPTH {
            v.remove(0);
        }
    }
    fn pop(&self, db: &str) -> Option<Edit> {
        self.stacks.lock().unwrap_or_else(|x| x.into_inner()).get_mut(db).and_then(Vec::pop)
    }
    pub fn depth(&self, db: &str) -> usize {
        self.stacks.lock().unwrap_or_else(|x| x.into_inner()).get(db).map(Vec::len).unwrap_or(0)
    }
    pub fn clear(&self, db: &str) {
        self.stacks.lock().unwrap_or_else(|x| x.into_inner()).remove(db);
    }
}

fn require_local(conn: &Conn, class: EnvClass) -> Result<()> {
    if !class.writable() || conn.read_only {
        return Err(BackendError::ReadOnly(match class {
            EnvClass::Local => "This database is read-only here.".to_string(),
            c => format!("Rows in {} are read-only in Studio. Change data in this workspace's local database.", c.label()),
        }));
    }
    Ok(())
}

fn pk_of(t: &Table, row: &Value) -> Result<Value> {
    if t.primary_key.is_empty() {
        return Err(BackendError::Invalid(format!("{} has no primary key, so Studio cannot tell which row you mean. Add one in a migration.", t.name)));
    }
    let mut m = serde_json::Map::new();
    for c in &t.primary_key {
        m.insert(c.clone(), row.get(c).cloned().ok_or_else(|| BackendError::Invalid(format!("The row has no value for {c}.")))?);
    }
    Ok(Value::Object(m))
}

/// `"pk" = (jsonb_populate_record(NULL::"t", :'pk'::jsonb))."pk" AND ...`
fn pk_where(t: &Table) -> String {
    t.primary_key.iter().map(|c| format!("{} = (jsonb_populate_record(NULL::{}, :'pk'::jsonb)).{}", quote_ident(c), quote_ident(&t.name), quote_ident(c))).collect::<Vec<_>>().join(" AND ")
}

fn run_one(psql: &Psql, conn: &Conn, sql: &str, params: &[(&str, &str)]) -> Result<Value> {
    let out = psql.exec(conn, sql, params)?;
    serde_json::from_str(out.trim()).map_err(|_| BackendError::Database(format!("The database said {:?}", out.trim())))
}

fn update_cell_raw(psql: &Psql, conn: &Conn, t: &Table, pk: &Value, column: &str, value: &Value) -> Result<(Value, Value)> {
    let col = t.column(column).ok_or_else(|| BackendError::Invalid(format!("{} has no column called {column}.", t.name)))?;
    let (q, tq) = (quote_ident(&col.name), quote_ident(&t.name));
    let sql = format!(
        "WITH old AS (SELECT to_jsonb(x.*) AS o FROM {tq} x WHERE {w} FOR UPDATE), \
         upd AS (UPDATE {tq} SET {q} = (jsonb_populate_record(NULL::{tq}, jsonb_build_object(:'col', :'val'::jsonb))).{q} WHERE {w} RETURNING to_jsonb({tq}.*) AS n) \
         SELECT json_build_object('old', (SELECT o FROM old), 'new', (SELECT n FROM upd));",
        w = pk_where(t)
    );
    let r = run_one(psql, conn, &sql, &[("pk", &pk.to_string()), ("col", &col.name), ("val", &value.to_string())])?;
    if r["new"].is_null() {
        return Err(BackendError::NotFound("That row is gone, so nothing was changed.".into()));
    }
    Ok((r["old"].clone(), r["new"].clone()))
}

fn insert_raw(psql: &Psql, conn: &Conn, t: &Table, values: &Value) -> Result<Value> {
    let obj = values.as_object().ok_or_else(|| BackendError::Invalid("Values must be an object of column to value.".into()))?;
    let mut cols = vec![];
    for k in obj.keys() {
        cols.push(quote_ident(&t.column(k).ok_or_else(|| BackendError::Invalid(format!("{} has no column called {k}.", t.name)))?.name));
    }
    let tq = quote_ident(&t.name);
    let sql = if cols.is_empty() {
        format!("INSERT INTO {tq} DEFAULT VALUES RETURNING to_jsonb({tq}.*);")
    } else {
        let sel = cols.iter().map(|c| format!("(r).{c}")).collect::<Vec<_>>().join(", ");
        format!("INSERT INTO {tq} ({}) SELECT {sel} FROM (SELECT jsonb_populate_record(NULL::{tq}, :'row'::jsonb) AS r) x RETURNING to_jsonb({tq}.*);", cols.join(", "))
    };
    run_one(psql, conn, &sql, &[("row", &values.to_string())])
}

fn delete_raw(psql: &Psql, conn: &Conn, t: &Table, pk: &Value) -> Result<Value> {
    let tq = quote_ident(&t.name);
    let sql = format!("WITH del AS (DELETE FROM {tq} WHERE {} RETURNING to_jsonb({tq}.*) AS o) SELECT coalesce((SELECT o FROM del), 'null'::jsonb);", pk_where(t));
    let r = run_one(psql, conn, &sql, &[("pk", &pk.to_string())])?;
    if r.is_null() {
        return Err(BackendError::NotFound("That row is gone, so nothing was deleted.".into()));
    }
    Ok(r)
}

/// Sets one cell (JSON `null` clears it).
pub fn update_cell(psql: &Psql, conn: &Conn, schema: &Schema, class: EnvClass, undo: &UndoLog, db: &str, table: &str, row: &Value, column: &str, value: &Value) -> Result<EditResult> {
    require_local(conn, class)?;
    let t = table_of(schema, table)?;
    let pk = pk_of(t, row)?;
    let (old, new) = update_cell_raw(psql, conn, t, &pk, column, value)?;
    undo.push(db, Edit::Update { table: table.into(), pk, column: column.into(), old: old.get(column).cloned().unwrap_or(Value::Null) });
    Ok(EditResult { row: Some(new), summary: format!("Changed {table}.{column}.") })
}

/// Inserts a row; columns left out take their defaults.
pub fn insert_row(psql: &Psql, conn: &Conn, schema: &Schema, class: EnvClass, undo: &UndoLog, db: &str, table: &str, values: &Value) -> Result<EditResult> {
    require_local(conn, class)?;
    let t = table_of(schema, table)?;
    let new = insert_raw(psql, conn, t, values)?;
    if !t.primary_key.is_empty() {
        undo.push(db, Edit::Insert { table: table.into(), pk: pk_of(t, &new)? });
    }
    Ok(EditResult { row: Some(new), summary: format!("Added a row to {table}.") })
}

pub fn delete_row(psql: &Psql, conn: &Conn, schema: &Schema, class: EnvClass, undo: &UndoLog, db: &str, table: &str, row: &Value) -> Result<EditResult> {
    require_local(conn, class)?;
    let t = table_of(schema, table)?;
    let pk = pk_of(t, row)?;
    let old = delete_raw(psql, conn, t, &pk)?;
    undo.push(db, Edit::Delete { table: table.into(), row: old });
    Ok(EditResult { row: None, summary: format!("Deleted a row from {table}.") })
}

/// Undoes the last change on this database, if any.
pub fn undo_last(psql: &Psql, conn: &Conn, schema: &Schema, class: EnvClass, undo: &UndoLog, db: &str) -> Result<Option<String>> {
    require_local(conn, class)?;
    let Some(e) = undo.pop(db) else { return Ok(None) };
    let res = match &e {
        Edit::Update { table, pk, column, old } => update_cell_raw(psql, conn, table_of(schema, table)?, pk, column, old).map(|_| format!("Put {table}.{column} back.")),
        Edit::Insert { table, pk } => delete_raw(psql, conn, table_of(schema, table)?, pk).map(|_| format!("Removed the row added to {table}.")),
        Edit::Delete { table, row } => insert_raw(psql, conn, table_of(schema, table)?, row).map(|_| format!("Restored the row deleted from {table}.")),
    };
    match res {
        Ok(s) => Ok(Some(s)),
        Err(err) => {
            undo.push(db, e);
            Err(err)
        }
    }
}

// ───────────────────────────── export and console ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
}

fn csv_field(v: &Value) -> String {
    let s = match v {
        Value::Null => return String::new(),
        Value::String(s) => s.clone(),
        o => o.to_string(),
    };
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

/// Every row matching the request's filters and sort (capped at `EXPORT_ROW_CAP`).
pub fn export(psql: &Psql, conn: &Conn, schema: &Schema, class: EnvClass, req: &PageRequest, format: Format) -> Result<String> {
    let mut rows: Vec<Value> = vec![];
    let mut r = req.clone();
    r.offset = 0;
    r.limit = MAX_PAGE;
    let mut cols: Vec<String> = vec![];
    loop {
        let p = page(psql, conn, schema, class, &r)?;
        cols = p.columns.iter().map(|c| c.name.clone()).collect();
        let n = p.rows.len() as u32;
        rows.extend(p.rows);
        if n < MAX_PAGE || rows.len() as u32 >= EXPORT_ROW_CAP {
            break;
        }
        r.offset += MAX_PAGE;
    }
    Ok(match format {
        Format::Json => serde_json::to_string_pretty(&rows).unwrap_or_default(),
        Format::Csv => {
            let mut out = cols.iter().map(|c| csv_field(&json!(c))).collect::<Vec<_>>().join(",");
            out.push('\n');
            for row in &rows {
                out.push_str(&cols.iter().map(|c| csv_field(row.get(c).unwrap_or(&Value::Null))).collect::<Vec<_>>().join(","));
                out.push('\n');
            }
            out
        }
    })
}

/// Why a statement may not run in a read-only console, or `None` when it may.
pub fn read_only_problem(sql: &str) -> Option<String> {
    let t = sql.trim().trim_end_matches(';').trim();
    if t.is_empty() {
        return Some("Type a statement first.".into());
    }
    if t.contains(';') {
        return Some("Only one statement at a time runs here.".into());
    }
    let first = t.split_whitespace().next().unwrap_or("").to_lowercase();
    if !["select", "with", "explain", "show", "table", "values"].contains(&first.as_str()) {
        return Some("This console is read-only: only SELECT, WITH, EXPLAIN, SHOW and VALUES run here.".into());
    }
    None
}

/// The SQL console. Local: anything runs (it is this workspace's own database). Elsewhere: one
/// read-only statement inside a read-only transaction that is always rolled back.
pub fn console(psql: &Psql, conn: &Conn, class: EnvClass, sql: &str) -> Result<Console> {
    if class.writable() && !conn.read_only {
        return psql.console(conn, sql);
    }
    if let Some(p) = read_only_problem(sql) {
        return Err(BackendError::ReadOnly(p));
    }
    let ro = Conn { read_only: true, ..conn.clone() };
    psql.console(&ro, &format!("BEGIN READ ONLY;\n{};\nROLLBACK;\n", sql.trim().trim_end_matches(';')))
}

/// Table names for a quick "what does this touch" on a statement.
pub fn touched_tables(schema: &Schema, sql: &str) -> Vec<String> {
    schema::tables_in(schema, sql)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::schema::fixtures;

    #[test]
    fn filters_are_built_from_the_schema_only() {
        let s = fixtures::branch();
        let t = s.table("notes").unwrap();
        let (w, p) = where_clause(t, &[Filter { column: "text".into(), op: Op::Contains, value: "50%".into() }, Filter { column: "pinned".into(), op: Op::Eq, value: "true".into() }]).unwrap();
        assert!(w.starts_with(" WHERE \"text\"::text ILIKE") && w.contains("\"pinned\"::text = :'f1'"));
        assert_eq!(p.len(), 2);
        assert!(where_clause(t, &[Filter { column: "x\"; drop table notes; --".into(), op: Op::Eq, value: "1".into() }]).is_err());
        assert!(table_of(&s, "nope; drop").is_err());
    }

    #[test]
    fn fk_navigation() {
        let s = fixtures::branch();
        let req = follow(&s, "notes", "author_id", &json!("a-1")).unwrap();
        assert_eq!((req.table.as_str(), req.filters[0].column.as_str(), req.filters[0].value.as_str()), ("authors", "id", "a-1"));
        assert!(follow(&s, "notes", "text", &json!("x")).is_err());
        let back = referencing(&s, "authors", &json!({"id": "a-1"}));
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].table, "notes");
    }

    #[test]
    fn writes_are_refused_off_the_local_database() {
        let s = fixtures::branch();
        let psql = Psql { tools: super::super::localdb::PgTools { bin_dir: "/nonexistent".into() } };
        let conn = Conn::from_url("postgres://u:p@h:1/db", false).unwrap();
        let undo = UndoLog::default();
        for class in [EnvClass::Preview, EnvClass::Staging, EnvClass::Production] {
            let e = update_cell(&psql, &conn, &s, class, &undo, "db", "notes", &json!({"id": "1"}), "text", &json!("x")).unwrap_err();
            assert!(matches!(e, BackendError::ReadOnly(_)), "{class:?}");
            assert!(matches!(insert_row(&psql, &conn, &s, class, &undo, "db", "notes", &json!({})), Err(BackendError::ReadOnly(_))));
            assert!(matches!(delete_row(&psql, &conn, &s, class, &undo, "db", "notes", &json!({"id": "1"})), Err(BackendError::ReadOnly(_))));
            assert!(matches!(console(&psql, &conn, class, "delete from notes"), Err(BackendError::ReadOnly(_))));
        }
        assert!(read_only_problem("select 1; drop table a").is_some());
        assert!(read_only_problem("select 1").is_none());
        assert!(read_only_problem("with x as (select 1) select * from x;").is_none());
        assert!(read_only_problem("commit").is_some());
    }

    #[test]
    fn csv_quoting_and_secrets() {
        assert_eq!(csv_field(&json!("a,b")), "\"a,b\"");
        assert_eq!(csv_field(&Value::Null), "");
        assert!(looks_secret("password_hash") && looks_secret("apiToken") && !looks_secret("text"));
    }
}
