//! A fake Robodev API server: real TCP and real HTTP on 127.0.0.1, realistic data in the shapes of
//! `api.rs`, bearer-token auth, and a request log so tests can assert what was (not) called.
//! Every Backend test talks to this and never to the real service.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

pub const TOKEN: &str = "fake-token";

pub struct FakeState {
    pub projects: Vec<Value>,
    pub environments: Vec<Value>,
    /// Applied migration names per environment id.
    pub applied: Vec<(String, Vec<String>)>,
    pub last_failure: Option<(String, Value)>,
    /// Connection string handed out for `read_only=true`, per environment id.
    pub connections: Vec<(String, String)>,
    /// Make the preview `pr-N` report `provisioning` for this many environment reads.
    pub provisioning_polls: u32,
    pub previews_enabled: bool,
    pub request_logs: Vec<Value>,
    pub job_logs: Vec<Value>,
    pub deploys: Vec<Value>,
    pub backups: Vec<Value>,
    pub requests: Vec<(String, String)>,
    pub served_secret_values: bool,
}

impl FakeState {
    fn new(url: &str) -> FakeState {
        let env = |id: &str, name: &str, default: bool, kind: &str, preview: Value| {
            json!({ "id": id, "name": name, "kind": kind, "isDefault": default, "url": format!("https://{name}.acme.example"),
                "branch": if default { json!("main") } else { json!(null) }, "createdAt": "2026-11-01T09:00:00Z", "copiedFrom": null,
                "lastDeploy": { "at": "2026-12-10T12:00:00Z", "status": "succeeded" }, "databases": ["app"], "preview": preview })
        };
        FakeState {
            projects: vec![json!({ "id": "prj_demo", "name": "Acme", "apiUrl": url }), json!({ "id": "prj_other", "name": "Other", "apiUrl": url })],
            environments: vec![env("prj_demo", "production", true, "standard", Value::Null), env("prj_demo_staging", "staging", false, "standard", Value::Null)],
            applied: vec![("prj_demo".into(), vec!["0000_baseline.sql".into()]), ("prj_demo_staging".into(), vec!["0000_baseline.sql".into()])],
            last_failure: None,
            connections: vec![],
            provisioning_polls: 0,
            previews_enabled: true,
            request_logs: vec![
                json!({ "id": "r1", "method": "GET", "path": "/api/notes", "status": 200, "durationMs": 8.2, "at": "2026-12-12T10:00:01Z" }),
                json!({ "id": "r2", "method": "POST", "path": "/api/notes", "status": 500, "durationMs": 31.0, "at": "2026-12-12T10:00:05Z", "errorMessage": "null value in column \"text\"", "console": ["Error: insert failed"] }),
                json!({ "id": "r3", "method": "GET", "path": "/api/missing", "status": 404, "durationMs": 1.0, "at": "2026-12-12T10:00:09Z" }),
            ],
            job_logs: vec![json!({ "id": "j1", "at": "2026-12-12T10:00:03Z", "jobId": "job_1", "jobName": "record", "jobStatus": "succeeded", "durationMs": 12.0, "lines": ["wrote label"] })],
            deploys: vec![json!({ "id": "d1", "status": "succeeded", "at": "2026-12-10T12:00:00Z", "branch": "main", "commit": "abc1234", "lines": ["Applying 1 migration:", "  0000_baseline.sql"] })],
            backups: vec![json!({ "id": "bkp_1", "status": "succeeded", "trigger": "nightly", "startedAt": "2026-12-12T02:00:00Z", "finishedAt": "2026-12-12T02:01:00Z", "sizeBytes": 48200, "summary": { "databases": [{ "name": "app", "bytes": 48200 }] }, "errorCode": null, "error": null })],
            requests: vec![],
            served_secret_values: true,
        }
    }
}

