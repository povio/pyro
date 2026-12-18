//! NDJSON wire protocol between the `pyro` CLI client and the per-session daemon.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;

fn default_true() -> bool {
    true
}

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
    /// If true, wrap untrusted page content in a randomized fence.
    #[serde(default)]
    pub fence: bool,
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
    pub proxy_bypass: Option<String>,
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

/// Session-level flags explicitly passed on a CLI invocation (checked against
/// the running daemon's active configuration for mismatch warnings).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExplicitInitOptions {
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub proxy_bypass: Option<String>,
    #[serde(default)]
    pub viewport: Option<(u32, u32)>,
    #[serde(default)]
    pub device_scale_factor: Option<f64>,
    #[serde(default)]
    pub user_agent: Option<String>,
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
    /// Session-level options explicitly supplied on this CLI invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_init: Option<ExplicitInitOptions>,
    /// Working directory of the CLI caller (for relative output/upload paths).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Whether the caller needs structured `CommandResponse.data` (true for `--json`).
    /// When false (default text CLI mode), the daemon may omit `data` to skip serializing
    /// large snapshot/ref payloads that the CLI discards.
    #[serde(default = "default_true")]
    pub want_data: bool,
}

/// Zero-copy structured `data` payloads serialized directly on the wire without
/// intermediate `serde_json::Value` trees or duplicate snapshot string clones.
#[derive(Debug, Clone)]
pub enum DeferredData {
    Raw(Box<RawValue>),
    Snapshot {
        url: String,
        title: String,
        refs: Option<Box<RawValue>>,
        truncated: bool,
    },
    Diff {
        changed: bool,
        refs: Option<Box<RawValue>>,
    },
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
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
    /// Zero-copy deferred payload taking precedence over `data` when writing JSON.
    #[serde(skip)]
    pub deferred_data: Option<DeferredData>,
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
    /// Whether the daemon requires fencing untrusted output.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fence: bool,
    /// Non-fatal warnings (e.g., session flag mismatch with running daemon).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireCommandResponse<'a> {
    v: u32,
    id: u64,
    ok: bool,
    exit_code: u8,
    text: &'a str,
    untrusted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<WireData<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    events: &'a Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: &'a Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modal: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    fence: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: &'a Vec<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum WireData<'a> {
    Raw(&'a RawValue),
    Value(&'a Value),
    Snapshot {
        url: &'a str,
        title: &'a str,
        snapshot: &'a str,
        refs: &'a RawValue,
        truncated: bool,
    },
    Diff {
        changed: bool,
        diff: &'a str,
        refs: &'a RawValue,
    },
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
            deferred_data: None,
            error: None,
            events: Vec::new(),
            errors: Vec::new(),
            modal: None,
            fence: false,
            warnings: Vec::new(),
        }
    }

    pub fn ok_untrusted(id: u64, text: impl Into<String>, data: Value) -> Self {
        let mut r = Self::ok(id, text, data);
        r.untrusted = true;
        r
    }

    pub fn ok_untrusted_deferred(
        id: u64,
        text: impl Into<String>,
        deferred_data: Option<DeferredData>,
    ) -> Self {
        let mut r = Self::ok(id, text, Value::Null);
        r.untrusted = true;
        r.deferred_data = deferred_data;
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
            deferred_data: None,
            error: Some(msg),
            events: Vec::new(),
            errors: Vec::new(),
            modal: None,
            fence: false,
            warnings: Vec::new(),
        }
    }

