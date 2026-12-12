//! A local database per workspace, in one private PostgreSQL cluster owned by Studio.
//!
//! **Design.** Robodev's own `robodev dev` runs an embedded Postgres per worktree
//! (`packages/cli/src/dev-postgres.ts`, data in `.robodev/dev/pg`, URL
//! `postgres://robodev:robodev@127.0.0.1:<port>/robodev`, plus a restricted `robodev_app` role).
//! Studio runs *one* private cluster under `<data dir>/backend/pg` (`initdb` + `pg_ctl`, TCP on
//! 127.0.0.1 only, scram password, a free port) and one **database per workspace**:
//! `studio_<project>_<workspace>`. A workspace database is cloned from the base workspace's
//! (`CREATE DATABASE ... TEMPLATE`, a file-level copy, so cheap), kept when the workspace is
//! parked and dropped on Discard. The dev server then runs `robodev dev --database-url
//! "$DATABASE_URL"` (the flag is verified in `packages/cli/src/dev.ts`), which makes Robodev use
//! this database instead of starting its own. Studio never touches any other cluster: it only
//! ever connects to the port of the cluster it started, with the cluster's own password.
//!
//! The database tools are the `psql`, `pg_dump`/`pg_restore`, `initdb` and `pg_ctl` binaries
//! found by `PgTools::find` (PATH, Homebrew, Postgres.app). No client crate: nothing new in the
//! dependency tree.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{BackendError, Result};

// ───────────────────────────── tools ─────────────────────────────

/// Where the PostgreSQL binaries are.
#[derive(Clone, Debug)]
pub struct PgTools {
    pub bin_dir: PathBuf,
}

impl PgTools {
    /// `PYRO_STUDIO_PG_BIN`, PATH, Homebrew (newest `postgresql@N`), Postgres.app.
    pub fn find() -> Option<PgTools> {
        let mut dirs: Vec<PathBuf> = vec![];
        if let Some(d) = std::env::var_os("PYRO_STUDIO_PG_BIN") {
            dirs.push(PathBuf::from(d));
        }
        if let Some(p) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&p));
        }
        for prefix in ["/opt/homebrew/opt", "/usr/local/opt"] {
            if let Ok(rd) = std::fs::read_dir(prefix) {
                let mut found: Vec<(u32, PathBuf)> = rd
                    .flatten()
                    .filter_map(|e| {
                        let n = e.file_name().to_string_lossy().into_owned();
                        let v = n.strip_prefix("postgresql@")?.parse::<u32>().ok()?;
                        Some((v, e.path().join("bin")))
                    })
                    .collect();
                found.sort_by(|a, b| b.0.cmp(&a.0));
                dirs.extend(found.into_iter().map(|(_, p)| p));
            }
        }
        dirs.push(PathBuf::from("/Applications/Postgres.app/Contents/Versions/latest/bin"));
        dirs.into_iter().find(|d| ["initdb", "pg_ctl", "psql", "pg_dump", "pg_restore"].iter().all(|t| d.join(t).is_file())).map(|bin_dir| PgTools { bin_dir })
    }

    pub fn bin(&self, name: &str) -> PathBuf {
        self.bin_dir.join(name)
    }
}

// ───────────────────────────── connections and psql ─────────────────────────────

/// How to reach one database. `read_only` adds server-side read-only settings to the session
/// (on top of whatever the role itself may do).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conn {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub database: String,
    pub sslmode: Option<String>,
    pub read_only: bool,
}

