//! Claude Code, run as the user's own `claude` CLI (their account, their subscription).
//!
//! One process per turn:
//!
//! ```text
//! claude -p --output-format stream-json --verbose --include-partial-messages
//!        [--resume <session>] [--model <m>] --permission-mode <plan|acceptEdits>
//!        [--allowedTools mcp__studio[,Bash]] --mcp-config <file> [--strict-mcp-config]
//!        --append-system-prompt <text>        (the prompt arrives on stdin)
//! ```
//!
//! Each turn after the first passes `--resume <session id>` (the id the `system/init` line
//! carried), so the conversation continues. Output lines are JSON (verified against Claude
//! Code 2.1.345, see `tests/fixtures/claude-*.jsonl`): `system/init` (session id, model),
//! `stream_event` (`content_block_delta` with `text_delta`), `assistant` (complete blocks,
//! tool calls with their whole input), `user` (tool results), and a final `result` (cost,
//! usage, error flag).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::provider::{find_program, probe, ParseState, Provider, ProviderStatus, RunSpec};
use super::thread::{PermissionMode, ProviderKind, ThreadEvent};

pub struct ClaudeCode {
    /// The `claude` to run; None finds it on the PATH and the usual install folders.
    pub explicit: Option<PathBuf>,
}

impl ClaudeCode {
    pub fn new(explicit: Option<PathBuf>) -> ClaudeCode {
        ClaudeCode { explicit }
    }
}

impl Provider for ClaudeCode {
    fn kind(&self) -> ProviderKind {
        ProviderKind::ClaudeCode
    }

    fn program(&self) -> Option<PathBuf> {
        find_program("claude", self.explicit.as_deref())
    }

    fn detect(&self) -> ProviderStatus {
        let Some(path) = self.program() else {
            return ProviderStatus { kind: ProviderKind::ClaudeCode, installed: false, path: None, version: None, signed_in: None, detail: "Claude Code is not installed. Install it from claude.com/claude-code, then sign in with `claude`.".into() };
        };
        let version = probe(&path, &["--version"]);
        let signed_in = probe(&path, &["auth", "status"]).and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v.get("loggedIn").and_then(|b| b.as_bool()));
        let detail = match (&version, signed_in) {
            (Some(v), Some(true)) => format!("Claude Code {v} is installed and signed in."),
            (Some(v), Some(false)) => format!("Claude Code {v} is installed but not signed in. Run `claude` once and sign in."),
            (Some(v), None) => format!("Claude Code {v} is installed; whether it is signed in could not be told."),
            (None, _) => format!("{} did not answer --version.", path.display()),
        };
        ProviderStatus { kind: ProviderKind::ClaudeCode, installed: true, path: Some(path.to_string_lossy().into_owned()), version, signed_in, detail }
    }

    fn command(&self, program: &Path, spec: &RunSpec) -> Command {
        let mut c = Command::new(program);
        c.args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
        if let Some(id) = &spec.session_id {
            c.args(["--resume", id]);
        }
        if let Some(m) = &spec.model {
            c.args(["--model", m]);
        }
        let (mode, mut allowed) = match spec.permission {
            PermissionMode::ReadOnly => ("plan", vec!["mcp__studio"]),
            PermissionMode::Edit => ("acceptEdits", vec!["mcp__studio"]),
            PermissionMode::Run => ("acceptEdits", vec!["mcp__studio", "Bash"]),
        };
        c.args(["--permission-mode", mode]);
        c.arg("--allowedTools").arg(allowed.drain(..).collect::<Vec<_>>().join(","));
        if let Some(cfg) = &spec.mcp_config {
            c.arg("--mcp-config").arg(cfg);
            if spec.strict_mcp {
                c.arg("--strict-mcp-config");
            }
        }
        if !spec.system_prompt.is_empty() {
            c.arg("--append-system-prompt").arg(&spec.system_prompt);
        }
        c
    }

    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<ThreadEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
        let s = |x: &Value, k: &str| x.get(k).and_then(|y| y.as_str()).map(str::to_string);
        match v.get("type").and_then(|t| t.as_str()) {
            Some("system") if v.get("subtype").and_then(|t| t.as_str()) == Some("init") => vec![ThreadEvent::Started { session_id: s(&v, "session_id"), model: s(&v, "model") }],
            Some("stream_event") => {
                let e = &v["event"];
                match e.get("type").and_then(|t| t.as_str()) {
                    Some("content_block_delta") if e["delta"].get("type").and_then(|t| t.as_str()) == Some("text_delta") => {
                        if let Some(id) = v.get("api_message_id").and_then(|i| i.as_str()) {
                            state.streamed_messages.insert(id.to_string());
                        }
                        match s(&e["delta"], "text") {
                            Some(text) if !text.is_empty() => vec![ThreadEvent::TextDelta { text }],
                            _ => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                }
            }
            Some("assistant") => {
                let msg = &v["message"];
                let streamed = msg.get("id").and_then(|i| i.as_str()).is_some_and(|id| state.streamed_messages.contains(id));
                let mut out = Vec::new();
                for block in msg.get("content").and_then(|c| c.as_array()).into_iter().flatten() {
                    match block.get("type").and_then(|t| t.as_str()) {
                        Some("text") if !streamed => {
                            if let Some(text) = s(block, "text").filter(|t| !t.is_empty()) {
                                out.push(ThreadEvent::TextDelta { text });
                            }
                        }
                        Some("tool_use") => {
                            let name = s(block, "name").unwrap_or_default();
                            let input = block.get("input").cloned().unwrap_or(Value::Null);
                            let id = s(block, "id").unwrap_or_default();
                            out.push(ThreadEvent::ToolCall { id, name: name.clone(), params_json: input.to_string() });
                            let path_key = match name.as_str() {
                                "Edit" | "Write" | "MultiEdit" => Some("file_path"),
                                "NotebookEdit" => Some("notebook_path"),
                                _ => None,
                            };
                            if let Some(p) = path_key.and_then(|k| input.get(k)).and_then(|p| p.as_str()) {
                                out.push(ThreadEvent::FileEdit { path: relative_to(&state.cwd, p), tool: name });
                            }
                        }
                        _ => {}
                    }
                }
                out
            }
            Some("user") => v["message"]
                .get("content")
                .and_then(|c| c.as_array())
                .into_iter()
                .flatten()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
                .map(|b| ThreadEvent::ToolResult {
                    id: s(b, "tool_use_id").unwrap_or_default(),
                    result: match &b["content"] {
                        Value::String(t) => t.clone(),
                        Value::Array(parts) => parts.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join("\n"),
                        other => other.to_string(),
                    },
                    is_error: b.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false),
                })
                .collect(),
            Some("result") => {
                let usage = &v["usage"];
                vec![ThreadEvent::Done {
                    cost_usd: v.get("total_cost_usd").and_then(|c| c.as_f64()),
                    input_tokens: usage.get("input_tokens").and_then(|n| n.as_u64()),
                    output_tokens: usage.get("output_tokens").and_then(|n| n.as_u64()),
                    is_error: v.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false),
                    result: s(&v, "result"),
                }]
            }
            _ => Vec::new(),
        }
    }
}

