//! The Boards client: `BoardsApi` over MCP-over-HTTP (JSON-RPC 2.0 on `POST <url>`, the
//! streamable HTTP transport), because the MCP server (`https://boards.povio.dev/mcp`) is the
//! only documented public surface. The OAuth token comes from the host (`TokenProvider`): the
//! Swift app owns the sign-in.
//!
//! Verified against the tool schemas the server publishes: tool names, argument names and
//! types (`cardId`, `columnId`, `runId`, `version`, `revision`, `feedback`, `text` ...).
//! Assumed: the shape of results (JSON text in `content[0].text`, camelCase fields as in
//! `model.rs`), and how "no run on this card" is reported.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::api::{BoardsApi, BoardsError, Result};
use super::model::*;

// ───────────────────────────── transport ─────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct HttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpReply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// POSTs JSON. The host may supply its own (URLSession); `AutoTransport` is the default.
pub trait Transport: Send + Sync {
    fn post(&self, url: &str, headers: &[(String, String)], body: &str) -> Result<HttpReply>;
}

/// `http://` over a plain socket (the fake server, a local proxy); `https://` through the
/// system `curl` (TLS without a TLS library in the core).
pub struct AutoTransport;

fn offline(e: impl ToString) -> BoardsError {
    BoardsError::Offline { message: format!("Boards cannot be reached: {}", e.to_string()) }
}

fn split_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    Some((scheme, host, path))
}

fn parse_reply(raw: &[u8]) -> Result<HttpReply> {
    let text = String::from_utf8_lossy(raw).into_owned();
    let mut rest = text.as_str();
    // Skip interim `100 Continue` style blocks.
    loop {
        let (head, body) = rest.split_once("\r\n\r\n").ok_or_else(|| BoardsError::Protocol { message: "The reply has no header end.".into() })?;
        let mut lines = head.lines();
        let status: u16 = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).ok_or_else(|| BoardsError::Protocol { message: "The reply has no status line.".into() })?;
        if (100..200).contains(&status) {
            rest = body;
            continue;
        }
        let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect::<Vec<_>>();
        let chunked = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
        let body = if chunked { dechunk(body) } else { body.to_string() };
        return Ok(HttpReply { status, headers, body });
    }
}

fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || tail.len() < n {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    out
}

