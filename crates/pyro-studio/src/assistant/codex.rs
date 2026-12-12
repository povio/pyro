//! Codex, run as the user's own `codex` CLI (their ChatGPT or API login; Studio holds no
//! credentials).
//!
//! **UNTESTED against a real Codex.** The task that wrote this was not allowed to run Codex,
//! so the invocation and the JSONL parser follow the documented shape of `codex exec --json`
//! (events `thread.started`, `item.started|updated|completed`, `turn.completed`,
//! `turn.failed`, `error`; items `agent_message`, `command_execution`, `file_change`,
//! `mcp_tool_call`, `error`), and the tests only feed it lines written by hand. Detection is
//! real: it looks for the program, runs `--version`, and reads `~/.codex/auth.json` for the
//! signed-in state without running anything that talks to a model.
//!
//! ```text
//! codex exec --json --skip-git-repo-check -C <cwd> --sandbox <read-only|workspace-write>
//!       [-m <model>] -c 'mcp_servers.studio={command=..., args=[...]}' [resume <session>] -
//! ```
//! (the prompt arrives on stdin through the final `-`).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::claude_code::relative_to;
use super::provider::{find_program, probe, ParseState, Provider, ProviderStatus, RunSpec};
use super::thread::{PermissionMode, ProviderKind, ThreadEvent};

pub struct Codex {
    pub explicit: Option<PathBuf>,
}

impl Codex {
    pub fn new(explicit: Option<PathBuf>) -> Codex {
        Codex { explicit }
    }
}

