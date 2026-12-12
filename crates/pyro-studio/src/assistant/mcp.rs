//! The Studio MCP server: the action bus as tools for Claude Code and Codex.
//!
//! The agent CLI starts `studio-mcp --socket <path> --thread <id>` (a small binary, see
//! `src/bin/studio-mcp.rs`) as a stdio MCP server. That program only relays: it connects to
//! the app's Unix socket, sends `{"hello":{"thread":"<id>"}}`, and then passes
//! newline-delimited JSON-RPC both ways. The MCP protocol itself (`initialize`, `tools/list`,
//! `tools/call`) is answered here, inside the app, by [`handle_message`], so a tool call is
//! just `ActionBus::perform` as `Actor::Agent { thread }`.
//!
//! A call to an action that needs confirmation blocks inside `tools/call` until the UI
//! answers (`approve` / `deny`); other calls on the same connection keep being served.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::actions::{ActionBus, ActionError, Actor};

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// Answers one JSON-RPC message from the agent `thread`. None for a notification.
pub fn handle_message(bus: &ActionBus, thread: &str, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let Some(id) = id else {
        // A notification (notifications/initialized, notifications/cancelled): nothing to say.
        return None;
    };
    let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    let error = |code: i64, message: String| json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
    Some(match method {
        "initialize" => {
            let asked = msg["params"].get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("");
            let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOL_VERSIONS[0]);
            reply(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "studio", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Pyro Studio's actions as tools: workspaces, variants, dev servers, and the canvas (selection, edit intents, undo, screenshots).",
            }))
        }
        "ping" => reply(json!({})),
        "tools/list" => reply(json!({"tools": bus.tools_json()})),
        "tools/call" => {
            let params = &msg["params"];
            let Some(name) = params.get("name").and_then(|n| n.as_str()) else {
                return Some(error(-32602, "tools/call needs a tool name.".into()));
            };
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match bus.perform_value(name, args, Actor::Agent { thread: thread.to_string() }) {
                Ok(v) => reply(json!({"content": [{"type": "text", "text": v.to_string()}], "isError": false})),
                Err(e) => {
                    let code = match &e {
                        ActionError::Failed { code, .. } => code.as_str(),
                        ActionError::Unknown { .. } => "Unknown",
                        ActionError::Invalid { .. } => "Invalid",
                        ActionError::Denied { .. } => "Denied",
                        ActionError::HostUnavailable { .. } => "HostUnavailable",
                    };
                    reply(json!({"content": [{"type": "text", "text": json!({"error": e.message(), "code": code}).to_string()}], "isError": true}))
                }
            }
        }
        other => error(-32601, format!("Method not found: {other}")),
    })
}

/// The socket the app listens on. Unix socket paths are limited to about 100 bytes, so a long
/// data dir falls back to a short one in the temp dir.
pub fn socket_path_for(data_dir: &Path) -> PathBuf {
    let preferred = data_dir.join("assistant").join("studio.sock");
    if preferred.as_os_str().len() < 90 {
        return preferred;
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data_dir.hash(&mut h);
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/pyro-studio-{uid}-{:08x}.sock", h.finish() as u32))
}

/// The listening side, in the app. Dropping it closes the socket.
pub struct McpServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl McpServer {
    pub fn start(path: &Path, bus: Arc<ActionBus>) -> std::io::Result<McpServer> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::Builder::new().name("studio-mcp-accept".into()).spawn(move || {
            for conn in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let bus = bus.clone();
                let _ = std::thread::Builder::new().name("studio-mcp-conn".into()).spawn(move || serve(conn, bus));
            }
        })?;
        Ok(McpServer { path: path.to_path_buf(), stop })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(conn: UnixStream, bus: Arc<ActionBus>) {
    let Ok(writer) = conn.try_clone() else { return };
    let writer = Arc::new(Mutex::new(writer));
    let mut lines = BufReader::new(conn).lines();
    let thread = match lines.next().and_then(|l| l.ok()).and_then(|l| serde_json::from_str::<Value>(&l).ok()).and_then(|v| v["hello"]["thread"].as_str().map(str::to_string)) {
        Some(t) => t,
        None => return,
    };
    for line in lines.map_while(Result::ok) {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            let e = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}});
            let _ = writeln!(writer.lock().unwrap_or_else(|e| e.into_inner()), "{e}");
            continue;
        };
        let (bus, writer, thread) = (bus.clone(), writer.clone(), thread.clone());
        // One thread per request: a call waiting for the person must not hold up the others.
        let _ = std::thread::spawn(move || {
            if let Some(reply) = handle_message(&bus, &thread, &msg) {
                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                let _ = writeln!(w, "{reply}").and_then(|_| w.flush());
            }
        });
    }
}

/// The relay the `studio-mcp` program runs: `input` and `output` are its stdin and stdout.
/// Returns when either side closes.
pub fn run_bridge(socket: &Path, thread: &str, input: impl Read + Send + 'static, mut output: impl Write) -> std::io::Result<()> {
    let mut conn = UnixStream::connect(socket).map_err(|e| std::io::Error::new(e.kind(), format!("cannot reach Pyro Studio at {}: {e}", socket.display())))?;
    writeln!(conn, "{}", json!({"hello": {"thread": thread}}))?;
    let mut up = conn.try_clone()?;
    std::thread::spawn(move || {
        for line in BufReader::new(input).lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            if writeln!(up, "{line}").and_then(|_| up.flush()).is_err() {
                return;
            }
        }
        // The agent closed our stdin: it is done with us.
        let _ = up.shutdown(std::net::Shutdown::Write);
    });
    for line in BufReader::new(conn).lines().map_while(Result::ok) {
        writeln!(output, "{line}")?;
        output.flush()?;
    }
    Ok(())
}

/// The `mcpServers` entry that starts the relay for a thread.
pub fn server_command(binary: &Path, socket: &Path, thread: &str) -> (String, Vec<String>) {
    (binary.to_string_lossy().into_owned(), vec!["--socket".into(), socket.to_string_lossy().into_owned(), "--thread".into(), thread.into()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::actions::{register_host_actions, ActionHost};

    #[test]
    fn json_rpc_handling() {
        struct Host;
        impl ActionHost for Host {
            fn perform(&self, name: String, _p: String, _a: Actor) -> Result<String, ActionError> {
                Ok(format!(r#"{{"did":"{name}"}}"#))
            }
        }
        let bus = ActionBus::new();
        register_host_actions(&bus, Some(Arc::new(Host)));
        let init = handle_message(&bus, "t", &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "studio");
        assert!(handle_message(&bus, "t", &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let list = handle_message(&bus, "t", &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "get_selection" && t["inputSchema"]["type"] == "object"));
        let call = handle_message(&bus, "t", &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"undo","arguments":{}}})).unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert!(call["result"]["content"][0]["text"].as_str().unwrap().contains("undo"));
        let bad = handle_message(&bus, "t", &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"nope"}})).unwrap();
        assert_eq!(bad["result"]["isError"], true);
        let missing = handle_message(&bus, "t", &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"set_mode"}})).unwrap();
        assert_eq!(missing["result"]["isError"], true);
        let unknown = handle_message(&bus, "t", &json!({"jsonrpc":"2.0","id":6,"method":"resources/list"})).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }
}