impl Transport for AutoTransport {
    fn post(&self, url: &str, headers: &[(String, String)], body: &str) -> Result<HttpReply> {
        let (scheme, host, path) = split_url(url).ok_or_else(|| BoardsError::Invalid { message: format!("\"{url}\" is not a URL.") })?;
        if scheme == "https" {
            let mut cmd = Command::new("curl");
            cmd.args(["-sS", "-i", "--max-time", "30", "-X", "POST", "--data-binary", "@-"]);
            for (k, v) in headers {
                cmd.args(["-H", &format!("{k}: {v}")]);
            }
            cmd.arg(url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = cmd.spawn().map_err(offline)?;
            child.stdin.take().map(|mut s| s.write_all(body.as_bytes()));
            let out = child.wait_with_output().map_err(offline)?;
            if !out.status.success() {
                return Err(offline(String::from_utf8_lossy(&out.stderr).trim().to_string()));
            }
            return parse_reply(&out.stdout);
        }
        let mut stream = TcpStream::connect(host).map_err(offline)?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut req = format!("POST /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).and_then(|_| stream.write_all(body.as_bytes())).map_err(offline)?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(offline)?;
        parse_reply(&raw)
    }
}

/// The OAuth bearer token, from the app. None: not signed in.
pub trait TokenProvider: Send + Sync {
    fn token(&self) -> Option<String>;
}

impl<F: Fn() -> Option<String> + Send + Sync> TokenProvider for F {
    fn token(&self) -> Option<String> {
        self()
    }
}

// ───────────────────────────── rate limiting ─────────────────────────────

/// At most one call per `interval`; a 429 pushes the next call back by its `Retry-After`.
pub struct RateLimiter {
    interval: Duration,
    next_ok: Mutex<Instant>,
}

impl RateLimiter {
    pub fn new(interval: Duration) -> RateLimiter {
        RateLimiter { interval, next_ok: Mutex::new(Instant::now()) }
    }

    /// Waits for the turn; returns how long it waited.
    pub fn acquire(&self) -> Duration {
        let wait = {
            let mut next = self.next_ok.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let at = (*next).max(now);
            *next = at + self.interval;
            at - now
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        wait
    }

    pub fn back_off(&self, by: Duration) {
        let mut next = self.next_ok.lock().unwrap_or_else(|e| e.into_inner());
        *next = (*next).max(Instant::now() + by);
    }
}

// ───────────────────────────── the client ─────────────────────────────

pub struct McpClient {
    url: String,
    transport: Box<dyn Transport>,
    token: Box<dyn TokenProvider>,
    limiter: RateLimiter,
    session: Mutex<Option<String>>,
    initialized: Mutex<bool>,
    next_id: AtomicU64,
    me: Mutex<Option<Member>>,
    /// Mutating calls made, for the log (`tools/call` names).
    calls: Mutex<Vec<String>>,
}

pub const DEFAULT_URL: &str = "https://boards.povio.dev/mcp";

impl McpClient {
    pub fn new(url: &str, token: Box<dyn TokenProvider>) -> McpClient {
        McpClient::with_transport(url, token, Box::new(AutoTransport), Duration::from_millis(100))
    }

    pub fn with_transport(url: &str, token: Box<dyn TokenProvider>, transport: Box<dyn Transport>, min_interval: Duration) -> McpClient {
        McpClient {
            url: url.into(),
            transport,
            token,
            limiter: RateLimiter::new(min_interval),
            session: Mutex::new(None),
            initialized: Mutex::new(false),
            next_id: AtomicU64::new(1),
            me: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Who "me" is: the host knows it from the sign-in.
    pub fn set_me(&self, me: Option<Member>) {
        *self.me.lock().unwrap_or_else(|e| e.into_inner()) = me;
    }

    pub fn calls_made(&self) -> Vec<String> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn rpc(&self, method: &str, params: Value, notify: bool) -> Result<Value> {
        let token = self.token.token().ok_or_else(|| BoardsError::Unauthorized { message: "Sign in to Povio Boards first.".into() })?;
        let mut body = json!({"jsonrpc": "2.0", "method": method, "params": params});
        if !notify {
            body["id"] = json!(self.next_id.fetch_add(1, Ordering::SeqCst));
        }
        let mut headers = vec![
            ("Authorization".to_string(), format!("Bearer {token}")),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json, text/event-stream".to_string()),
        ];
        if let Some(s) = self.session.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            headers.push(("Mcp-Session-Id".into(), s));
        }
        self.limiter.acquire();
        let reply = self.transport.post(&self.url, &headers, &body.to_string())?;
        if let Some(s) = reply.header("mcp-session-id") {
            *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.to_string());
        }
        match reply.status {
            200..=299 => {}
            401 => return Err(BoardsError::Unauthorized { message: "Boards refused the sign-in; sign in again.".into() }),
            403 => return Err(BoardsError::Forbidden { message: "Your account may not do that on this board.".into() }),
            404 => return Err(BoardsError::NotFound { message: "Boards does not know that.".into() }),
            429 => {
                let secs: u64 = reply.header("retry-after").and_then(|v| v.parse().ok()).unwrap_or(5);
                self.limiter.back_off(Duration::from_secs(secs));
                return Err(BoardsError::RateLimited { retry_after_ms: secs * 1000 });
            }
            500..=599 => return Err(BoardsError::Offline { message: format!("Boards answered {}.", reply.status) }),
            s => return Err(BoardsError::Server { message: format!("Boards answered {s}: {}", reply.body.chars().take(200).collect::<String>()) }),
        }
        if notify || reply.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        let envelope = parse_rpc_body(&reply.body)?;
        if let Some(err) = envelope.get("error") {
            let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("Boards returned an error.");
            return Err(BoardsError::Server { message: msg.into() });
        }
        Ok(envelope.get("result").cloned().unwrap_or(Value::Null))
    }

    fn ensure_initialized(&self) -> Result<()> {
        let mut done = self.initialized.lock().unwrap_or_else(|e| e.into_inner());
        if *done {
            return Ok(());
        }
        self.rpc("initialize", json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "pyro-studio", "version": "0"}}), false)?;
        self.rpc("notifications/initialized", json!({}), true)?;
        *done = true;
        Ok(())
    }