pub struct FakeRobodev {
    pub url: String,
    pub state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
    port: u16,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FakeRobodev {
    pub fn start() -> FakeRobodev {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let url = format!("http://127.0.0.1:{port}");
        let state = Arc::new(Mutex::new(FakeState::new(&url)));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, flag) = (state.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(c) = conn {
                    let s = s.clone();
                    std::thread::spawn(move || serve(c, &s));
                }
            }
        });
        FakeRobodev { url, state, stop, port, handle: Some(handle) }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut FakeState) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    /// `(method, path)` of every request so far.
    pub fn requests(&self) -> Vec<(String, String)> {
        self.with(|s| s.requests.clone())
    }

    /// Adds the preview the pull request's workflow would create.
    pub fn add_preview(&self, pr: u64, status: &str) {
        self.with(|s| {
            let id = format!("prj_demo_pr{pr}");
            s.environments.push(json!({ "id": id, "name": format!("pr-{pr}"), "kind": "preview", "isDefault": false, "url": format!("https://pr-{pr}.acme.example"),
                "branch": null, "createdAt": "2026-12-12T09:00:00Z", "copiedFrom": "staging", "lastDeploy": null, "databases": ["app"],
                "preview": { "pullRequest": pr, "branch": "studio/acme-151", "source": "staging", "status": status, "error": null, "ttlDays": 7, "expiresAt": "2026-12-19T09:00:00Z" } }));
            s.applied.push((id, vec!["0000_baseline.sql".into()]));
        });
    }
}

