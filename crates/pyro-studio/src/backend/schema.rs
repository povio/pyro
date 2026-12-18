//! Schema introspection, the model the UI draws, and plain-words-plus-SQL diffs.
//!
//! Introspection reads the `public` schema (where a Robodev project's tables live; the platform's
//! own `robodev_auth`, `robodev_jobs`, `robodev_storage` and `robodev_migrations` schemas are
//! not the app's schema and are left out) with `pg_catalog` queries over `psql`. A diff is a
//! list of `Change`s, each with a sentence and the SQL that makes it so, ordered so the SQL runs.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::localdb::{quote_ident, Conn, Psql};
use super::Result;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub identity: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    /// `pg_get_indexdef`, runnable as is.
    pub definition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// `NO ACTION`, `CASCADE`, `SET NULL`, `SET DEFAULT`, `RESTRICT`.
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub definition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<Check>,
    /// The planner's estimate (`reltuples`), -1 when never analysed.
    pub row_estimate: i64,
}

impl Table {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }
}

/// An arrow of the diagram.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    pub name: String,
    pub from_table: String,
    pub from_columns: Vec<String>,
    pub to_table: String,
    pub to_columns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Schema {
    pub tables: Vec<Table>,
}

impl Schema {
    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|t| t.name == name)
    }
    pub fn relations(&self) -> Vec<Relation> {
        self.tables
            .iter()
            .flat_map(|t| t.foreign_keys.iter().map(move |f| Relation { name: f.name.clone(), from_table: t.name.clone(), from_columns: f.columns.clone(), to_table: f.ref_table.clone(), to_columns: f.ref_columns.clone() }))
            .collect()
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}
fn strs(v: &Value, k: &str) -> Vec<String> {
    v.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
}

fn action(c: &str) -> &'static str {
    match c {
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        "r" => "RESTRICT",
        _ => "NO ACTION",
    }
}

const COLUMNS: &str = r#"
SELECT c.relname AS "table", a.attname AS name, format_type(a.atttypid, a.atttypmod) AS type,
       NOT a.attnotnull AS nullable, pg_get_expr(d.adbin, d.adrelid) AS "default", a.attidentity <> '' AS identity
  FROM pg_attribute a
  JOIN pg_class c ON c.oid = a.attrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace
  LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
 WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped
 ORDER BY c.relname, a.attnum"#;

const CONSTRAINTS: &str = r#"
SELECT c.relname AS "table", k.conname AS name, k.contype::text AS kind,
       (SELECT coalesce(json_agg(a.attname ORDER BY u.ord), '[]'::json) FROM unnest(k.conkey) WITH ORDINALITY u(n, ord) JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n) AS columns,
       fc.relname AS ref_table,
       (SELECT coalesce(json_agg(a.attname ORDER BY u.ord), '[]'::json) FROM unnest(k.confkey) WITH ORDINALITY u(n, ord) JOIN pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.n) AS ref_columns,
       k.confupdtype::text AS on_update, k.confdeltype::text AS on_delete, pg_get_constraintdef(k.oid) AS definition
  FROM pg_constraint k
  JOIN pg_class c ON c.oid = k.conrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace
  LEFT JOIN pg_class fc ON fc.oid = k.confrelid
 WHERE n.nspname = 'public' AND k.contype IN ('p', 'f', 'c')
 ORDER BY c.relname, k.conname"#;

const INDEXES: &str = r#"
SELECT c.relname AS "table", i.relname AS name, x.indisunique AS "unique", pg_get_indexdef(x.indexrelid) AS definition,
       (SELECT coalesce(json_agg(a.attname ORDER BY u.ord), '[]'::json) FROM unnest(x.indkey::int2[]) WITH ORDINALITY u(n, ord) JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = u.n) AS columns
  FROM pg_index x
  JOIN pg_class c ON c.oid = x.indrelid
  JOIN pg_class i ON i.oid = x.indexrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace
 WHERE n.nspname = 'public' AND NOT x.indisprimary AND c.relkind IN ('r', 'p')
 ORDER BY c.relname, i.relname"#;

const ROWS: &str = r#"
SELECT c.relname AS "table", c.reltuples::bigint AS rows FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
 WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')"#;