    /// Serialize this response to JSON into `out`, emitting `deferred_data` directly when present
    /// and omitting `"data"` when null/absent.
    pub fn write_json(&self, out: &mut Vec<u8>) -> Result<(), serde_json::Error> {
        let empty_refs;
        let data = if let Some(ref def) = self.deferred_data {
            match def {
                DeferredData::Raw(raw) => Some(WireData::Raw(raw.as_ref())),
                DeferredData::Snapshot {
                    url,
                    title,
                    refs,
                    truncated,
                } => {
                    let refs_ref = match refs.as_deref() {
                        Some(r) => r,
                        None => {
                            empty_refs = RawValue::from_string("{}".to_string()).unwrap();
                            empty_refs.as_ref()
                        }
                    };
                    Some(WireData::Snapshot {
                        url,
                        title,
                        snapshot: &self.text,
                        refs: refs_ref,
                        truncated: *truncated,
                    })
                }
                DeferredData::Diff { changed, refs } => {
                    let refs_ref = match refs.as_deref() {
                        Some(r) => r,
                        None => {
                            empty_refs = RawValue::from_string("{}".to_string()).unwrap();
                            empty_refs.as_ref()
                        }
                    };
                    Some(WireData::Diff {
                        changed: *changed,
                        diff: &self.text,
                        refs: refs_ref,
                    })
                }
            }
        } else if !self.data.is_null() {
            Some(WireData::Value(&self.data))
        } else {
            None
        };
        let wire = WireCommandResponse {
            v: self.v,
            id: self.id,
            ok: self.ok,
            exit_code: self.exit_code,
            text: &self.text,
            untrusted: self.untrusted,
            data,
            error: self.error.as_deref(),
            events: &self.events,
            errors: &self.errors,
            modal: self.modal.as_deref(),
            fence: self.fence,
            warnings: &self.warnings,
        };
        serde_json::to_writer(out, &wire)
    }

    /// Serialize this response into a `Box<RawValue>` for embedding inside `batch` results.
    pub fn to_raw_value(&self) -> Result<Box<RawValue>, serde_json::Error> {
        let mut buf = Vec::with_capacity(self.text.len() + 128);
        self.write_json(&mut buf)?;
        let s = String::from_utf8(buf).expect("serde_json emits valid UTF-8");
        RawValue::from_string(s)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_json_handles_deferred_snapshot_diff_raw_and_omitted_data() {
        let refs = RawValue::from_string(r#"{"e1":{"role":"button","name":"Go"}}"#.into()).unwrap();
        let snap = CommandResponse::ok_untrusted_deferred(
            7,
            "- button \"Go\" [ref=@e1]",
            Some(DeferredData::Snapshot {
                url: "https://example.com".into(),
                title: "Example".into(),
                refs: Some(refs.clone()),
                truncated: false,
            }),
        );
        let mut buf = Vec::new();
        snap.write_json(&mut buf).unwrap();
        let parsed: CommandResponse = serde_json::from_slice(&buf).unwrap();
        assert!(parsed.ok);
        assert!(parsed.untrusted);
        assert_eq!(parsed.id, 7);
        assert_eq!(parsed.text, "- button \"Go\" [ref=@e1]");
        assert_eq!(parsed.data["url"], "https://example.com");
        assert_eq!(parsed.data["title"], "Example");
        assert_eq!(parsed.data["snapshot"], "- button \"Go\" [ref=@e1]");
        assert_eq!(parsed.data["refs"]["e1"]["role"], "button");
        assert_eq!(parsed.data["truncated"], false);

        let diff = CommandResponse::ok_untrusted_deferred(
            8,
            "+ line2",
            Some(DeferredData::Diff {
                changed: true,
                refs: Some(refs),
            }),
        );
        let raw_diff = diff.to_raw_value().unwrap();
        let parsed_diff: CommandResponse = serde_json::from_str(raw_diff.get()).unwrap();
        assert_eq!(parsed_diff.data["changed"], true);
        assert_eq!(parsed_diff.data["diff"], "+ line2");
        assert_eq!(parsed_diff.data["refs"]["e1"]["name"], "Go");

        let no_data = CommandResponse::ok_untrusted_deferred(9, "text only", None);
        buf.clear();
        no_data.write_json(&mut buf).unwrap();
        let raw_str = std::str::from_utf8(&buf).unwrap();
        assert!(!raw_str.contains("\"data\""));

        let req_default: CommandRequest =
            serde_json::from_str(r#"{"v":1,"id":1,"cmd":"snapshot"}"#).unwrap();
        assert!(req_default.want_data);
    }
}