impl Conn {
    /// Parses `postgres://user:pass@host:port/db?sslmode=...`. Credentials go to the child through
    /// the environment, never the command line.
    pub fn from_url(url: &str, read_only: bool) -> Result<Conn> {
        let bad = || BackendError::Invalid("That is not a postgres:// connection string.".into());
        let rest = url.strip_prefix("postgres://").or_else(|| url.strip_prefix("postgresql://")).ok_or_else(bad)?;
        let (authority, tail) = rest.split_once('/').ok_or_else(bad)?;
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (u, h),
            None => ("", authority),
        };
        let (user, password) = match userinfo.split_once(':') {
            Some((u, p)) => (pct_decode(u), Some(pct_decode(p))),
            None => (pct_decode(userinfo), None),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| bad())?),
            None => (hostport.to_string(), 5432),
        };
        let (db, query) = tail.split_once('?').unwrap_or((tail, ""));
        let sslmode = query.split('&').find_map(|kv| kv.strip_prefix("sslmode=")).map(String::from);
        Ok(Conn { host, port, user, password, database: pct_decode(db), sslmode, read_only })
    }

    pub fn url(&self) -> String {
        let auth = match &self.password {
            Some(p) => format!("{}:{}", pct_encode(&self.user), pct_encode(p)),
            None => pct_encode(&self.user),
        };
        let mut u = format!("postgres://{auth}@{}:{}/{}", self.host, self.port, pct_encode(&self.database));
        if let Some(s) = &self.sslmode {
            u.push_str(&format!("?sslmode={s}"));
        }
        u
    }

    pub fn with_database(&self, database: &str) -> Conn {
        Conn { database: database.to_string(), ..self.clone() }
    }
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A double-quoted SQL identifier.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A single-quoted SQL literal (standard-conforming strings).
pub fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Runs `psql` against one connection.
#[derive(Clone, Debug)]
pub struct Psql {
    pub tools: PgTools,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Print nothing but what the script selects, tuples only.
    Plain,
    Csv,
}

impl Psql {
    fn run(&self, conn: &Conn, script: &str, params: &[(&str, &str)], mode: Mode) -> Result<String> {
        let mut cmd = Command::new(self.tools.bin("psql"));
        cmd.args(["-X", "-v", "ON_ERROR_STOP=1"]);
        match mode {
            Mode::Plain => {
                cmd.args(["-q", "-A", "-t"]);
            }
            Mode::Csv => {
                cmd.args(["--csv", "--pset=null=\u{2400}"]);
            }
        }
        for (k, v) in params {
            cmd.arg("-v").arg(format!("{k}={v}"));
        }
        cmd.args(["-f", "-"]);
        cmd.env("PGHOST", &conn.host).env("PGPORT", conn.port.to_string()).env("PGUSER", &conn.user).env("PGDATABASE", &conn.database).env("PGCONNECT_TIMEOUT", "10");
        if let Some(p) = &conn.password {
            cmd.env("PGPASSWORD", p);
        }
        if let Some(s) = &conn.sslmode {
            cmd.env("PGSSLMODE", s);
        }
        if conn.read_only {
            cmd.env("PGOPTIONS", "-c default_transaction_read_only=on -c statement_timeout=30000");
        }
        cmd.env_remove("PGSERVICE").env_remove("PGPASSFILE");
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| BackendError::ToolMissing(format!("psql could not be run: {e}")))?;
        {
            let mut stdin = child.stdin.take().expect("piped");
            // A write error means psql already exited; its stderr says why.
            let _ = stdin.write_all(script.as_bytes());
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(BackendError::Database(clean_error(&String::from_utf8_lossy(&out.stderr))));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs statements; returns what they printed (tuples only).
    pub fn exec(&self, conn: &Conn, sql: &str, params: &[(&str, &str)]) -> Result<String> {
        self.run(conn, sql, params, Mode::Plain)
    }

    /// Runs one SELECT and returns its rows as JSON (`json_agg`), nulls and types kept.
    pub fn query_json(&self, conn: &Conn, select: &str, params: &[(&str, &str)]) -> Result<Value> {
        let sql = format!("SELECT coalesce(json_agg(q), '[]'::json) FROM ({}) q;", select.trim().trim_end_matches(';'));
        let out = self.run(conn, &sql, params, Mode::Plain)?;
        serde_json::from_str(out.trim()).map_err(|e| BackendError::Database(format!("psql printed something that is not JSON: {e}")))
    }

    /// Runs a script and parses its last CSV result (`NULL` is `None`).
    pub fn console(&self, conn: &Conn, sql: &str) -> Result<Console> {
        let out = self.run(conn, sql, &[], Mode::Csv)?;
        Ok(parse_console(&out))
    }
}

/// The result of a console script.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Console {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    /// The command tag (`INSERT 0 1`) when the script printed no table.
    pub tag: Option<String>,
}