    /// `tools/call`. The answer is the tool's JSON (structured content, or its text parsed).
    pub fn call(&self, tool: &str, args: Value) -> Result<Value> {
        self.ensure_initialized()?;
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).push(tool.to_string());
        let result = self.rpc("tools/call", json!({"name": tool, "arguments": args}), false)?;
        let text = result.get("content").and_then(|c| c.as_array()).and_then(|c| c.iter().find_map(|p| p.get("text").and_then(|t| t.as_str()))).unwrap_or("").to_string();
        if result.get("isError").and_then(|e| e.as_bool()).unwrap_or(false) {
            let lower = text.to_lowercase();
            return Err(if lower.contains("not found") || lower.contains("no such") || lower.contains("there is no") { BoardsError::NotFound { message: text } } else if lower.contains("permission") || lower.contains("owner or editor") { BoardsError::Forbidden { message: text } } else { BoardsError::Server { message: text } });
        }
        if let Some(s) = result.get("structuredContent").filter(|s| !s.is_null()) {
            return Ok(s.clone());
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn get<T: DeserializeOwned>(&self, tool: &str, args: Value, keys: &[&str]) -> Result<T> {
        let v = self.call(tool, args)?;
        decode(v, keys, tool)
    }
}

fn parse_rpc_body(body: &str) -> Result<Value> {
    let t = body.trim_start();
    if t.starts_with('{') {
        return serde_json::from_str(t).map_err(|e| BoardsError::Protocol { message: format!("Boards sent invalid JSON: {e}") });
    }
    // Server-sent events: the last `data:` line that holds JSON is the answer.
    t.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .next_back()
        .ok_or_else(|| BoardsError::Protocol { message: "Boards sent an answer Studio cannot read.".into() })
}

/// Reads `v` as `T`; when `v` is an object that wraps the value under one of `keys`, unwraps it.
fn decode<T: DeserializeOwned>(v: Value, keys: &[&str], what: &str) -> Result<T> {
    let inner = keys.iter().find_map(|k| v.get(*k).filter(|x| !x.is_null()).cloned()).unwrap_or(v);
    serde_json::from_value(inner).map_err(|e| BoardsError::Protocol { message: format!("{what}: unexpected answer ({e})") })
}

impl BoardsApi for McpClient {
    fn current_user(&self) -> Result<Member> {
        self.me.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| BoardsError::Unauthorized { message: "Studio does not know who you are on Boards yet.".into() })
    }

    fn list_boards(&self, search: Option<&str>) -> Result<Vec<Board>> {
        self.get("list_boards", json!({"search": search, "pageSize": 100}), &["boards", "items"])
    }

    fn board_overview(&self, board: &str) -> Result<BoardOverview> {
        self.get("get_board_overview", json!({"boardId": board}), &["overview"])
    }

    fn get_card(&self, card: &str) -> Result<CardDetail> {
        self.get("get_card", json!({"cardId": card, "includeComments": true, "stripHtml": false, "maxCommentChars": 20000}), &["detail"])
    }

    fn search_cards(&self, board: &str, q: &CardQuery) -> Result<Vec<Card>> {
        let mut args = json!({"boardId": board, "stripHtml": false});
        if let Some(s) = &q.search {
            args["search"] = json!(s);
        }
        if let Some(a) = &q.assignee {
            args["assignee"] = json!(a);
        }
        if let Some(s) = q.agent_status {
            args["filtersJson"] = json!(json!([{"fieldId": "agent_status", "operator": "is", "value": serde_json::to_value(s).unwrap_or_default()}]).to_string());
        }
        if let Some(p) = q.page {
            args["page"] = json!(p);
        }
        self.get("search_cards", args, &["cards", "items"])
    }

