//! NDJSON wire protocol between the `pyro` CLI client and the per-session daemon.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Security and browser-session configuration locked when the daemon starts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SecurityConfig {
    /// Allowed origin patterns (empty = all origins allowed).
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Blocked origin patterns.
    #[serde(default)]
    pub blocked_origins: Vec<String>,
    /// Directory where screenshots, PDFs and downloads may be written.
    #[serde(default)]
    pub output_dir: Option<String>,
    /// Directories from which `upload` may read files.
    #[serde(default)]
    pub file_roots: Vec<String>,
    /// Enabled capability groups (`core`, `tabs`, `evaluate`, `files`, `profiles`, `network`).
    #[serde(default)]
    pub caps: Option<String>,
    /// If true, never write to `~/.pyro/profiles` and disable profile mutation.
    #[serde(default)]
    pub isolated: bool,
}

/// Initial session configuration passed when spawning a daemon.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionInitConfig {
    pub session: String,
    #[serde(default)]
    pub ws: Option<String>,
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub viewport: Option<(u32, u32)>,
    #[serde(default)]
    pub device_scale_factor: Option<f64>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub profile_dir: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub idle_timeout_secs: Option<u64>,
    #[serde(default)]
    pub action_timeout_ms: Option<u64>,
    #[serde(default)]
    pub navigation_timeout_ms: Option<u64>,
    #[serde(default)]
    pub security: SecurityConfig,
}

/// One CLI command request sent over the Unix domain socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRequest {
    pub v: u32,
    pub id: u64,
    pub cmd: String,
    #[serde(default)]
    pub args: Value,
    /// Security flags explicitly supplied on this CLI invocation (checked for
    /// immutability against the running daemon's locked security config).
    #[serde(default)]
    pub explicit_security: Option<SecurityConfig>,
    /// Working directory of the CLI caller (for relative output/upload paths).
    #[serde(default)]
    pub cwd: Option<String>,
    /// When true (non-`--json` CLI invocations), the daemon may omit `CommandResponse::data`
    /// to avoid duplicating large text/snapshot/ref payloads across the Unix socket.
    #[serde(default)]
    pub omit_data: bool,
}

/// Daemon response to a [`CommandRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandResponse {
    pub v: u32,
    pub id: u64,
    pub ok: bool,
    pub exit_code: u8,
    /// Human/agent-friendly text output.
    #[serde(default)]
    pub text: String,
    /// Whether `text` contains untrusted page content (eligible for `--fence`).
    #[serde(default)]
    pub untrusted: bool,
    /// Structured JSON payload returned when `--json` is passed.
    #[serde(default)]
    pub data: Value,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Notable events since last command (new tabs, dialogs, downloads, blocked requests).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
    /// New console errors since last command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    /// Active modal state (open JS dialog or file chooser).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<String>,
}

impl CommandResponse {
    pub fn ok(id: u64, text: impl Into<String>, data: Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            ok: true,
            exit_code: 0,
            text: text.into(),
            untrusted: false,
            data,
            error: None,
            events: Vec::new(),
            errors: Vec::new(),
            modal: None,
        }
    }

    pub fn ok_untrusted(id: u64, text: impl Into<String>, data: Value) -> Self {
        let mut r = Self::ok(id, text, data);
        r.untrusted = true;
        r
    }

    pub fn err(id: u64, exit_code: u8, message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            v: PROTOCOL_VERSION,
            id,
            ok: false,
            exit_code,
            text: String::new(),
            untrusted: false,
            data: serde_json::json!({ "error": msg }),
            error: Some(msg),
            events: Vec::new(),
            errors: Vec::new(),
            modal: None,
        }
    }
}

/// Metadata written to `<session_dir>/<name>.meta.json` while a daemon runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub pid: u32,
    pub session: String,
    pub started_at_unix: u64,
    #[serde(default)]
    pub ws: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub url: String,
}
