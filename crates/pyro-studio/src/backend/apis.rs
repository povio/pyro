//! The catalogue of a project's endpoints and "Try it" against the workspace's local server.
//!
//! Verified from the SDK and the parity fixture (`packages/sdk/src/api.ts`,
//! `parity/fixture/robodev/api/*`): a file `api/<path>.ts` exports `get`, `post`, `put`, `patch`
//! and `del` (or `delete`), each `defineApi({ auth?, query?, body?, response?, handler })`; the
//! route is `/api/<path>` with `[id]` as `:id` and `index` dropped; `auth` defaults to `false`
//! (public), `"required"` means Robodev Auth. Input and output schemas are the zod expressions in
//! the source (shown as text: Studio does not evaluate TypeScript). Tables a route touches are the
//! `pgTable` exports of `database.ts` that its source mentions. Jobs, sockets and MCP tools are
//! listed by file.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::Transport;
use super::project::RobodevProject;
use super::{BackendError, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub method: String,
    /// `/api/notes/:id`
    pub path: String,
    /// `false`/`public`, `required`, or the source text of anything else.
    pub auth: String,
    /// The zod source of `query`, `body` and `response`, when declared.
    pub query_schema: Option<String>,
    pub body_schema: Option<String>,
    pub response_schema: Option<String>,
    pub tables: Vec<String>,
    /// File relative to the project root, and the 1-based line of the export.
    pub file: String,
    pub line: u32,
    /// The comment above the file, if any (`/** GET /api/notes ... */`).
    pub summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalogue {
    pub endpoints: Vec<Endpoint>,
    pub jobs: Vec<String>,
    pub sockets: Vec<String>,
    pub mcp_tools: Vec<String>,
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        v.sort();
        for p in v {
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().map(|e| e == "ts").unwrap_or(false) && !p.to_string_lossy().ends_with(".test.ts") {
                out.push(p);
            }
        }
    }
}

/// `notes/[id].ts` under `api/` -> `/api/notes/:id`.
pub fn route_of(api_dir: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(api_dir).unwrap_or(file).with_extension("");
    let mut segs: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if segs.last().map(|s| s == "index").unwrap_or(false) {
        segs.pop();
    }
    let segs: Vec<String> = segs.into_iter().map(|s| if s.starts_with('[') && s.ends_with(']') { format!(":{}", s.trim_matches(|c| c == '[' || c == ']').trim_start_matches("...")) } else { s }).collect();
    format!("/api/{}", segs.join("/")).trim_end_matches('/').to_string()
}