/// `path` relative to the workspace folder when it is inside it (also through the `/tmp` ->
/// `/private/tmp` link), else as given.
pub fn relative_to(cwd: &Path, path: &str) -> String {
    let p = Path::new(path);
    for base in [cwd.to_path_buf(), cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf())] {
        if let Ok(rel) = p.strip_prefix(&base) {
            return rel.to_string_lossy().into_owned();
        }
        if let (Ok(real_p), Ok(real_base)) = (p.canonicalize(), base.canonicalize()) {
            if let Ok(rel) = real_p.strip_prefix(real_base) {
                return rel.to_string_lossy().into_owned();
            }
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lines: &[&str]) -> Vec<ThreadEvent> {
        let p = ClaudeCode::new(None);
        let mut st = ParseState { cwd: PathBuf::from("/work"), ..Default::default() };
        lines.iter().flat_map(|l| p.parse_line(l, &mut st)).collect()
    }

    #[test]
    fn command_line_for_a_first_and_a_later_turn() {
        let p = ClaudeCode::new(None);
        let mut spec = RunSpec { cwd: "/w".into(), prompt: "hi".into(), session_id: None, model: Some("haiku".into()), permission: PermissionMode::Edit, mcp_config: Some("/m.json".into()), mcp_command: None, strict_mcp: true, system_prompt: "SYS".into() };
        let args = |s: &RunSpec| p.command(Path::new("claude"), s).get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        assert_eq!(args(&spec), "-p --output-format stream-json --verbose --include-partial-messages --model haiku --permission-mode acceptEdits --allowedTools mcp__studio --mcp-config /m.json --strict-mcp-config --append-system-prompt SYS");
        spec.session_id = Some("abc".into());
        spec.permission = PermissionMode::Run;
        spec.strict_mcp = false;
        let a = args(&spec);
        assert!(a.contains("--resume abc") && a.contains("--allowedTools mcp__studio,Bash") && !a.contains("--strict-mcp-config"), "{a}");
        spec.permission = PermissionMode::ReadOnly;
        assert!(args(&spec).contains("--permission-mode plan"));
    }

    #[test]
    fn a_stream_becomes_events() {
        let events = parse(&[
            r#"{"type":"system","subtype":"init","session_id":"S1","model":"claude-haiku-5-5"}"#,
            r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}},"api_message_id":"m1"}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}},"api_message_id":"m1"}"#,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"Hello"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"tu1","name":"Edit","input":{"file_path":"/work/src/a.html","old_string":"a","new_string":"b"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"updated","is_error":false}]}}"#,
            r#"{"type":"assistant","message":{"id":"m3","content":[{"type":"text","text":"Unstreamed."}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.01,"usage":{"input_tokens":3,"output_tokens":9}}"#,
            "not json at all",
        ]);
        assert_eq!(
            events,
            vec![
                ThreadEvent::Started { session_id: Some("S1".into()), model: Some("claude-haiku-5-5".into()) },
                ThreadEvent::TextDelta { text: "Hel".into() },
                ThreadEvent::TextDelta { text: "lo".into() },
                ThreadEvent::ToolCall { id: "tu1".into(), name: "Edit".into(), params_json: r#"{"file_path":"/work/src/a.html","new_string":"b","old_string":"a"}"#.into() },
                ThreadEvent::FileEdit { path: "src/a.html".into(), tool: "Edit".into() },
                ThreadEvent::ToolResult { id: "tu1".into(), result: "updated".into(), is_error: false },
                ThreadEvent::TextDelta { text: "Unstreamed.".into() },
                ThreadEvent::Done { cost_usd: Some(0.01), input_tokens: Some(3), output_tokens: Some(9), is_error: false, result: Some("ok".into()) },
            ]
        );
    }

    #[test]
    fn an_error_result_is_reported() {
        let events = parse(&[r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"boom"}"#]);
        assert!(matches!(&events[0], ThreadEvent::Done { is_error: true, result: Some(r), .. } if r == "boom"));
    }
}
