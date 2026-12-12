//! The branch's migration files against what a database has applied.
//!
//! Mirrors `packages/runtime/src/migrations.ts` (verified): files are
//! `robodev/migrations/NNNN_name.sql` (four digits, `[a-z0-9_]`), numbered from `0000` (the
//! baseline) without gaps, hashed with SHA-256 over LF-normalised text, applied in order each in
//! its own transaction, and recorded in `robodev_migrations.applied (name, sha256, applied_at)`.
//! Migrations only move forward: an applied file must still exist unedited and a new file must
//! sort after the last applied one. The local-dev flavour of tracking (no guarded `pending` table
//! or `mark_applied` function) is what Studio writes, as `robodev dev` does against its own
//! embedded Postgres; hosted tracking is read through the API only.
//!
//! "Rollback" does not exist in Robodev. In Studio it means: rebuild this workspace's database
//! from base (`LocalDb::reset_workspace`) and re-apply the branch's files up to a chosen one.

use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::api::MigrationsState;
use super::localdb::{database_name, quote_ident, Conn, LocalDb, Psql};
use super::schema::{self, Schema, SchemaDiff};
use super::{BackendError, Result};

pub const BASELINE_FILE_NAME: &str = "0000_baseline.sql";
pub const NO_TRANSACTION_MARKER: &str = "-- robodev:no-transaction";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationFile {
    pub name: String,
    pub number: u32,
    pub sql: String,
    pub sha256: String,
}

fn normalise(sql: &str) -> String {
    sql.replace("\r\n", "\n")
}

pub fn hash(sql: &str) -> String {
    Sha256::digest(normalise(sql).as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `NNNN_name.sql` -> `NNNN`.
pub fn parse_name(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".sql")?;
    let (num, slug) = stem.split_once('_')?;
    if num.len() != 4 || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let first = slug.chars().next()?;
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) || !slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return None;
    }
    num.parse().ok()
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MigrationSet {
    /// Valid files, ordered by number.
    pub files: Vec<MigrationFile>,
    /// Why the set cannot be applied: bad names, duplicate numbers, gaps, a missing baseline.
    pub problems: Vec<String>,
}