/// A TOML basic string.
fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Provider for Codex {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Codex
    }

    fn program(&self) -> Option<PathBuf> {
        find_program("codex", self.explicit.as_deref())
    }

    fn detect(&self) -> ProviderStatus {
        let Some(path) = self.program() else {
            return ProviderStatus { kind: ProviderKind::Codex, installed: false, path: None, version: None, signed_in: None, detail: "Codex is not installed. Install it with `npm i -g @openai/codex` (or `brew install codex`), then run `codex login`.".into() };
        };
        let version = probe(&path, &["--version"]);
        let auth = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex"))).map(|d| d.join("auth.json"));
        let signed_in = auth.map(|p| p.is_file());
        let detail = match (&version, signed_in) {
            (Some(v), Some(true)) => format!("{v} is installed and signed in."),
            (Some(v), Some(false)) => format!("{v} is installed but not signed in. Run `codex login`."),
            (Some(v), None) => format!("{v} is installed; whether it is signed in could not be told."),
            (None, _) => format!("{} did not answer --version.", path.display()),
        };
        ProviderStatus { kind: ProviderKind::Codex, installed: true, path: Some(path.to_string_lossy().into_owned()), version, signed_in, detail }
    }

    fn command(&self, program: &Path, spec: &RunSpec) -> Command {
        let mut c = Command::new(program);
        c.args(["exec", "--json", "--skip-git-repo-check", "-C"]).arg(&spec.cwd);
        let sandbox = match spec.permission {
            PermissionMode::ReadOnly => "read-only",
            PermissionMode::Edit | PermissionMode::Run => "workspace-write",
        };
        c.args(["--sandbox", sandbox]);
        if let Some(m) = &spec.model {
            c.args(["-m", m]);
        }
        if let Some((command, args)) = &spec.mcp_command {
            let list = args.iter().map(|a| toml_str(a)).collect::<Vec<_>>().join(", ");
            c.arg("-c").arg(format!("mcp_servers.studio={{command={}, args=[{list}]}}", toml_str(command)));
        }
        if !spec.system_prompt.is_empty() {
            c.arg("-c").arg(format!("developer_instructions={}", toml_str(&spec.system_prompt)));
        }
        if let Some(id) = &spec.session_id {
            c.args(["resume", id]);
        }
        c.arg("-");
        c
    }

    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<ThreadEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
        let s = |x: &Value, k: &str| x.get(k).and_then(|y| y.as_str()).map(str::to_string);
        match v.get("type").and_then(|t| t.as_str()) {
            Some("thread.started") => vec![ThreadEvent::Started { session_id: s(&v, "thread_id"), model: None }],
            Some("item.started") => {
                let item = &v["item"];
                match item.get("type").and_then(|t| t.as_str()) {
                    Some("command_execution") => vec![ThreadEvent::ToolCall { id: s(item, "id").unwrap_or_default(), name: "shell".into(), params_json: serde_json::json!({"command": s(item, "command")}).to_string() }],
                    Some("mcp_tool_call") => vec![ThreadEvent::ToolCall { id: s(item, "id").unwrap_or_default(), name: format!("{}.{}", s(item, "server").unwrap_or_default(), s(item, "tool").unwrap_or_default()), params_json: item.get("arguments").cloned().unwrap_or(Value::Null).to_string() }],
                    _ => Vec::new(),
                }
            }
            Some("item.completed") => {
                let item = &v["item"];
                let id = s(item, "id").unwrap_or_default();
                match item.get("type").and_then(|t| t.as_str()) {
                    Some("agent_message") => s(item, "text").map(|text| vec![ThreadEvent::TextDelta { text }]).unwrap_or_default(),
                    Some("command_execution") => {
                        let failed = item.get("exit_code").and_then(|c| c.as_i64()).is_some_and(|c| c != 0);
                        vec![ThreadEvent::ToolResult { id, result: s(item, "aggregated_output").unwrap_or_default(), is_error: failed }]
                    }
                    Some("mcp_tool_call") => {
                        let failed = s(item, "status").as_deref() == Some("failed") || item.get("error").is_some_and(|e| !e.is_null());
                        let result = item.get("result").map(|r| r.to_string()).or_else(|| item.get("error").map(|e| e.to_string())).unwrap_or_default();
                        vec![ThreadEvent::ToolResult { id, result, is_error: failed }]
                    }
                    Some("file_change") => {
                        let mut out = vec![ThreadEvent::ToolCall { id: id.clone(), name: "file_change".into(), params_json: item.get("changes").cloned().unwrap_or(Value::Null).to_string() }];
                        for ch in item.get("changes").and_then(|c| c.as_array()).into_iter().flatten() {
                            if let Some(p) = s(ch, "path") {
                                out.push(ThreadEvent::FileEdit { path: relative_to(&state.cwd, &p), tool: "file_change".into() });
                            }
                        }
                        out.push(ThreadEvent::ToolResult { id, result: s(item, "status").unwrap_or_default(), is_error: false });
                        out
                    }
                    Some("error") => vec![ThreadEvent::Failed { message: s(item, "message").unwrap_or_default() }],
                    _ => Vec::new(),
                }
            }
            Some("turn.completed") => {
                let u = &v["usage"];
                vec![ThreadEvent::Done { cost_usd: None, input_tokens: u.get("input_tokens").and_then(|n| n.as_u64()), output_tokens: u.get("output_tokens").and_then(|n| n.as_u64()), is_error: false, result: None }]
            }
            Some("turn.failed") => vec![ThreadEvent::Done { cost_usd: None, input_tokens: None, output_tokens: None, is_error: true, result: v["error"].get("message").and_then(|m| m.as_str()).map(str::to_string) }],
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_shape() {
        let p = Codex::new(None);
        let spec = RunSpec { cwd: "/w".into(), prompt: "hi".into(), session_id: Some("T1".into()), model: None, permission: PermissionMode::ReadOnly, mcp_config: None, mcp_command: Some(("/bin/studio-mcp".into(), vec!["--socket".into(), "/s".into()])), strict_mcp: false, system_prompt: String::new() };
        let args: Vec<String> = p.command(Path::new("codex"), &spec).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args.join(" "), r#"exec --json --skip-git-repo-check -C /w --sandbox read-only -c mcp_servers.studio={command="/bin/studio-mcp", args=["--socket", "/s"]} resume T1 -"#);
    }

    // Hand-written lines in the documented shape: NOT recorded from a real Codex run.
    #[test]
    fn documented_stream_shape_parses() {
        let p = Codex::new(None);
        let mut st = ParseState { cwd: "/w".into(), ..Default::default() };
        let lines = [
            r#"{"type":"thread.started","thread_id":"T9"}"#,
            r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"Hello"}}"#,
            r#"{"type":"item.completed","item":{"id":"i2","type":"file_change","changes":[{"path":"/w/a.css","kind":"update"}],"status":"completed"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":7}}"#,
        ];
        let events: Vec<ThreadEvent> = lines.iter().flat_map(|l| p.parse_line(l, &mut st)).collect();
        assert_eq!(events[0], ThreadEvent::Started { session_id: Some("T9".into()), model: None });
        assert_eq!(events[1], ThreadEvent::TextDelta { text: "Hello".into() });
        assert!(events.contains(&ThreadEvent::FileEdit { path: "a.css".into(), tool: "file_change".into() }));
        assert!(matches!(events.last(), Some(ThreadEvent::Done { input_tokens: Some(5), is_error: false, .. })));
    }
}