/// Reads the `public` schema of one database.
pub fn introspect(psql: &Psql, conn: &Conn) -> Result<Schema> {
    let cols = psql.query_json(conn, COLUMNS, &[])?;
    let cons = psql.query_json(conn, CONSTRAINTS, &[])?;
    let idx = psql.query_json(conn, INDEXES, &[])?;
    let rows = psql.query_json(conn, ROWS, &[])?;
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut tables: Vec<Table> = vec![];
    for c in arr(&cols) {
        let t = s(&c, "table");
        if !tables.iter().any(|x| x.name == t) {
            tables.push(Table { name: t.clone(), columns: vec![], primary_key: vec![], indexes: vec![], foreign_keys: vec![], checks: vec![], row_estimate: -1 });
        }
        let table = tables.iter_mut().find(|x| x.name == t).expect("just added");
        table.columns.push(Column {
            name: s(&c, "name"),
            data_type: s(&c, "type"),
            nullable: c.get("nullable").and_then(Value::as_bool).unwrap_or(true),
            default: c.get("default").and_then(Value::as_str).map(String::from),
            identity: c.get("identity").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    for k in arr(&cons) {
        let Some(table) = tables.iter_mut().find(|x| x.name == s(&k, "table")) else { continue };
        match s(&k, "kind").as_str() {
            "p" => table.primary_key = strs(&k, "columns"),
            "f" => table.foreign_keys.push(ForeignKey {
                name: s(&k, "name"),
                columns: strs(&k, "columns"),
                ref_table: s(&k, "ref_table"),
                ref_columns: strs(&k, "ref_columns"),
                on_update: action(&s(&k, "on_update")).into(),
                on_delete: action(&s(&k, "on_delete")).into(),
            }),
            "c" => table.checks.push(Check { name: s(&k, "name"), definition: s(&k, "definition") }),
            _ => {}
        }
    }
    for i in arr(&idx) {
        let Some(table) = tables.iter_mut().find(|x| x.name == s(&i, "table")) else { continue };
        table.indexes.push(Index { name: s(&i, "name"), columns: strs(&i, "columns"), unique: i.get("unique").and_then(Value::as_bool).unwrap_or(false), definition: s(&i, "definition") });
    }
    for r in arr(&rows) {
        if let Some(table) = tables.iter_mut().find(|x| x.name == s(&r, "table")) {
            table.row_estimate = r.get("rows").and_then(Value::as_i64).unwrap_or(-1);
        }
    }
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Schema { tables })
}

// ───────────────────────────── diff ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    TableAdded,
    TableDropped,
    ColumnAdded,
    ColumnDropped,
    ColumnTypeChanged,
    ColumnNullabilityChanged,
    ColumnDefaultChanged,
    IndexAdded,
    IndexDropped,
    ForeignKeyAdded,
    ForeignKeyDropped,
    CheckAdded,
    CheckDropped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub kind: ChangeKind,
    pub table: String,
    /// The column, index, foreign key or check; empty for a table.
    pub object: String,
    /// One sentence, plain words.
    pub words: String,
    /// The SQL that makes `from` look like `to` for this change.
    pub sql: String,
    /// Loses data or can fail on existing rows.
    pub destructive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SchemaDiff {
    pub changes: Vec<Change>,
}

impl SchemaDiff {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
    /// The sentences, one per line, in the order the SQL runs.
    pub fn words(&self) -> String {
        if self.changes.is_empty() {
            return "No differences.\n".into();
        }
        self.changes.iter().map(|c| format!("- {}\n", c.words)).collect()
    }
    /// A migration file's body for these changes.
    pub fn sql(&self) -> String {
        self.changes.iter().map(|c| format!("{}\n", c.sql)).collect()
    }
    pub fn destructive(&self) -> Vec<&Change> {
        self.changes.iter().filter(|c| c.destructive).collect()
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn list(names: &[String]) -> String {
    names.join(", ")
}

fn column_ddl(c: &Column) -> String {
    let mut out = format!("{} {}", quote_ident(&c.name), c.data_type);
    if !c.nullable {
        out.push_str(" NOT NULL");
    }
    if let Some(d) = &c.default {
        if !c.identity {
            out.push_str(&format!(" DEFAULT {d}"));
        }
    }
    out
}

fn describe_column(c: &Column) -> String {
    let mut parts = vec![c.data_type.clone(), if c.nullable { "optional".into() } else { "required".into() }];
    if let Some(d) = &c.default {
        parts.push(format!("default {d}"));
    }
    parts.join(", ")
}

fn create_table_sql(t: &Table) -> String {
    let mut lines: Vec<String> = t.columns.iter().map(|c| format!("  {}", column_ddl(c))).collect();
    if !t.primary_key.is_empty() {
        lines.push(format!("  PRIMARY KEY ({})", t.primary_key.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ")));
    }
    format!("CREATE TABLE {} (\n{}\n);", quote_ident(&t.name), lines.join(",\n"))
}

fn fk_sql(table: &str, f: &ForeignKey) -> String {
    format!(
        "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON UPDATE {} ON DELETE {};",
        quote_ident(table),
        quote_ident(&f.name),
        f.columns.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", "),
        quote_ident(&f.ref_table),
        f.ref_columns.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", "),
        f.on_update,
        f.on_delete
    )
}

/// What turns `from` into `to`. Indexes and foreign keys are compared by definition, so a
/// renamed-but-identical one is a drop and an add, like Postgres sees it.
pub fn diff(from: &Schema, to: &Schema) -> SchemaDiff {
    // (phase, change): phases keep the SQL runnable.
    let mut out: Vec<(u8, Change)> = vec![];
    let mut push = |phase: u8, kind: ChangeKind, table: &str, object: &str, words: String, sql: String, destructive: bool| {
        out.push((phase, Change { kind, table: table.into(), object: object.into(), words, sql, destructive }));
    };
    for t in &to.tables {
        match from.table(&t.name) {
            None => {
                push(3, ChangeKind::TableAdded, &t.name, "", format!("Add table `{}` with {}.", t.name, plural(t.columns.len(), "column", "columns")), create_table_sql(t), false);
                for i in &t.indexes {
                    push(6, ChangeKind::IndexAdded, &t.name, &i.name, format!("Add {}index `{}` on `{}` ({}).", if i.unique { "unique " } else { "" }, i.name, t.name, list(&i.columns)), format!("{};", i.definition), false);
                }
                for f in &t.foreign_keys {
                    push(7, ChangeKind::ForeignKeyAdded, &t.name, &f.name, format!("Link `{}` ({}) to `{}` ({}).", t.name, list(&f.columns), f.ref_table, list(&f.ref_columns)), fk_sql(&t.name, f), false);
                }
                for c in &t.checks {
                    push(7, ChangeKind::CheckAdded, &t.name, &c.name, format!("Add check `{}` on `{}`.", c.name, t.name), format!("ALTER TABLE {} ADD CONSTRAINT {} {};", quote_ident(&t.name), quote_ident(&c.name), c.definition), false);
                }
            }
            Some(old) => {
                for c in &t.columns {
                    match old.column(&c.name) {
                        None => {
                            let risky = !c.nullable && c.default.is_none();
                            let mut w = format!("Add column `{}.{}` ({}).", t.name, c.name, describe_column(c));
                            if risky {
                                w.push_str(" Existing rows have no value for it, so this fails on a table with rows.");
                            }
                            push(4, ChangeKind::ColumnAdded, &t.name, &c.name, w, format!("ALTER TABLE {} ADD COLUMN {};", quote_ident(&t.name), column_ddl(c)), risky);
                        }
                        Some(o) => {
                            if o.data_type != c.data_type {
                                push(
                                    5,
                                    ChangeKind::ColumnTypeChanged,
                                    &t.name,
                                    &c.name,
                                    format!("Change the type of `{}.{}` from {} to {}.", t.name, c.name, o.data_type, c.data_type),
                                    format!("ALTER TABLE {} ALTER COLUMN {} TYPE {};", quote_ident(&t.name), quote_ident(&c.name), c.data_type),
                                    true,
                                );
                            }
                            if o.nullable != c.nullable {
                                let (w, v) = if c.nullable { ("optional", "DROP NOT NULL") } else { ("required", "SET NOT NULL") };
                                push(5, ChangeKind::ColumnNullabilityChanged, &t.name, &c.name, format!("Make `{}.{}` {w}.", t.name, c.name), format!("ALTER TABLE {} ALTER COLUMN {} {v};", quote_ident(&t.name), quote_ident(&c.name)), !c.nullable);
                            }
                            if o.default != c.default && !c.identity {
                                let (w, sql) = match &c.default {
                                    Some(d) => (format!("Set the default of `{}.{}` to {d}.", t.name, c.name), format!("ALTER TABLE {} ALTER COLUMN {} SET DEFAULT {d};", quote_ident(&t.name), quote_ident(&c.name))),
                                    None => (format!("Remove the default of `{}.{}`.", t.name, c.name), format!("ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT;", quote_ident(&t.name), quote_ident(&c.name))),
                                };
                                push(5, ChangeKind::ColumnDefaultChanged, &t.name, &c.name, w, sql, false);
                            }
                        }
                    }
                }
                for c in &old.columns {
                    if t.column(&c.name).is_none() {
                        push(8, ChangeKind::ColumnDropped, &t.name, &c.name, format!("Drop column `{}.{}` and the data in it.", t.name, c.name), format!("ALTER TABLE {} DROP COLUMN {};", quote_ident(&t.name), quote_ident(&c.name)), true);
                    }
                }
                for i in &t.indexes {
                    if !old.indexes.iter().any(|o| o.definition == i.definition) {
                        push(6, ChangeKind::IndexAdded, &t.name, &i.name, format!("Add {}index `{}` on `{}` ({}).", if i.unique { "unique " } else { "" }, i.name, t.name, list(&i.columns)), format!("{};", i.definition), false);
                    }
                }
                for i in &old.indexes {
                    if !t.indexes.iter().any(|n| n.definition == i.definition) {
                        push(2, ChangeKind::IndexDropped, &t.name, &i.name, format!("Drop index `{}` on `{}`.", i.name, t.name), format!("DROP INDEX {};", quote_ident(&i.name)), false);
                    }
                }
                for f in &t.foreign_keys {
                    if !old.foreign_keys.iter().any(|o| o.columns == f.columns && o.ref_table == f.ref_table && o.ref_columns == f.ref_columns && o.on_delete == f.on_delete && o.on_update == f.on_update) {
                        push(7, ChangeKind::ForeignKeyAdded, &t.name, &f.name, format!("Link `{}` ({}) to `{}` ({}).", t.name, list(&f.columns), f.ref_table, list(&f.ref_columns)), fk_sql(&t.name, f), false);
                    }
                }
                for f in &old.foreign_keys {
                    if !t.foreign_keys.iter().any(|n| n.columns == f.columns && n.ref_table == f.ref_table && n.ref_columns == f.ref_columns && n.on_delete == f.on_delete && n.on_update == f.on_update) {
                        push(1, ChangeKind::ForeignKeyDropped, &t.name, &f.name, format!("Remove the link from `{}` ({}) to `{}`.", t.name, list(&f.columns), f.ref_table), format!("ALTER TABLE {} DROP CONSTRAINT {};", quote_ident(&t.name), quote_ident(&f.name)), false);
                    }
                }
                for c in &t.checks {
                    if !old.checks.iter().any(|o| o.definition == c.definition) {
                        push(7, ChangeKind::CheckAdded, &t.name, &c.name, format!("Add check `{}` on `{}`.", c.name, t.name), format!("ALTER TABLE {} ADD CONSTRAINT {} {};", quote_ident(&t.name), quote_ident(&c.name), c.definition), true);
                    }
                }
                for c in &old.checks {
                    if !t.checks.iter().any(|n| n.definition == c.definition) {
                        push(1, ChangeKind::CheckDropped, &t.name, &c.name, format!("Drop check `{}` on `{}`.", c.name, t.name), format!("ALTER TABLE {} DROP CONSTRAINT {};", quote_ident(&t.name), quote_ident(&c.name)), false);
                    }
                }
            }
        }
    }
    for t in &from.tables {
        if to.table(&t.name).is_none() {
            for f in &t.foreign_keys {
                push(1, ChangeKind::ForeignKeyDropped, &t.name, &f.name, format!("Remove the link from `{}` ({}) to `{}`.", t.name, list(&f.columns), f.ref_table), format!("ALTER TABLE {} DROP CONSTRAINT {};", quote_ident(&t.name), quote_ident(&f.name)), false);
            }
            push(9, ChangeKind::TableDropped, &t.name, "", format!("Drop table `{}` and all its rows.", t.name), format!("DROP TABLE {};", quote_ident(&t.name)), true);
        }
    }
    out.sort_by(|a, b| (a.0, &a.1.table, &a.1.object).cmp(&(b.0, &b.1.table, &b.1.object)));
    SchemaDiff { changes: out.into_iter().map(|(_, c)| c).collect() }
}

/// "local against base" and friends: names the two sides in the headline.
pub fn compare(from_name: &str, from: &Schema, to_name: &str, to: &Schema) -> Comparison {
    let d = diff(from, to);
    let headline = if d.is_empty() {
        format!("{to_name} and {from_name} have the same schema.")
    } else {
        format!("{to_name} differs from {from_name} in {}.", plural(d.changes.len(), "way", "ways"))
    };
    Comparison { from: from_name.into(), to: to_name.into(), headline, diff: d }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparison {
    pub from: String,
    pub to: String,
    pub headline: String,
    pub diff: SchemaDiff,
}

impl Comparison {
    /// The plain-words text: headline, then one bullet per change.
    pub fn text(&self) -> String {
        format!("{}\n{}", self.headline, self.diff.words())
    }
}

/// Table names a SQL text mentions, for "which tables does this touch".
pub fn tables_in(schema: &Schema, text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    schema.tables.iter().filter(|t| {
        let n = t.name.to_lowercase();
        let mut start = 0;
        while let Some(i) = lower[start..].find(&n) {
            let a = start + i;
            let b = a + n.len();
            let before = lower[..a].chars().next_back();
            let after = lower[b..].chars().next();
            let edge = |c: Option<char>| c.map(|c| !(c.is_alphanumeric() || c == '_')).unwrap_or(true);
            if edge(before) && edge(after) {
                return true;
            }
            start = b;
        }
        false
    }).map(|t| t.name.clone()).collect()
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn col(name: &str, ty: &str, nullable: bool, default: Option<&str>) -> Column {
        Column { name: name.into(), data_type: ty.into(), nullable, default: default.map(String::from), identity: false }
    }

    pub fn base() -> Schema {
        Schema {
            tables: vec![
                Table {
                    name: "job_runs".into(),
                    columns: vec![col("id", "uuid", false, Some("gen_random_uuid()")), col("label", "text", false, None)],
                    primary_key: vec!["id".into()],
                    indexes: vec![],
                    foreign_keys: vec![],
                    checks: vec![],
                    row_estimate: 0,
                },
                Table {
                    name: "notes".into(),
                    columns: vec![col("id", "uuid", false, Some("gen_random_uuid()")), col("text", "text", false, None), col("legacy", "text", true, None)],
                    primary_key: vec!["id".into()],
                    indexes: vec![],
                    foreign_keys: vec![],
                    checks: vec![],
                    row_estimate: 12,
                },
            ],
        }
    }

    /// `base` plus what a branch typically does.
    pub fn branch() -> Schema {
        let mut s = base();
        let notes = s.tables.iter_mut().find(|t| t.name == "notes").unwrap();
        notes.columns.retain(|c| c.name != "legacy");
        notes.columns.push(col("pinned", "boolean", false, Some("false")));
        notes.columns.push(col("author_id", "uuid", true, None));
        notes.columns.iter_mut().find(|c| c.name == "text").unwrap().data_type = "character varying(500)".into();
        notes.indexes.push(Index { name: "notes_pinned_idx".into(), columns: vec!["pinned".into()], unique: false, definition: "CREATE INDEX notes_pinned_idx ON public.notes USING btree (pinned)".into() });
        notes.foreign_keys.push(ForeignKey { name: "notes_author_id_fkey".into(), columns: vec!["author_id".into()], ref_table: "authors".into(), ref_columns: vec!["id".into()], on_update: "NO ACTION".into(), on_delete: "SET NULL".into() });
        s.tables.push(Table {
            name: "authors".into(),
            columns: vec![col("id", "uuid", false, Some("gen_random_uuid()")), col("name", "text", false, None)],
            primary_key: vec!["id".into()],
            indexes: vec![Index { name: "authors_name_key".into(), columns: vec!["name".into()], unique: true, definition: "CREATE UNIQUE INDEX authors_name_key ON public.authors USING btree (name)".into() }],
            foreign_keys: vec![],
            checks: vec![],
            row_estimate: 0,
        });
        s.tables.sort_by(|a, b| a.name.cmp(&b.name));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    fn golden(name: &str, got: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name);
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, got).unwrap();
        }
        let want = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing golden {name}; run with UPDATE_GOLDEN=1"));
        assert_eq!(got, want, "golden {name} differs");
    }

    #[test]
    fn branch_against_base_words_and_sql() {
        let c = compare("base", &base(), "this branch", &branch());
        golden("branch_vs_base.txt", &format!("{}\n-- SQL\n{}", c.text(), c.diff.sql()));
        assert_eq!(c.diff.destructive().len(), 2, "type change and column drop");
    }

    #[test]
    fn reverse_direction_and_identity() {
        let c = compare("this branch", &branch(), "base", &base());
        golden("base_vs_branch.txt", &format!("{}\n-- SQL\n{}", c.text(), c.diff.sql()));
        let same = compare("a", &base(), "b", &base());
        assert!(same.diff.is_empty());
        assert_eq!(same.text(), "b and a have the same schema.\nNo differences.\n");
    }

    #[test]
    fn relations_and_table_mentions() {
        let b = branch();
        let r = b.relations();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].from_table.as_str(), r[0].to_table.as_str()), ("notes", "authors"));
        assert_eq!(tables_in(&b, "select * from notes join authors on true"), vec!["authors", "notes"]);
        assert!(tables_in(&b, "select * from footnotes").is_empty());
    }
}