impl Drop for FakeRobodev {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve(mut c: TcpStream, state: &Arc<Mutex<FakeState>>) {
    let mut buf = vec![];
    let mut tmp = [0u8; 4096];
    let (head_end, content_len) = loop {
        let Ok(n) = c.read(&mut tmp) else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
            let cl = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
            break (p + 4, cl);
        }
    };
    while buf.len() < head_end + content_len {
        let Ok(n) = c.read(&mut tmp) else { return };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let body = String::from_utf8_lossy(&buf[head_end..]).into_owned();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let auth = lines.find_map(|l| l.to_lowercase().strip_prefix("authorization:").map(|v| v.trim().to_string()));
    let (status, payload) = {
        let mut s = state.lock().unwrap();
        s.requests.push((method.clone(), target.clone()));
        if auth.as_deref() != Some(&format!("bearer {TOKEN}")) {
            (401, json!({ "error": "unauthorized", "message": "Sign in." }))
        } else {
            route(&mut s, &method, &target, &body)
        }
    };
    let text = payload.to_string();
    let reason = match status {
        200 => "OK",
        201 => "Created",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let _ = write!(c, "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
}

fn route(s: &mut FakeState, method: &str, target: &str, body: &str) -> (u16, Value) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let q = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}=")));
    match (method, seg.as_slice()) {
        ("GET", ["v1", "projects"]) => (200, json!({ "projects": s.projects })),
        ("POST", ["v1", "projects"]) => {
            let name = body["name"].as_str().unwrap_or("untitled");
            let p = json!({ "id": format!("prj_{}", name.to_lowercase()), "name": name, "apiUrl": "https://fake" });
            s.projects.push(p.clone());
            (201, p)
        }
        ("GET", ["v1", "projects", _, "environments"]) => {
            if s.provisioning_polls > 0 {
                s.provisioning_polls -= 1;
                if s.provisioning_polls == 0 {
                    for e in s.environments.iter_mut().filter(|e| e["kind"] == "preview") {
                        e["preview"]["status"] = json!("ready");
                    }
                }
            }
            (
                200,
                json!({ "environments": s.environments, "limit": 5, "previewLimit": 10, "previewsAvailable": true,
                    "repository": { "linked": true, "branchDeploys": "ready", "previewCleanup": "ready",
                        "previews": { "enabled": s.previews_enabled, "from": "staging", "trigger": "all", "label": "", "ttlDays": 7, "workflow": "committed" } } }),
            )
        }
        ("POST", ["v1", "projects", _, "environments", "previews"]) => {
            let pr = body["pullRequest"].as_u64().unwrap_or(0);
            let name = format!("pr-{pr}");
            if let Some(e) = s.environments.iter().find(|e| e["name"] == name.as_str()) {
                return (200, json!({ "created": false, "environment": e, "warnings": [] }));
            }
            let id = format!("prj_demo_pr{pr}");
            let env = json!({ "id": id, "name": name, "kind": "preview", "isDefault": false, "url": format!("https://pr-{pr}.acme.example"), "branch": null, "createdAt": "2026-12-12T09:00:00Z",
                "copiedFrom": body["from"], "lastDeploy": null, "databases": ["app"],
                "preview": { "pullRequest": pr, "branch": body["branch"], "source": body["from"], "status": "ready", "error": null, "ttlDays": 7, "expiresAt": "2026-12-19T09:00:00Z" } });
            s.environments.push(env.clone());
            s.applied.push((id, vec!["0000_baseline.sql".into()]));
            (201, json!({ "created": true, "environment": env, "warnings": [] }))
        }
        ("GET", ["v1", "projects", id, "migrations"]) => {
            let applied: Vec<Value> = s.applied.iter().find(|(i, _)| i == id).map(|(_, v)| v.iter().map(|n| json!({ "name": n, "appliedAt": "2026-12-01T00:00:00Z" })).collect()).unwrap_or_default();
            let failure = s.last_failure.as_ref().filter(|(i, _)| i == id).map(|(_, f)| f.clone()).unwrap_or(Value::Null);
            (200, json!({ "enabled": true, "enabledAt": "2026-11-20T00:00:00Z", "applied": applied, "lastFailure": failure }))
        }
        ("GET", ["v1", "projects", id, "database", "connection"]) => match s.connections.iter().find(|(i, _)| i == id) {
            Some((_, url)) => (200, json!({ "connectionString": url, "databasePageUrl": "https://fake/db", "databaseName": "app", "environment": id, "access": if q("read_only") == Some("true") { "read_only" } else { "read_write" } })),
            None => (404, json!({ "error": "not_found", "message": "No database for that environment." })),
        },
        ("GET", ["v1", "projects", _, "logs"]) => {
            let mut rows = s.request_logs.clone();
            if let Some(f) = q("status") {
                let p = f.chars().next().unwrap_or('2').to_digit(10).unwrap_or(2) as u64;
                rows.retain(|r| r["status"].as_u64().map(|x| x / 100 == p).unwrap_or(false));
            }
            (200, json!({ "logs": rows }))
        }
        ("GET", ["v1", "projects", _, "handler-logs"]) => (200, json!({ "logs": s.job_logs })),
        ("GET", ["v1", "projects", _, "deploy-logs"]) => (200, json!({ "logs": s.deploys })),
        ("GET", ["v1", "projects", _, "secrets"]) => {
            let v = if s.served_secret_values { json!([{ "name": "STRIPE_KEY", "value": "sk_live_SHOULD_NEVER_SHOW", "updatedAt": "2026-11-02T00:00:00Z" }, { "name": "SENTRY_DSN", "value": "https://x@y", "updatedAt": null }]) } else { json!([]) };
            (200, json!({ "secrets": v }))
        }
        ("GET", ["v1", "projects", _, "backups"]) => (200, json!({ "configured": true, "health": "ok", "lastSuccessAt": "2026-12-12T02:01:00Z", "backups": s.backups })),
        ("POST", ["v1", "projects", _, "backups", id, "restore"]) => (201, json!({ "restore": { "id": "rst_1", "status": "queued", "step": "queued", "name": body["name"], "targetProjectId": null, "targetProjectUrl": null, "errorCode": null, "error": null, "backup": id } })),
        _ => (404, json!({ "error": "not_found", "message": format!("No route {method} {path}") })),
    }
}