/// Reads the `.sql` files of a migrations folder. A `.sql` file with a bad name is a problem, not
/// silently skipped, so a typo cannot hide a migration.
pub fn collect(dir: &Path) -> MigrationSet {
    let mut set = MigrationSet::default();
    let Ok(rd) = std::fs::read_dir(dir) else { return set };
    let mut entries: Vec<_> = rd.flatten().filter(|e| e.path().extension().map(|x| x == "sql").unwrap_or(false)).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        match (parse_name(&name), std::fs::read_to_string(e.path())) {
            (Some(number), Ok(sql)) => set.files.push(MigrationFile { sha256: hash(&sql), name, number, sql }),
            (None, _) => set.problems.push(format!("{name}: migration files are named NNNN_name.sql (four digits, lowercase letters, digits and underscores).")),
            (_, Err(err)) => set.problems.push(format!("{name}: could not be read ({err}).")),
        }
    }
    set.files.sort_by(|a, b| a.name.cmp(&b.name));
    let mut last: Option<u32> = None;
    for f in &set.files {
        match last {
            Some(l) if l == f.number => set.problems.push(format!("Two migration files share the number {:04}. Renumber the newer one.", f.number)),
            Some(l) if f.number != l + 1 => set.problems.push(format!("Migration numbers skip from {l:04} to {:04}; files must be numbered without gaps.", f.number)),
            None if f.number != 0 => set.problems.push(format!("Migrations start at {}; the first file must be {BASELINE_FILE_NAME}.", f.number)),
            _ => {}
        }
        last = Some(f.number);
    }
    set
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus {
    Applied,
    Pending,
    /// Applied in the database, but the file is gone from this branch.
    MissingLocally,
    /// Applied, and the file has been edited since.
    Edited,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusRow {
    pub name: String,
    pub status: RowStatus,
    pub applied_at: Option<String>,
    /// Statements in a pending file that lose data, in the file's own words.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MigrationStatus {
    pub rows: Vec<StatusRow>,
    /// Why applying must stop (an applied file was edited or removed, a new file sorts earlier).
    pub errors: Vec<String>,
    pub problems: Vec<String>,
}

impl MigrationStatus {
    pub fn pending(&self) -> Vec<&StatusRow> {
        self.rows.iter().filter(|r| r.status == RowStatus::Pending).collect()
    }
    pub fn can_apply(&self) -> bool {
        self.errors.is_empty() && self.problems.is_empty()
    }
}

/// Files against applied rows `(name, sha256, applied_at)`, the same rules as Robodev's deploy.
/// An empty applied hash means "not known" (a hosted environment only reports names).
pub fn status(set: &MigrationSet, applied: &[(String, String, String)]) -> MigrationStatus {
    let mut st = MigrationStatus { problems: set.problems.clone(), ..Default::default() };
    let last_applied = applied.iter().map(|a| a.0.as_str()).max();
    for f in &set.files {
        match applied.iter().find(|a| a.0 == f.name) {
            Some(a) if a.1.is_empty() || a.1 == f.sha256 => st.rows.push(StatusRow { name: f.name.clone(), status: RowStatus::Applied, applied_at: Some(a.2.clone()), warnings: vec![] }),
            Some(a) => {
                st.errors.push(format!("{} was edited after it was applied. Applied migrations are never edited; add a new migration instead.", f.name));
                st.rows.push(StatusRow { name: f.name.clone(), status: RowStatus::Edited, applied_at: Some(a.2.clone()), warnings: vec![] });
            }
            None => {
                if let Some(l) = last_applied {
                    if f.name.as_str() < l {
                        st.errors.push(format!("{} sorts before {l}, which is already applied. New migrations must come after the last applied one.", f.name));
                    }
                }
                st.rows.push(StatusRow { name: f.name.clone(), status: RowStatus::Pending, applied_at: None, warnings: destructive_statements(&f.sql) });
            }
        }
    }
    for a in applied {
        if !set.files.iter().any(|f| f.name == a.0) {
            st.errors.push(format!("{} was applied before but is missing from this branch. Applied migrations cannot be removed or renamed.", a.0));
            st.rows.push(StatusRow { name: a.0.clone(), status: RowStatus::MissingLocally, applied_at: Some(a.2.clone()), warnings: vec![] });
        }
    }
    st.rows.sort_by(|a, b| a.name.cmp(&b.name));
    st
}

/// A hosted environment's state (from the API) against the branch's files. Only names are known
/// there, so an edited file cannot be seen.
pub fn status_against_remote(set: &MigrationSet, state: &MigrationsState) -> MigrationStatus {
    let applied: Vec<(String, String, String)> = state.applied.iter().map(|r| (r.name.clone(), String::new(), r.applied_at.clone())).collect();
    status(set, &applied)
}

// ───────────────────────────── destructive statements ─────────────────────────────

/// Statements split on `;` outside quotes, comments and dollar-quoted bodies, whitespace
/// collapsed. Only for inspecting a file: what runs is always the file's own text.
fn statements(sql: &str) -> Vec<String> {
    let b: Vec<char> = sql.chars().collect();
    let (mut out, mut cur, mut i) = (vec![], String::new(), 0);
    while i < b.len() {
        let (c, n) = (b[i], b.get(i + 1).copied());
        if c == '-' && n == Some('-') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && n == Some('*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            cur.push(' ');
        } else if c == '\'' || c == '"' {
            i += 1;
            while i < b.len() {
                if b[i] == c {
                    if b.get(i + 1) == Some(&c) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
            cur.push(c);
            cur.push(c);
        } else if c == '$' {
            let mut j = i + 1;
            while j < b.len() && (b[j].is_alphanumeric() || b[j] == '_') {
                j += 1;
            }
            if j < b.len() && b[j] == '$' {
                let tag: String = b[i..=j].iter().collect();
                let rest: String = b[j + 1..].iter().collect();
                i = match rest.find(&tag) {
                    Some(p) => j + 1 + rest[..p].chars().count() + tag.chars().count(),
                    None => b.len(),
                };
                cur.push_str("''");
            } else {
                cur.push(c);
                i += 1;
            }
        } else if c == ';' {
            out.push(std::mem::take(&mut cur));
            i += 1;
        } else {
            cur.push(c);
            i += 1;
        }
    }
    out.push(cur);
    out.into_iter().map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty()).collect()
}

/// What can lose or overwrite data (a textual guard for honest mistakes, like Robodev's own).
pub fn destructive_statements(sql: &str) -> Vec<String> {
    let mut found = vec![];
    for st in statements(sql) {
        let l = st.to_lowercase();
        let drops_column = l.starts_with("alter table") && (l.contains(" drop column ") || (l.contains(" drop ") && !l.contains(" drop constraint") && !l.contains(" drop default") && !l.contains(" drop not null")));
        let reason = if l.starts_with("drop table") {
            Some("drops a table")
        } else if l.starts_with("drop schema") {
            Some("drops a schema")
        } else if l.starts_with("truncate") {
            Some("truncates a table")
        } else if drops_column {
            Some("drops a column")
        } else if l.starts_with("alter table") && l.contains(" alter ") && l.contains(" type ") {
            Some("changes a column type")
        } else if l.starts_with("delete from") && !l.contains(" where ") {
            Some("deletes every row of a table")
        } else if l.starts_with("update ") && !l.contains(" where ") {
            Some("updates every row of a table")
        } else if l.starts_with("do ") {
            Some("runs a DO block, whose SQL is not checked")
        } else {
            None
        };
        if let Some(r) = reason {
            let shown = if st.len() > 120 { format!("{}...", &st[..117]) } else { st };
            found.push(format!("{r}: {shown}"));
        }
    }
    found
}

// ───────────────────────────── applying ─────────────────────────────

const ENSURE: &str = "CREATE SCHEMA IF NOT EXISTS robodev_migrations;\n\
CREATE TABLE IF NOT EXISTS robodev_migrations.applied (name text PRIMARY KEY, sha256 text NOT NULL, applied_at timestamp with time zone NOT NULL DEFAULT now());";

/// `(name, sha256, applied_at)` of the database, oldest first. Empty when it has none yet.
pub fn applied_rows(psql: &Psql, conn: &Conn) -> Result<Vec<(String, String, String)>> {
    let exists = psql.exec(conn, "SELECT 1 FROM information_schema.tables WHERE table_schema = 'robodev_migrations' AND table_name = 'applied';", &[])?;
    if exists.trim() != "1" {
        return Ok(vec![]);
    }
    let v = psql.query_json(conn, "SELECT name, sha256, applied_at::text AS at FROM robodev_migrations.applied ORDER BY name", &[])?;
    Ok(v.as_array().map(|a| a.iter().map(|r| (r["name"].as_str().unwrap_or("").to_string(), r["sha256"].as_str().unwrap_or("").to_string(), r["at"].as_str().unwrap_or("").to_string())).collect()).unwrap_or_default())
}

pub fn local_status(psql: &Psql, conn: &Conn, set: &MigrationSet) -> Result<MigrationStatus> {
    Ok(status(set, &applied_rows(psql, conn)?))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ApplyResult {
    /// The files applied, in order.
    pub applied: Vec<String>,
    /// The file that failed and why; it was rolled back and nothing after it ran.
    pub failed: Option<(String, String)>,
}

fn has_marker(sql: &str, marker: &str) -> bool {
    for line in normalise(sql).lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if !t.starts_with("--") {
            return false;
        }
        if t == marker {
            return true;
        }
    }
    false
}

/// Applies the pending files (all of them, or up to and including `through`) to a **local**
/// database. Refuses when the files and the database disagree. Each file is its own transaction.
pub fn apply(psql: &Psql, conn: &Conn, set: &MigrationSet, through: Option<&str>) -> Result<ApplyResult> {
    if conn.read_only {
        return Err(BackendError::ReadOnly("This database is read-only in Studio.".into()));
    }
    psql.exec(conn, ENSURE, &[])?;
    let st = local_status(psql, conn, set)?;
    if !st.problems.is_empty() {
        return Err(BackendError::Invalid(st.problems.join(" ")));
    }
    if !st.errors.is_empty() {
        return Err(BackendError::Invalid(format!("{} Start this workspace's database again from base, or fix the files.", st.errors.join(" "))));
    }
    if let Some(t) = through {
        if !set.files.iter().any(|f| f.name == t) {
            return Err(BackendError::NotFound(format!("There is no migration called {t}.")));
        }
    }
    let mut result = ApplyResult::default();
    for row in st.pending() {
        let file = set.files.iter().find(|f| f.name == row.name).expect("pending rows come from the set");
        let track = "INSERT INTO robodev_migrations.applied (name, sha256) VALUES (:'mname', :'msha');\n";
        let script = if has_marker(&file.sql, NO_TRANSACTION_MARKER) {
            format!("{}\n;\n{track}", normalise(&file.sql))
        } else {
            format!("BEGIN;\n{}\n;\n{track}COMMIT;\n", normalise(&file.sql))
        };
        match psql.exec(conn, &script, &[("mname", &file.name), ("msha", &file.sha256)]) {
            Ok(_) => result.applied.push(file.name.clone()),
            Err(e) => {
                result.failed = Some((file.name.clone(), e.message()));
                break;
            }
        }
        if Some(file.name.as_str()) == through {
            break;
        }
    }
    Ok(result)
}

/// The schema the files produce on an empty database: a scratch database in the local cluster,
/// built from the files and dropped again. Drift detection uses it.
pub fn schema_from_files(db: &LocalDb, set: &MigrationSet) -> Result<Schema> {
    if !set.problems.is_empty() {
        return Err(BackendError::Invalid(set.problems.join(" ")));
    }
    let admin = db.conn("postgres")?;
    let name = database_name("scratch", &format!("{}_{}", std::process::id(), super::now_ms()));
    db.psql().exec(&admin, &format!("CREATE DATABASE {};", quote_ident(&name)), &[])?;
    let scratch = admin.with_database(&name);
    let result = (|| {
        let r = apply(&db.psql(), &scratch, set, None)?;
        if let Some((f, m)) = r.failed {
            return Err(BackendError::Database(format!("{f} does not apply to an empty database: {m}")));
        }
        schema::introspect(&db.psql(), &scratch)
    })();
    let _ = db.psql().exec(&admin, &format!("DROP DATABASE IF EXISTS {} WITH (FORCE);", quote_ident(&name)), &[]);
    result
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drift {
    pub drifted: bool,
    /// Plain words: what the database has that its migrations do not create, or lack.
    pub words: String,
    /// The SQL a new migration would need to cover it.
    pub sql: String,
}

/// Schema changed by hand without a migration: the database against what its applied
/// migrations produce. Only applied files count (pending ones are not drift).
pub fn drift(db: &LocalDb, conn: &Conn, set: &MigrationSet) -> Result<Drift> {
    let applied: Vec<String> = applied_rows(&db.psql(), conn)?.into_iter().map(|a| a.0).collect();
    let applied_set = MigrationSet { files: set.files.iter().filter(|f| applied.contains(&f.name)).cloned().collect(), problems: vec![] };
    let expected = schema_from_files(db, &applied_set)?;
    let actual = schema::introspect(&db.psql(), conn)?;
    let d: SchemaDiff = schema::diff(&expected, &actual);
    Ok(Drift {
        drifted: !d.is_empty(),
        words: if d.is_empty() { "The database matches its migrations.\n".into() } else { format!("The database differs from what its applied migrations create:\n{}", d.words()) },
        sql: d.sql(),
    })
}

/// Writes a new migration file from a diff (`robodev migrations generate`, but from two live
/// schemas instead of `database.ts`). Returns the file name.
pub fn generate(dir: &Path, slug: &str, diff: &SchemaDiff) -> Result<String> {
    if diff.is_empty() {
        return Err(BackendError::Invalid("There is nothing to write: the schemas are the same.".into()));
    }
    let slug: String = slug.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect::<String>().split('_').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("_");
    if slug.is_empty() {
        return Err(BackendError::Invalid("Name the migration with letters or digits.".into()));
    }
    let set = collect(dir);
    let next = set.files.last().map(|f| f.number + 1).unwrap_or(0);
    let name = format!("{next:04}_{}.sql", &slug[..slug.len().min(48)]);
    std::fs::create_dir_all(dir)?;
    let header: Vec<String> = diff.words().lines().map(|l| format!("-- {}", l.trim_start_matches("- "))).collect();
    std::fs::write(dir.join(&name), format!("{}\n{}", header.join("\n"), diff.sql()))?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-mig-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn files(d: &Path, list: &[(&str, &str)]) -> MigrationSet {
        for (n, s) in list {
            std::fs::write(d.join(n), s).unwrap();
        }
        collect(d)
    }

    #[test]
    fn names_numbers_and_gaps() {
        assert_eq!(parse_name("0001_add_orders.sql"), Some(1));
        assert_eq!(parse_name("1_x.sql"), None);
        assert_eq!(parse_name("0001_Add.sql"), None);
        let d = tmp("gaps");
        let set = files(&d, &[("0000_baseline.sql", "select 1;"), ("0002_skip.sql", "select 2;"), ("oops.sql", "x")]);
        assert_eq!(set.problems.len(), 2);
        assert!(set.problems.iter().any(|p| p.contains("skip from 0000 to 0002")));
        let d2 = tmp("nobase");
        assert!(files(&d2, &[("0001_a.sql", "select 1;")]).problems[0].contains("must be 0000_baseline.sql"));
    }

    #[test]
    fn pending_applied_edited_missing() {
        let d = tmp("status");
        let set = files(&d, &[("0000_baseline.sql", "create table a(i int);"), ("0001_b.sql", "alter table a add column j int;"), ("0002_c.sql", "drop table a;")]);
        let h0 = set.files[0].sha256.clone();
        let applied = vec![("0000_baseline.sql".into(), h0.clone(), "t0".into()), ("0001_b.sql".into(), set.files[1].sha256.clone(), "t1".into())];
        let st = status(&set, &applied);
        assert_eq!(st.rows.iter().map(|r| r.status).collect::<Vec<_>>(), vec![RowStatus::Applied, RowStatus::Applied, RowStatus::Pending]);
        assert!(st.can_apply());
        assert_eq!(st.pending()[0].warnings, vec!["drops a table: drop table a".to_string()]);
        let edited = vec![("0000_baseline.sql".into(), "deadbeef".into(), "t0".into())];
        let st = status(&set, &edited);
        assert_eq!(st.rows[0].status, RowStatus::Edited);
        assert!(!st.can_apply() && st.errors[0].contains("edited after it was applied"));
        let ghost = vec![("0000_baseline.sql".into(), h0, "t".into()), ("0009_ghost.sql".into(), "x".into(), "t".into())];
        let st = status(&set, &ghost);
        assert!(st.rows.iter().any(|r| r.status == RowStatus::MissingLocally));
        assert!(st.errors.iter().any(|e| e.contains("0001_b.sql sorts before 0009_ghost.sql")));
    }

    #[test]
    fn remote_state_has_names_only() {
        let d = tmp("remote");
        let set = files(&d, &[("0000_baseline.sql", "select 1;"), ("0001_x.sql", "select 2;")]);
        let state = MigrationsState { enabled: true, applied: vec![super::super::api::AppliedRow { name: "0000_baseline.sql".into(), applied_at: "t".into() }], ..Default::default() };
        let st = status_against_remote(&set, &state);
        assert_eq!(st.rows.iter().map(|r| r.status).collect::<Vec<_>>(), vec![RowStatus::Applied, RowStatus::Pending]);
    }

    #[test]
    fn line_endings_do_not_change_the_hash() {
        assert_eq!(hash("a\r\nb\r\n"), hash("a\nb\n"));
        assert_ne!(hash("a"), hash("b"));
    }

    #[test]
    fn destructive_scan_ignores_comments_and_strings() {
        assert!(destructive_statements("-- drop table x;\nselect 'drop table y;'; /* truncate z */ create table t(i int);").is_empty());
        let found = destructive_statements("alter table t drop column c; delete from t; delete from t where i = 1; update t set i = 2;");
        assert_eq!(found.len(), 3);
        assert!(found[0].starts_with("drops a column"));
        assert!(destructive_statements("create function f() returns void as $$ drop table x; $$ language sql;").is_empty());
    }

    #[test]
    fn generate_numbers_the_next_file() {
        let d = tmp("gen");
        files(&d, &[("0000_baseline.sql", "select 1;")]);
        let diff = schema::diff(&schema::fixtures::base(), &schema::fixtures::branch());
        let name = generate(&d, "Pinned notes!", &diff).unwrap();
        assert_eq!(name, "0001_pinned_notes.sql");
        let text = std::fs::read_to_string(d.join(&name)).unwrap();
        assert!(text.contains("-- Add table `authors`") && text.contains("CREATE TABLE \"authors\""));
        assert!(generate(&d, "x", &SchemaDiff::default()).is_err());
    }
}