    fn create_card(&self, board: &str, c: &NewCard) -> Result<Card> {
        let mut args = json!({"boardId": board, "title": c.title});
        if let Some(d) = &c.description_html {
            args["description"] = json!(d);
        }
        if let Some(col) = &c.column_id {
            args["columnId"] = json!(col);
        }
        if !c.assignees.is_empty() {
            args["assignees"] = json!(c.assignees);
        }
        if let Some(p) = &c.priority {
            args["priority"] = json!(p);
        }
        self.get("create_card", args, &["card"])
    }

    fn update_card(&self, card: &str, u: &CardUpdate) -> Result<Card> {
        let mut args = json!({"cardId": card});
        if let Some(t) = &u.title {
            args["title"] = json!(t);
        }
        if let Some(d) = &u.description_html {
            args["description"] = json!(d);
        }
        if let Some(c) = &u.column_id {
            args["columnId"] = json!(c);
        }
        if let Some(a) = &u.assignees {
            args["assignees"] = json!(a);
        }
        if let Some(p) = &u.priority {
            args["priority"] = json!(p);
        }
        self.get("update_card", args, &["card"])
    }

    fn set_field_value(&self, card: &str, field: &str, value: Value) -> Result<()> {
        self.call("set_field_value", json!({"cardId": card, "fieldId": field, "value": value})).map(|_| ())
    }

    fn list_comments(&self, card: &str) -> Result<Vec<Comment>> {
        self.get("list_card_comments", json!({"cardId": card, "stripHtml": false, "maxCommentChars": 20000}), &["comments", "items"])
    }

    fn create_comment(&self, card: &str, html: &str, parent: Option<&str>) -> Result<Comment> {
        let mut args = json!({"cardId": card, "content": html});
        if let Some(p) = parent {
            args["parentCommentId"] = json!(p);
        }
        self.get("create_comment", args, &["comment"])
    }

    fn list_members(&self, board: &str) -> Result<Vec<Member>> {
        self.get("list_assignable_members", json!({"boardId": board}), &["members", "items"])
    }

    fn list_environments(&self, board: &str) -> Result<Vec<Environment>> {
        self.get("list_environments", json!({"boardId": board}), &["environments", "items"])
    }

    fn card_environments(&self, card: &str) -> Result<Vec<Environment>> {
        self.get("get_card_environments", json!({"cardId": card}), &["assigned", "environments", "items"])
    }

    fn agent_run(&self, card: &str) -> Result<Option<AgentRun>> {
        match self.call("get_agent_run", json!({"cardId": card})) {
            Ok(Value::Null) => Ok(None),
            Ok(v) if v.get("run").is_some_and(|r| r.is_null()) => Ok(None),
            Ok(v) if v.is_string() => Ok(None),
            Ok(v) => decode(v, &["run"], "get_agent_run").map(Some),
            Err(BoardsError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn start_agent_run(&self, card: &str) -> Result<AgentRun> {
        let v = self.call("start_agent_run", json!({"cardId": card}))?;
        decode(v, &["run"], "start_agent_run")
    }

    fn approve_plan(&self, run: &str, version: u32) -> Result<()> {
        self.call("approve_plan", json!({"runId": run, "version": version})).map(|_| ())
    }

    fn request_plan_changes(&self, run: &str, feedback: &str) -> Result<()> {
        self.call("request_plan_changes", json!({"runId": run, "feedback": feedback})).map(|_| ())
    }

    fn answer_agent_question(&self, run: &str, text: &str) -> Result<()> {
        self.call("answer_agent_question", json!({"runId": run, "text": text})).map(|_| ())
    }

    fn cancel_agent_run(&self, run: &str) -> Result<()> {
        self.call("cancel_agent_run", json!({"runId": run})).map(|_| ())
    }

    fn sign_off(&self, run: &str, revision: &str) -> Result<()> {
        self.call("sign_off", json!({"runId": run, "revision": revision})).map(|_| ())
    }

    fn send_back(&self, run: &str, feedback: &str) -> Result<()> {
        self.call("send_back", json!({"runId": run, "feedback": feedback})).map(|_| ())
    }
}
