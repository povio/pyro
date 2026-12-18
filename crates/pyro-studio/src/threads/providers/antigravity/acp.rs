//! A minimal ACP (Agent Client Protocol) client transport: a child process that speaks
//! JSON-RPC 2.0 as newline-delimited JSON on stdio, seen from the client's side.
//!
//! Spec: <https://agentclientprotocol.com> (protocol/overview, "Transport": messages are
//! UTF-8 JSON separated by `\n`, never containing a raw newline). This module knows nothing of
//! ACP methods: it spawns, frames, reads on a thread and kills. The adapter on top owns the
//! meaning.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A JSON-RPC error object, as the agent sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    /// The agent's words, with a string `data` appended when it has one (agents put the detail there).
    fn from_value(v: &Value) -> RpcError {
        let code = v.get("code").and_then(Value::as_i64).unwrap_or(0);
        let mut message = v.get("message").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let detail = match v.get("data") {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(d) => d.get("details").or_else(|| d.get("message")).and_then(Value::as_str).unwrap_or("").trim().to_string(),
            None => String::new(),
        };
        if !detail.is_empty() && !message.contains(&detail) {
            if !message.is_empty() {
                message.push_str(": ");
            }
            message.push_str(&detail);
        }
        if message.is_empty() {
            message = format!("error {code}");
        }
        RpcError { code, message }
    }
}

/// One line from the agent's stdout, sorted by what it is.
#[derive(Debug)]
pub enum Incoming {
    /// The answer to a request this client sent.
    Response { id: i64, result: Result<Value, RpcError> },
    /// The agent asks the client for something and waits for an answer with the same id.
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    /// A line that is no JSON-RPC message (the first 200 characters).
    Malformed(String),
    /// Stdout ended: the process is gone or closed its output.
    Closed,
}

fn classify(line: &str) -> Incoming {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Incoming::Malformed(snippet(line)) };
    if !v.is_object() {
        return Incoming::Malformed(snippet(line));
    }
    let method = v.get("method").and_then(Value::as_str).map(str::to_string);
    let params = v.get("params").cloned().unwrap_or(Value::Null);
    match (method, v.get("id")) {
        (Some(method), Some(id)) if !id.is_null() => Incoming::Request { id: id.clone(), method, params },
        (Some(method), _) => Incoming::Notification { method, params },
        (None, Some(id)) => {
            // Our ids are integers; a response with another id answers nothing we asked.
            let Some(id) = id.as_i64() else { return Incoming::Malformed(snippet(line)) };
            if let Some(e) = v.get("error") {
                Incoming::Response { id, result: Err(RpcError::from_value(e)) }
            } else {
                Incoming::Response { id, result: Ok(v.get("result").cloned().unwrap_or(Value::Null)) }
            }
        }
        (None, None) => Incoming::Malformed(snippet(line)),
    }
}

fn snippet(line: &str) -> String {
    line.chars().take(200).collect()
}

const STDERR_KEPT: usize = 20;

/// The agent process, its stdin and the threads that read its output.
pub struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    readers: Vec<JoinHandle<()>>,
}

pub struct SpawnSpec<'a> {
    pub program: &'a OsStr,
    pub args: &'a [String],
    pub cwd: &'a str,
    pub env: &'a [(String, String)],
}

impl Process {
    /// Starts the agent. Everything it prints comes to `tx` as `wrap(Incoming)`, ending with
    /// `Closed`. The child leads its own process group so that [`Process::terminate`] reaches
    /// what it started too.
    pub fn spawn<T: Send + 'static>(spec: SpawnSpec<'_>, tx: Sender<T>, wrap: fn(Incoming) -> T) -> Result<Process, String> {
        let mut cmd = Command::new(spec.program);
        cmd.args(spec.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if !spec.cwd.is_empty() {
            cmd.current_dir(spec.cwd);
        }
        for (k, v) in spec.env {
            cmd.env(k, v);
        }
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        crate::workspace::git::default_signals(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("{} could not be started: {e}", spec.program.to_string_lossy()))?;
        let stdin = child.stdin.take();
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The agent's output could not be read.".into());
        };
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let mut readers = Vec::new();
        let tail = stderr_tail.clone();
        readers.push(
            std::thread::Builder::new()
                .name("antigravity-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                        if t.len() == STDERR_KEPT {
                            t.pop_front();
                        }
                        t.push_back(line);
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        readers.push(
            std::thread::Builder::new()
                .name("antigravity-stdout".into())
                .spawn(move || {
                    let mut reader = BufReader::new(stdout);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match reader.read_until(b'\n', &mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let line = String::from_utf8_lossy(&buf);
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if tx.send(wrap(classify(line))).is_err() {
                            return;
                        }
                    }
                    let _ = tx.send(wrap(Incoming::Closed));
                })
                .map_err(|e| e.to_string())?,
        );
        Ok(Process { child, stdin, stderr_tail, readers })
    }

    fn write(&mut self, v: &Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("The agent's input is closed.")?;
        let mut line = v.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).map_err(|e| format!("The agent could not be written to: {e}"))
    }

    pub fn request(&mut self, id: i64, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Answers a request of the agent; `id` is echoed as the agent sent it.
    pub fn respond(&mut self, id: &Value, result: Value) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    pub fn respond_error(&mut self, id: &Value, code: i64, message: &str) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
    }

    /// After stdout ended, gives the stderr reader a moment to take in the last lines.
    pub fn settle_stderr(&self) {
        let deadline = Instant::now() + Duration::from_millis(300);
        while self.readers.first().is_some_and(|r| !r.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The last thing the agent said on stderr (one line, short), for failure messages.
    pub fn last_stderr(&self) -> Option<String> {
        let t = self.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
        t.iter().rev().map(|l| l.trim()).find(|l| !l.is_empty()).map(|l| l.chars().take(300).collect())
    }

    /// Ends the agent and everything in its process group: stdin closes, SIGTERM, SIGKILL after
    /// two seconds. Returns once the child is reaped and the reader threads are joined.
    pub fn terminate(&mut self) {
        self.stdin = None;
        let pid = self.child.id() as libc::pid_t;
        // SAFETY: plain signal delivery to the group this process leads.
        unsafe { libc::kill(-pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() >= deadline => {
                    // SAFETY: as above.
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        // Whatever else was in the group goes too (the leader being gone does not end its children).
        // SAFETY: as above.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        for r in self.readers.drain(..) {
            let _ = r.join();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.readers.is_empty() {
            self.terminate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_sorted_by_shape() {
        assert!(matches!(classify(r#"{"jsonrpc":"2.0","id":3,"result":{"a":1}}"#), Incoming::Response { id: 3, result: Ok(_) }));
        assert!(matches!(classify(r#"{"id":4,"error":{"code":-32000,"message":"auth","data":"sign in"}}"#), Incoming::Response { id: 4, result: Err(RpcError { code: -32000, .. }) }));
        assert!(matches!(classify(r#"{"id":"x","method":"fs/read_text_file","params":{}}"#), Incoming::Request { .. }));
        assert!(matches!(classify(r#"{"method":"session/update","params":{}}"#), Incoming::Notification { .. }));
        assert!(matches!(classify("not json"), Incoming::Malformed(_)));
        assert!(matches!(classify("[1]"), Incoming::Malformed(_)));
        assert!(matches!(classify(r#"{"id":"s","result":1}"#), Incoming::Malformed(_)));
    }

    #[test]
    fn error_detail_joins_the_message() {
        let e = RpcError::from_value(&json!({"code": -32603, "message": "Internal error", "data": "model overloaded"}));
        assert_eq!(e.message, "Internal error: model overloaded");
    }
}
