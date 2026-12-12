//! The HTTP client for Robodev's `/v1` API: a transport (curl, so no new crate), a token source
//! (a callback from the host, or the CLI's credential file, read-only), and `RobodevClient`,
//! which implements `RobodevApi`.
//!
//! Auth is verified from `packages/cli/src/{config,api}.ts`: `Authorization: Bearer <accessToken>`
//! with the token in `~/.robodev/credentials.json` (`{accessToken, refreshToken}`, written by
//! `robodev auth`). Studio never refreshes or writes that file; on a 401 it says to sign in again.
//! The default base URL is `https://robodev.povio.dev` (`PROD_URL`), overridden by the link
//! file's `apiUrl`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::api::*;
use super::{BackendError, Result};

pub const DEFAULT_API_URL: &str = "https://robodev.povio.dev";

/// A response before interpretation.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Sends one request. `token` is the bearer token, if any.
pub trait Transport: Send + Sync {
    fn send(&self, method: &str, url: &str, token: Option<&str>, body: Option<&str>) -> Result<HttpResponse>;
}

/// Where the bearer token comes from. The Swift app owns sign-in and implements this.
pub trait TokenSource: Send + Sync {
    fn token(&self) -> Option<String>;
}

/// A fixed token (tests, hosts that hold it themselves).
pub struct StaticToken(pub Option<String>);
impl TokenSource for StaticToken {
    fn token(&self) -> Option<String> {
        self.0.clone()
    }
}

/// `~/.robodev/credentials.json`, read on every call so a `robodev auth` in a terminal is seen.
pub struct CredentialsFile(pub PathBuf);