fn parse_console(out: &str) -> Console {
    // Transaction control prints bare tags between result sets; they say nothing to a person.
    let cleaned: String = out.lines().filter(|l| !matches!(*l, "BEGIN" | "COMMIT" | "ROLLBACK" | "SET")).map(|l| format!("{l}\n")).collect();
    let records = parse_csv(&cleaned);
    if records.is_empty() {
        return Console::default();
    }
    if records.len() == 1 && records[0].len() == 1 {
        let t = &records[0][0];
        let first = t.split_whitespace().next().unwrap_or("");
        if !first.is_empty() && first.chars().all(|c| c.is_ascii_uppercase()) && t.chars().any(|c| c.is_ascii_digit() || c == ' ') && t.len() < 40 {
            return Console { tag: Some(t.clone()), ..Default::default() };
        }
    }
    let columns = records[0].clone();
    let rows = records[1..].iter().map(|r| r.iter().map(|c| if c == "\u{2400}" { None } else { Some(c.clone()) }).collect()).collect();
    Console { columns, rows, tag: None }
}

/// RFC 4180 records.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut records = vec![];
    let mut rec: Vec<String> = vec![];
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        any = true;
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' => quoted = true,
                ',' => rec.push(std::mem::take(&mut field)),
                '\n' => {
                    rec.push(std::mem::take(&mut field));
                    records.push(std::mem::take(&mut rec));
                    any = false;
                }
                '\r' => {}
                c => field.push(c),
            }
        }
    }
    if any {
        rec.push(field);
        records.push(rec);
    }
    records
}

fn clean_error(stderr: &str) -> String {
    let line = stderr.lines().find(|l| l.contains("ERROR:") || l.contains("FATAL:")).or_else(|| stderr.lines().find(|l| !l.trim().is_empty())).unwrap_or("The database refused the request.");
    let line = line.trim();
    let line = line.strip_prefix("psql: error: ").unwrap_or(line);
    // `psql:<stdin>:3: ERROR:  ...` -> `...`
    match line.split_once("ERROR:") {
        Some((_, rest)) => rest.trim().to_string(),
        None => line.to_string(),
    }
}

// ───────────────────────────── the cluster ─────────────────────────────

/// What Studio remembers about one workspace database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbInfo {
    pub project: String,
    pub workspace: String,
    pub database: String,
    /// The workspace it was cloned from; empty for a base database.
    pub cloned_from: String,
    pub created_at_ms: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Registry {
    databases: Vec<DbInfo>,
}

/// Port and credentials of the running cluster.
#[derive(Clone, Debug)]
pub struct Cluster {
    pub port: u16,
    pub user: String,
    pub password: String,
}

pub struct LocalDb {
    root: PathBuf,
    pub tools: PgTools,
    lock: Mutex<()>,
}

const SUPERUSER: &str = "studio";