/// The text from `start` (an opening bracket) to its matching close, strings skipped.
fn balanced(s: &str, start: usize) -> Option<&str> {
    let b = s.as_bytes();
    let (mut depth, mut i, mut quote) = (0i32, start, 0u8);
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else {
            match c {
                b'"' | b'\'' | b'`' => quote = c,
                b'(' | b'{' | b'[' => depth += 1,
                b')' | b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&s[start..=i]);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// The value of `key:` at the top level of a `defineApi({ ... })` argument: up to the next
/// top-level comma.
fn top_level_value(obj: &str, key: &str) -> Option<String> {
    let inner = &obj[1..obj.len().saturating_sub(1)];
    let b = inner.as_bytes();
    let (mut depth, mut i, mut quote) = (0i32, 0usize, 0u8);
    let mut seg_start = 0;
    let mut segs: Vec<&str> = vec![];
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else {
            match c {
                b'"' | b'\'' | b'`' => quote = c,
                b'(' | b'{' | b'[' => depth += 1,
                b')' | b'}' | b']' => depth -= 1,
                b',' if depth == 0 => {
                    segs.push(&inner[seg_start..i]);
                    seg_start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    segs.push(&inner[seg_start..]);
    for seg in segs {
        let t = seg.trim();
        if let Some(rest) = t.strip_prefix(key) {
            if let Some(v) = rest.trim_start().strip_prefix(':') {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn export_names(project: &RobodevProject) -> Vec<(String, String)> {
    // `export const notes = pgTable("notes"` -> ("notes", "notes"); `jobRuns` -> "job_runs".
    let src = std::fs::read_to_string(project.backend_dir.join("database.ts")).unwrap_or_default();
    let mut out = vec![];
    for line in src.lines() {
        if let Some(rest) = line.trim().strip_prefix("export const ") {
            if let Some((ident, tail)) = rest.split_once('=') {
                if let Some(i) = tail.find("pgTable(") {
                    let after = tail[i + 8..].trim_start();
                    if let Some(q) = after.chars().next().filter(|c| matches!(c, '"' | '\'' | '`')) {
                        if let Some(end) = after[1..].find(q) {
                            out.push((ident.trim().to_string(), after[1..1 + end].to_string()));
                        }
                    }
                }
            }
        }
    }
    out
}

fn mentions(src: &str, ident: &str) -> bool {
    let mut start = 0;
    while let Some(i) = src[start..].find(ident) {
        let (a, b) = (start + i, start + i + ident.len());
        let ok = |c: Option<char>| c.map(|c| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(true);
        if ok(src[..a].chars().next_back()) && ok(src[b..].chars().next()) {
            return true;
        }
        start = b;
    }
    false
}

/// Reads the endpoints, jobs, sockets and MCP tools of the project.
pub fn catalogue(project: &RobodevProject) -> Catalogue {
    let tables = export_names(project);
    let mut endpoints = vec![];
    if let Some(api_dir) = &project.api_dir {
        let mut files = vec![];
        walk(api_dir, &mut files);
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap_or_default();
            let route = route_of(api_dir, &f);
            let rel = f.strip_prefix(&project.root).unwrap_or(&f).to_string_lossy().into_owned();
            let summary = src.trim_start().strip_prefix("/**").and_then(|r| r.split("*/").next()).map(|c| c.trim().trim_start_matches('*').trim().to_string()).filter(|s| !s.is_empty());
            for (name, method) in [("get", "GET"), ("post", "POST"), ("put", "PUT"), ("patch", "PATCH"), ("del", "DELETE"), ("delete", "DELETE")] {
                let needle = format!("export const {name} = defineApi(");
                let Some(at) = src.find(&needle) else { continue };
                let open = at + needle.len() - 1;
                let Some(call) = balanced(&src, open) else { continue };
                let obj = call.trim_start_matches('(').trim_end_matches(')').trim();
                let obj_start = call.find('{');
                let (auth, q, b, r) = match obj_start.and_then(|i| balanced(call, i)) {
                    Some(o) => (top_level_value(o, "auth"), top_level_value(o, "query"), top_level_value(o, "body"), top_level_value(o, "response")),
                    None => (None, None, None, None),
                };
                let _ = obj;
                let touched: Vec<String> = tables.iter().filter(|(ident, _)| mentions(call, ident)).map(|(_, t)| t.clone()).collect();
                endpoints.push(Endpoint {
                    method: method.into(),
                    path: route.clone(),
                    auth: match auth.as_deref() {
                        None | Some("false") => "public".into(),
                        Some("\"required\"") | Some("'required'") => "required".into(),
                        Some(other) => other.to_string(),
                    },
                    query_schema: q,
                    body_schema: b,
                    response_schema: r,
                    tables: touched,
                    file: rel.clone(),
                    line: src[..at].matches('\n').count() as u32 + 1,
                    summary: summary.clone(),
                });
            }
        }
    }
    endpoints.sort_by(|a, b| (&a.path, &a.method).cmp(&(&b.path, &b.method)));
    let names = |dir: &Option<PathBuf>| {
        let mut v = vec![];
        if let Some(d) = dir {
            walk(d, &mut v);
        }
        v.iter().map(|p| p.strip_prefix(d_or(dir)).unwrap_or(p).with_extension("").to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    Catalogue { endpoints, jobs: names(&project.jobs_dir), sockets: names(&project.sockets_dir), mcp_tools: names(&project.mcp_dir) }
}

fn d_or(d: &Option<PathBuf>) -> &Path {
    d.as_deref().unwrap_or(Path::new(""))
}

// ───────────────────────────── try it ─────────────────────────────

/// A saved request (`.pyro-studio/requests/<name>.json`, committed with the branch).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRequest {
    pub name: String,
    pub method: String,
    /// Path with `:params` filled in, and the query string if any: `/api/notes/42?x=1`.
    pub path: String,
    pub body: Option<Value>,
}

fn requests_dir(root: &Path) -> PathBuf {
    root.join(".pyro-studio").join("requests")
}

fn file_name(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

pub fn save_request(root: &Path, req: &SavedRequest) -> Result<()> {
    let n = file_name(&req.name);
    if n.is_empty() {
        return Err(BackendError::Invalid("Name the request.".into()));
    }
    std::fs::create_dir_all(requests_dir(root))?;
    std::fs::write(requests_dir(root).join(format!("{n}.json")), serde_json::to_string_pretty(req).map_err(|e| BackendError::Io(e.to_string()))? + "\n")?;
    Ok(())
}

pub fn list_requests(root: &Path) -> Vec<SavedRequest> {
    let mut v: Vec<SavedRequest> = std::fs::read_dir(requests_dir(root)).into_iter().flatten().flatten().filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()).collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

pub fn delete_request(root: &Path, name: &str) -> Result<bool> {
    let p = requests_dir(root).join(format!("{}.json", file_name(name)));
    if p.is_file() {
        std::fs::remove_file(p)?;
        return Ok(true);
    }
    Ok(false)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TryResult {
    pub status: u16,
    pub body: String,
    pub elapsed_ms: u64,
}

/// Sends the request to the **workspace's local server** (`base_url` like `http://localhost:5173`).
/// Only loopback addresses are accepted: Try it never reaches a hosted environment.
pub fn try_it(transport: &dyn Transport, base_url: &str, method: &str, path: &str, body: Option<&Value>) -> Result<TryResult> {
    let host = base_url.trim_start_matches("http://").trim_start_matches("https://").split(['/', ':']).next().unwrap_or("");
    let local = host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host.ends_with(".localhost");
    if !local {
        return Err(BackendError::ReadOnly("Try it only talks to this workspace's local server, never to a hosted environment.".into()));
    }
    if !path.starts_with('/') {
        return Err(BackendError::Invalid("The path starts with /.".into()));
    }
    let t0 = std::time::Instant::now();
    let url = format!("{}{}", base_url.trim_end_matches('/'), path);
    let res = transport.send(&method.to_uppercase(), &url, None, body.map(|b| b.to_string()).as_deref())?;
    Ok(TryResult { status: res.status, body: res.body, elapsed_ms: t0.elapsed().as_millis() as u64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-apis-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn routes() {
        let api = Path::new("/p/robodev/api");
        assert_eq!(route_of(api, &api.join("notes.ts")), "/api/notes");
        assert_eq!(route_of(api, &api.join("notes/[id].ts")), "/api/notes/:id");
        assert_eq!(route_of(api, &api.join("index.ts")), "/api");
        assert_eq!(route_of(api, &api.join("a/index.ts")), "/api/a");
    }

    #[test]
    fn catalogue_of_the_fixture_project() {
        let d = tmp("cat");
        crate::backend::project::fixtures::robodev_repo(&d);
        let p = crate::backend::project::detect(&d).unwrap();
        let c = catalogue(&p);
        let find = |m: &str, path: &str| c.endpoints.iter().find(|e| e.method == m && e.path == path).unwrap_or_else(|| panic!("{m} {path} in {:?}", c.endpoints.iter().map(|e| (&e.method, &e.path)).collect::<Vec<_>>()));
        let post = find("POST", "/api/notes");
        assert_eq!(post.tables, vec!["notes"]);
        assert!(post.body_schema.as_deref().unwrap().starts_with("z.object({ text: z.string().min(1).max(500) })"));
        assert_eq!(post.auth, "public");
        assert_eq!(post.summary.as_deref(), Some("GET /api/notes, POST /api/notes"));
        assert_eq!(find("DELETE", "/api/notes/:id").tables, vec!["notes"]);
        assert_eq!(find("GET", "/api/health").response_schema.as_deref(), Some("z.object({ ok: z.literal(true) })"));
        assert!(find("GET", "/api/echo").query_schema.is_some());
        assert_eq!(c.jobs, vec!["record"]);
        assert!(c.sockets.is_empty());
        assert_eq!(find("POST", "/api/notes").line, 12);
    }

    #[test]
    fn saved_requests_round_trip_and_try_it_stays_local() {
        let d = tmp("req");
        save_request(&d, &SavedRequest { name: "Add a note".into(), method: "POST".into(), path: "/api/notes".into(), body: Some(serde_json::json!({"text": "hi"})) }).unwrap();
        assert!(d.join(".pyro-studio/requests/add-a-note.json").is_file());
        assert_eq!(list_requests(&d)[0].name, "Add a note");
        assert!(delete_request(&d, "Add a note").unwrap());
        assert!(list_requests(&d).is_empty());
        struct Never;
        impl Transport for Never {
            fn send(&self, _: &str, _: &str, _: Option<&str>, _: Option<&str>) -> Result<super::super::client::HttpResponse> {
                panic!("must not be called")
            }
        }
        assert!(matches!(try_it(&Never, "https://acme.robodev.povio.dev", "GET", "/api/notes", None), Err(BackendError::ReadOnly(_))));
    }
}