impl CredentialsFile {
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".robodev").join("credentials.json"))
    }
    pub fn at_default() -> Option<CredentialsFile> {
        Self::default_path().map(CredentialsFile)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl TokenSource for CredentialsFile {
    fn token(&self) -> Option<String> {
        let text = std::fs::read_to_string(&self.0).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("accessToken").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
    }
}

/// Transport over the `curl` binary. The token and body go through a config on stdin, never
/// onto the command line (visible in `ps`).
pub struct CurlTransport {
    pub curl: String,
    pub timeout_secs: u32,
}

impl Default for CurlTransport {
    fn default() -> Self {
        CurlTransport { curl: "curl".into(), timeout_secs: 30 }
    }
}

fn curl_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl Transport for CurlTransport {
    fn send(&self, method: &str, url: &str, token: Option<&str>, body: Option<&str>) -> Result<HttpResponse> {
        let mut config = String::new();
        config.push_str(&format!("url = {}\n", curl_quote(url)));
        config.push_str(&format!("request = {}\n", curl_quote(method)));
        config.push_str("header = \"Accept: application/json\"\n");
        config.push_str("header = \"X-Robodev-Client: pyro-studio\"\n");
        if let Some(t) = token {
            config.push_str(&format!("header = {}\n", curl_quote(&format!("Authorization: Bearer {t}"))));
        }
        if let Some(b) = body {
            config.push_str("header = \"Content-Type: application/json\"\n");
            config.push_str(&format!("data-raw = {}\n", curl_quote(b)));
        }
        let mut child = Command::new(&self.curl)
            .args(["-sS", "--max-time", &self.timeout_secs.to_string(), "-K", "-", "-w", "\n%{http_code}"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| BackendError::ToolMissing(format!("curl could not be run: {e}")))?;
        child.stdin.take().expect("piped").write_all(config.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(BackendError::Io(format!("Could not reach {url}: {}", err.trim())));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, status) = text.rsplit_once('\n').ok_or_else(|| BackendError::Io("curl printed no status".into()))?;
        let status: u16 = status.trim().parse().map_err(|_| BackendError::Io("curl printed a bad status".into()))?;
        Ok(HttpResponse { status, body: body.to_string() })
    }
}

/// The client. Cheap to clone the `Arc`s it holds.
pub struct RobodevClient {
    base: String,
    transport: Arc<dyn Transport>,
    tokens: Arc<dyn TokenSource>,
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl RobodevClient {
    pub fn new(base_url: &str, transport: Arc<dyn Transport>, tokens: Arc<dyn TokenSource>) -> RobodevClient {
        let base = if base_url.trim().is_empty() { DEFAULT_API_URL } else { base_url.trim() };
        RobodevClient { base: base.trim_end_matches('/').to_string(), transport, tokens }
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let token = self.tokens.token().ok_or_else(|| BackendError::NotAvailable("You are not signed in to Robodev. Sign in, then try again.".into()))?;
        let url = format!("{}{}", self.base, path);
        let body_text = body.map(|b| b.to_string());
        let res = self.transport.send(method, &url, Some(&token), body_text.as_deref())?;
        if (200..300).contains(&res.status) {
            if res.body.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&res.body).map_err(|e| BackendError::Io(format!("Robodev sent something that is not JSON: {e}")));
        }
        let parsed: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
        let message = parsed.get("message").and_then(Value::as_str).or_else(|| parsed.get("error").and_then(Value::as_str)).map(String::from);
        let code = parsed.get("error").and_then(Value::as_str).unwrap_or("").to_string();
        match res.status {
            401 => Err(BackendError::NotAvailable("Robodev did not accept the sign-in. Sign in again.".into())),
            404 => Err(BackendError::NotFound(message.unwrap_or_else(|| "Robodev has no such thing.".into()))),
            s => Err(BackendError::Api { status: s, code, message: message.unwrap_or_else(|| format!("Robodev answered {s}.")) }),
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let v = self.request("GET", path, None)?;
        serde_json::from_value(v).map_err(|e| BackendError::Io(format!("Robodev's answer to {path} is not what Studio expects: {e}")))
    }

    fn list_field<T: DeserializeOwned>(&self, path: &str, key: &str) -> Result<Vec<T>> {
        let v = self.request("GET", path, None)?;
        let items = if v.is_array() { v } else { v.get(key).cloned().unwrap_or(Value::Array(vec![])) };
        serde_json::from_value(items).map_err(|e| BackendError::Io(format!("Robodev's answer to {path} is not what Studio expects: {e}")))
    }
}

impl RobodevApi for RobodevClient {
    fn list_projects(&self) -> Result<Vec<ProjectSummary>> {
        self.list_field("/v1/projects", "projects")
    }

    fn create_project(&self, name: &str, organization_id: Option<&str>) -> Result<ProjectSummary> {
        let mut body = json!({ "name": name });
        if let Some(o) = organization_id {
            body["organizationId"] = json!(o);
        }
        let v = self.request("POST", "/v1/projects", Some(body))?;
        let p = v.get("project").cloned().unwrap_or(v);
        serde_json::from_value(p).map_err(|e| BackendError::Io(format!("Robodev's answer to create is not what Studio expects: {e}")))
    }

    fn environments(&self, project_id: &str) -> Result<EnvironmentsResponse> {
        self.get(&format!("/v1/projects/{}/environments", enc(project_id)))
    }

    fn create_preview(&self, project_id: &str, from: &str, pull_request: u64, branch: Option<&str>, ttl_days: Option<u32>) -> Result<PreviewCreateResponse> {
        let mut body = json!({ "from": from, "pullRequest": pull_request, "ifMissing": true });
        if let Some(b) = branch {
            body["branch"] = json!(b);
        }
        if let Some(t) = ttl_days {
            body["ttlDays"] = json!(t);
        }
        let v = self.request("POST", &format!("/v1/projects/{}/environments/previews", enc(project_id)), Some(body))?;
        serde_json::from_value(v).map_err(|e| BackendError::Io(format!("Robodev's answer to create preview is not what Studio expects: {e}")))
    }

    fn migrations(&self, env_id: &str) -> Result<MigrationsState> {
        self.get(&format!("/v1/projects/{}/migrations", enc(env_id)))
    }

    fn read_only_connection(&self, env_id: &str) -> Result<ConnectionBody> {
        let c: ConnectionBody = self.get(&format!("/v1/projects/{}/database/connection?read_only=true", enc(env_id)))?;
        if c.access != "read_only" {
            // Never use read-write credentials from Studio, whatever the server sent.
            return Err(BackendError::ReadOnly("Robodev did not return read-only credentials, so Studio did not use them.".into()));
        }
        Ok(c)
    }

    fn request_logs(&self, env_id: &str, limit: u32, status: Option<&str>) -> Result<Vec<RequestLogRow>> {
        let mut path = format!("/v1/projects/{}/logs?limit={}", enc(env_id), limit.min(200));
        if let Some(s) = status {
            path.push_str(&format!("&status={}", enc(s)));
        }
        self.list_field(&path, "logs")
    }

    fn job_logs(&self, env_id: &str, limit: u32) -> Result<Vec<JobLogRow>> {
        self.list_field(&format!("/v1/projects/{}/handler-logs?source=job&limit={}", enc(env_id), limit.min(200)), "logs")
    }

    fn deployments(&self, env_id: &str, limit: u32) -> Result<Vec<Deployment>> {
        self.list_field(&format!("/v1/projects/{}/deploy-logs?limit={}", enc(env_id), limit), "logs")
    }

    fn secret_names(&self, env_id: &str) -> Result<Vec<SecretName>> {
        // `SecretName` has no value field, so a value in the answer is dropped on parse.
        self.list_field(&format!("/v1/projects/{}/secrets", enc(env_id)), "secrets")
    }

    fn backups(&self, project_id: &str, limit: u32) -> Result<BackupList> {
        self.get(&format!("/v1/projects/{}/backups?limit={}", enc(project_id), limit.min(100)))
    }

    fn restore_backup(&self, project_id: &str, backup_id: &str, into: &str) -> Result<RestoreView> {
        let v = self.request("POST", &format!("/v1/projects/{}/backups/{}/restore", enc(project_id), enc(backup_id)), Some(json!({ "name": into })))?;
        let r = v.get("restore").cloned().unwrap_or(v);
        serde_json::from_value(r).map_err(|e| BackendError::Io(format!("Robodev's answer to restore is not what Studio expects: {e}")))
    }
}