/// `studio_<project>_<workspace>`, lower case, `[a-z0-9_]`, at most 63 bytes (a hash tail keeps
/// long names apart).
pub fn database_name(project: &str, workspace: &str) -> String {
    fn clean(s: &str) -> String {
        let mut out: String = s.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        while out.contains("__") {
            out = out.replace("__", "_");
        }
        out.trim_matches('_').to_string()
    }
    let full = format!("studio_{}_{}", clean(project), clean(workspace));
    if full.len() <= 63 {
        return full;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for b in full.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{}_{:08x}", &full[..54], h as u32)
}

impl LocalDb {
    /// `backend_dir` is `<Studio data dir>/backend`.
    pub fn new(backend_dir: &Path, tools: PgTools) -> LocalDb {
        LocalDb { root: backend_dir.to_path_buf(), tools, lock: Mutex::new(()) }
    }

    fn data(&self) -> PathBuf {
        self.root.join("pg")
    }
    fn registry_path(&self) -> PathBuf {
        self.root.join("databases.json")
    }

    pub fn psql(&self) -> Psql {
        Psql { tools: self.tools.clone() }
    }

    fn load(&self) -> Registry {
        std::fs::read(self.registry_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn save(&self, r: &Registry) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::write(self.registry_path(), serde_json::to_vec_pretty(r).map_err(|e| BackendError::Io(e.to_string()))?)?;
        Ok(())
    }

    fn tool(&self, name: &str, args: &[&str]) -> Result<std::process::Output> {
        Command::new(self.tools.bin(name)).args(args).stdin(Stdio::null()).output().map_err(|e| BackendError::ToolMissing(format!("{name} could not be run: {e}")))
    }

    fn password(&self) -> Result<String> {
        let p = self.root.join("pg-password");
        if let Ok(s) = std::fs::read_to_string(&p) {
            return Ok(s.trim().to_string());
        }
        let mut buf = [0u8; 18];
        std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf))?;
        let pw: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        std::fs::create_dir_all(&self.root)?;
        std::fs::write(&p, &pw)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(pw)
    }

    /// The port of the running cluster (`postmaster.pid`, line 4), if it runs.
    fn running_port(&self) -> Option<u16> {
        let out = self.tool("pg_ctl", &["status", "-D", self.data().to_str()?]).ok()?;
        if !out.status.success() {
            return None;
        }
        let pid = std::fs::read_to_string(self.data().join("postmaster.pid")).ok()?;
        pid.lines().nth(3)?.trim().parse().ok()
    }

    /// Starts the cluster (creating it the first time) unless it runs. Idempotent.
    pub fn ensure_started(&self) -> Result<Cluster> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let password = self.password()?;
        if let Some(port) = self.running_port() {
            return Ok(Cluster { port, user: SUPERUSER.into(), password });
        }
        let data = self.data();
        std::fs::create_dir_all(&self.root)?;
        if !data.join("PG_VERSION").is_file() {
            let pwfile = self.root.join("pg-pwfile");
            std::fs::write(&pwfile, &password)?;
            let out = self.tool("initdb", &["-D", data.to_str().unwrap_or(""), "-U", SUPERUSER, "--auth=scram-sha-256", "--pwfile", pwfile.to_str().unwrap_or(""), "-E", "UTF8", "--no-locale"])?;
            let _ = std::fs::remove_file(&pwfile);
            if !out.status.success() {
                return Err(BackendError::Database(format!("initdb failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
            }
            let mut conf = std::fs::OpenOptions::new().append(true).open(data.join("postgresql.conf"))?;
            // Loopback only, no unix socket (paths are length-limited and shared), and speed over
            // durability: these are throw-away development databases.
            writeln!(conf, "\nlisten_addresses = '127.0.0.1'\nunix_socket_directories = ''\nfsync = off\nsynchronous_commit = off\nfull_page_writes = off\ndynamic_shared_memory_type = mmap\nmax_connections = 60\nshared_buffers = 64MB")?;
        }
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let log = self.root.join("pg.log");
        let out = self.tool("pg_ctl", &["-D", data.to_str().unwrap_or(""), "-l", log.to_str().unwrap_or(""), "-w", "-t", "60", "-o", &format!("-p {port}"), "start"])?;
        if !out.status.success() {
            let tail: Vec<String> = std::fs::read_to_string(&log).unwrap_or_default().lines().rev().take(8).map(String::from).collect();
            return Err(BackendError::Database(format!("The local database did not start: {} {}", String::from_utf8_lossy(&out.stderr).trim(), tail.into_iter().rev().collect::<Vec<_>>().join(" | "))));
        }
        Ok(Cluster { port, user: SUPERUSER.into(), password })
    }

    pub fn is_running(&self) -> bool {
        self.running_port().is_some()
    }

    /// Stops the cluster. Databases stay on disk.
    pub fn stop(&self) -> Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.running_port().is_none() {
            return Ok(());
        }
        let out = self.tool("pg_ctl", &["-D", self.data().to_str().unwrap_or(""), "-m", "fast", "-w", "-t", "60", "stop"])?;
        if !out.status.success() {
            return Err(BackendError::Database(format!("The local database did not stop: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(())
    }

    fn admin(&self, c: &Cluster) -> Conn {
        Conn { host: "127.0.0.1".into(), port: c.port, user: c.user.clone(), password: Some(c.password.clone()), database: "postgres".into(), sslmode: None, read_only: false }
    }

    /// The connection to one database of the cluster (starts it if needed).
    pub fn conn(&self, database: &str) -> Result<Conn> {
        let c = self.ensure_started()?;
        Ok(self.admin(&c).with_database(database))
    }

    /// The `DATABASE_URL` for a workspace's dev server.
    pub fn url(&self, project: &str, workspace: &str) -> Result<String> {
        Ok(self.conn(&database_name(project, workspace))?.url())
    }

    pub fn database_exists(&self, database: &str) -> Result<bool> {
        let c = self.ensure_started()?;
        let out = self.psql().exec(&self.admin(&c), "SELECT 1 FROM pg_database WHERE datname = :'n';", &[("n", database)])?;
        Ok(out.trim() == "1")
    }

    pub fn list(&self, project: &str) -> Vec<DbInfo> {
        self.load().databases.into_iter().filter(|d| d.project == project).collect()
    }

    pub fn info(&self, project: &str, workspace: &str) -> Option<DbInfo> {
        self.load().databases.into_iter().find(|d| d.project == project && d.workspace == workspace)
    }

    fn register(&self, info: DbInfo) -> Result<()> {
        let mut r = self.load();
        r.databases.retain(|d| !(d.project == info.project && d.workspace == info.workspace));
        r.databases.push(info);
        self.save(&r)
    }

    /// The base workspace's database: created empty when missing (callers apply the base's
    /// migrations to it, or let the dev server sync `database.ts`).
    pub fn ensure_base(&self, project: &str, base_workspace: &str) -> Result<DbInfo> {
        self.create_database(project, base_workspace, None)
    }

    /// A workspace's database: cloned from the base's when missing. Returns it as it is when it
    /// exists (Resume after Park).
    pub fn ensure_workspace(&self, project: &str, workspace: &str, base_workspace: &str) -> Result<DbInfo> {
        self.create_database(project, workspace, Some(base_workspace))
    }

    fn create_database(&self, project: &str, workspace: &str, from: Option<&str>) -> Result<DbInfo> {
        let name = database_name(project, workspace);
        let cluster = self.ensure_started()?;
        let admin = self.admin(&cluster);
        let psql = self.psql();
        if self.database_exists(&name)? {
            if let Some(i) = self.info(project, workspace) {
                return Ok(i);
            }
        } else if let Some(base_ws) = from.filter(|b| *b != workspace) {
            let base = database_name(project, base_ws);
            if !self.database_exists(&base)? {
                self.create_database(project, base_ws, None)?;
            }
            let sql = format!("CREATE DATABASE {} TEMPLATE {};", quote_ident(&name), quote_ident(&base));
            match psql.exec(&admin, &sql, &[]) {
                Ok(_) => {}
                Err(BackendError::Database(m)) if m.contains("being accessed by other users") => {
                    // The base's dev server holds connections open: copy through a dump instead.
                    psql.exec(&admin, &format!("CREATE DATABASE {};", quote_ident(&name)), &[])?;
                    if let Err(e) = self.dump_restore(&cluster, &base, &name) {
                        let _ = psql.exec(&admin, &format!("DROP DATABASE IF EXISTS {} WITH (FORCE);", quote_ident(&name)), &[]);
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            }
        } else {
            psql.exec(&admin, &format!("CREATE DATABASE {};", quote_ident(&name)), &[])?;
        }
        let info = DbInfo { project: project.into(), workspace: workspace.into(), database: name, cloned_from: from.filter(|b| *b != workspace).unwrap_or("").into(), created_at_ms: super::now_ms() };
        self.register(info.clone())?;
        Ok(info)
    }

    fn dump_restore(&self, c: &Cluster, from: &str, into: &str) -> Result<()> {
        let file = self.root.join(format!("dump-{}.pgdump", std::process::id()));
        let env = |cmd: &mut Command| {
            cmd.env("PGPASSWORD", &c.password).env("PGHOST", "127.0.0.1").env("PGPORT", c.port.to_string()).env("PGUSER", &c.user);
        };
        let mut dump = Command::new(self.tools.bin("pg_dump"));
        env(&mut dump);
        let out = dump.args(["-Fc", "-f", file.to_str().unwrap_or(""), from]).output()?;
        if !out.status.success() {
            return Err(BackendError::Database(format!("pg_dump failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        let mut restore = Command::new(self.tools.bin("pg_restore"));
        env(&mut restore);
        let out = restore.args(["--no-owner", "-d", into, file.to_str().unwrap_or("")]).output()?;
        let _ = std::fs::remove_file(&file);
        if !out.status.success() {
            return Err(BackendError::Database(format!("pg_restore failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(())
    }

    /// Drops a workspace's database (Discard). Open connections are closed. Base databases are
    /// refused here: removing a project's databases goes through `drop_project`.
    pub fn drop_workspace(&self, project: &str, workspace: &str) -> Result<bool> {
        let name = database_name(project, workspace);
        let cluster = self.ensure_started()?;
        let existed = self.database_exists(&name)?;
        if existed {
            self.psql().exec(&self.admin(&cluster), &format!("DROP DATABASE {} WITH (FORCE);", quote_ident(&name)), &[])?;
        }
        let mut r = self.load();
        let before = r.databases.len();
        r.databases.retain(|d| !(d.project == project && d.workspace == workspace));
        if r.databases.len() != before {
            self.save(&r)?;
        }
        Ok(existed)
    }

    /// Rebuilds a workspace database from the base's current one (the honest "rollback": Robodev
    /// migrations only move forward, so undoing one means starting from base again).
    pub fn reset_workspace(&self, project: &str, workspace: &str, base_workspace: &str) -> Result<DbInfo> {
        self.drop_workspace(project, workspace)?;
        self.ensure_workspace(project, workspace, base_workspace)
    }

    /// Every database this registry knows, by project, for the Overview.
    pub fn all(&self) -> BTreeMap<String, Vec<DbInfo>> {
        let mut m: BTreeMap<String, Vec<DbInfo>> = BTreeMap::new();
        for d in self.load().databases {
            m.entry(d.project.clone()).or_default().push(d);
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_and_short() {
        assert_eq!(database_name("prj_Demo", "acme-151"), "studio_prj_demo_acme_151");
        let long = database_name(&"p".repeat(50), &"w".repeat(50));
        assert!(long.len() <= 63);
        assert_ne!(long, database_name(&"p".repeat(50), &format!("{}x", "w".repeat(50))));
        assert_eq!(database_name("a", "x\"; drop"), "studio_a_x_drop");
    }

    #[test]
    fn connection_strings_round_trip() {
        let c = Conn::from_url("postgres://u%40x:p%3Aw@db.example.com:6543/app?sslmode=require", true).unwrap();
        assert_eq!((c.user.as_str(), c.password.as_deref(), c.port, c.database.as_str()), ("u@x", Some("p:w"), 6543, "app"));
        assert_eq!(c.sslmode.as_deref(), Some("require"));
        assert_eq!(Conn::from_url(&c.url(), true).unwrap(), c);
        assert!(Conn::from_url("mysql://x/y", false).is_err());
    }

    #[test]
    fn csv_and_tags() {
        let c = parse_console("a,b\n1,\"x,\"\"y\"\"\nz\"\n2,\u{2400}\n");
        assert_eq!(c.columns, vec!["a", "b"]);
        assert_eq!(c.rows[0], vec![Some("1".into()), Some("x,\"y\"\nz".into())]);
        assert_eq!(c.rows[1], vec![Some("2".into()), None]);
        assert_eq!(parse_console("INSERT 0 1\n").tag.as_deref(), Some("INSERT 0 1"));
        assert_eq!(parse_console("").columns.len(), 0);
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_literal("o'k"), "'o''k'");
    }
}
