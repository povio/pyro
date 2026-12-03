//! Accessibility snapshot formatting (`-i`, `-c`, `-d`, `--max-chars`) and
//! `diff snapshot` line diffing on top of Pyro's `aria_snapshot.rs` AI-mode JSON tree.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Options for rendering an accessibility snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotOptions {
    /// Only include interactive elements (links, buttons, inputs, controls, pointer-clickable nodes).
    #[serde(default)]
    pub interactive: bool,
    /// Compact mode: prune empty structural wrappers.
    #[serde(default)]
    pub compact: bool,
    /// Maximum nesting depth (None = unlimited).
    #[serde(default)]
    pub depth: Option<usize>,
    /// Maximum output characters (default 100_000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// Metadata recorded for each ref in the most recent snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefInfo {
    pub ref_id: String,
    pub role: String,
    pub name: String,
}

/// Rendered snapshot plus its ref map.
#[derive(Debug, Clone)]
pub struct RenderedSnapshot {
    pub text: String,
    pub refs: HashMap<String, RefInfo>,
    pub truncated: bool,
}

const INTERACTIVE_ROLES: &[&str] = &[
    "link",
    "button",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "switch",
    "combobox",
    "listbox",
    "option",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "slider",
    "spinbutton",
    "tab",
    "treeitem",
    "select",
    "input",
];

fn is_interactive(node: &Value) -> bool {
    let role = node.get("role").and_then(Value::as_str).unwrap_or("");
    if INTERACTIVE_ROLES.contains(&role) {
        return true;
    }
    if node.get("cursor").and_then(Value::as_str) == Some("pointer") {
        return true;
    }
    false
}

/// Render an AI-mode ARIA tree (as returned by `Pyro.run` `read: "aria", mode: "ai"`)
/// into compact `agent-browser`-style text and a ref map.
pub fn render_snapshot(tree: &Value, opts: &SnapshotOptions) -> RenderedSnapshot {
    let mut lines: Vec<String> = Vec::new();
    let mut refs: HashMap<String, RefInfo> = HashMap::new();
    let max_chars = opts.max_chars.unwrap_or(100_000);

    if opts.interactive {
        collect_interactive(tree, opts.depth, 0, &mut lines, &mut refs);
    } else {
        render_node(tree, opts, 0, &mut lines, &mut refs);
    }

    let mut text = lines.join("\n");
    let mut truncated = false;
    if text.len() > max_chars {
        let mut cut = max_chars;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (snapshot truncated; use -i, -c, -d, or -s to narrow)");
        truncated = true;
    }

    RenderedSnapshot { text, refs, truncated }
}

fn collect_interactive(
    node: &Value,
    max_depth: Option<usize>,
    depth: usize,
    lines: &mut Vec<String>,
    refs: &mut HashMap<String, RefInfo>,
) {
    if let Some(limit) = max_depth {
        if depth > limit {
            return;
        }
    }
    if let Some(obj) = node.as_object() {
        let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
        let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
        let ref_id = obj.get("ref").and_then(Value::as_str);

        if role != "fragment" && is_interactive(node) {
            if let Some(r) = ref_id {
                refs.insert(
                    r.to_string(),
                    RefInfo {
                        ref_id: r.to_string(),
                        role: role.to_string(),
                        name: name.to_string(),
                    },
                );
            }
            lines.push(format_node_line(node, 0, true));
        }

        if let Some(children) = obj.get("children").and_then(Value::as_array) {
            let next_depth = if role == "fragment" { depth } else { depth + 1 };
            for child in children {
                if child.is_object() {
                    collect_interactive(child, max_depth, next_depth, lines, refs);
                }
            }
        }
    }
}

fn render_node(
    node: &Value,
    opts: &SnapshotOptions,
    depth: usize,
    lines: &mut Vec<String>,
    refs: &mut HashMap<String, RefInfo>,
) {
    if let Some(limit) = opts.depth {
        if depth > limit {
            return;
        }
    }
    match node {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                let indent = "  ".repeat(depth);
                lines.push(format!("{indent}- text: {}", quote_if_needed(trimmed)));
            }
        }
        Value::Object(obj) => {
            let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
            let ref_id = obj.get("ref").and_then(Value::as_str);
            let children = obj.get("children").and_then(Value::as_array);

            if role == "fragment" {
                if let Some(children) = children {
                    for child in children {
                        render_node(child, opts, depth, lines, refs);
                    }
                }
                return;
            }

            if let Some(r) = ref_id {
                refs.insert(
                    r.to_string(),
                    RefInfo {
                        ref_id: r.to_string(),
                        role: role.to_string(),
                        name: name.to_string(),
                    },
                );
            }

            // Compact mode: skip anonymous generic wrappers by promoting their children.
            let skip_wrapper = opts.compact
                && role == "generic"
                && name.is_empty()
                && !is_interactive(node)
                && obj.get("active").and_then(Value::as_bool) != Some(true);

            if skip_wrapper {
                if let Some(children) = children {
                    for child in children {
                        render_node(child, opts, depth, lines, refs);
                    }
                }
                return;
            }

            // Inline single text child when node has no name.
            if let Some(children) = children {
                if children.len() == 1 {
                    if let Some(Value::String(text)) = children.first() {
                        let t = text.trim();
                        if !t.is_empty() && name.is_empty() {
                            let mut line = format_node_line(node, depth, false);
                            line.push_str(": ");
                            line.push_str(&quote_if_needed(t));
                            lines.push(line);
                            return;
                        }
                    }
                }
            }

            let line = format_node_line(node, depth, false);
            lines.push(line);
            if let Some(children) = children {
                for child in children {
                    render_node(child, opts, depth + 1, lines, refs);
                }
            }
        }
        _ => {}
    }
}

fn format_node_line(node: &Value, depth: usize, ref_first: bool) -> String {
    let role = node.get("role").and_then(Value::as_str).unwrap_or("generic");
    let name = node.get("name").and_then(Value::as_str).unwrap_or("");
    let ref_id = node.get("ref").and_then(Value::as_str);

    let mut attrs: Vec<String> = Vec::new();
    if let Some(level) = node.get("level").and_then(Value::as_u64) {
        attrs.push(format!("level={level}"));
    }
    if let Some(checked) = node.get("checked") {
        match checked {
            Value::Bool(true) => attrs.push("checked".into()),
            Value::String(s) if s == "mixed" => attrs.push("checked=mixed".into()),
            _ => {}
        }
    }
    if node.get("disabled").and_then(Value::as_bool) == Some(true) {
        attrs.push("disabled".into());
    }
    if let Some(expanded) = node.get("expanded").and_then(Value::as_bool) {
        attrs.push(if expanded { "expanded".into() } else { "collapsed".into() });
    }
    if node.get("selected").and_then(Value::as_bool) == Some(true) {
        attrs.push("selected".into());
    }
    if node.get("pressed").and_then(Value::as_bool) == Some(true) {
        attrs.push("pressed".into());
    }
    if node.get("active").and_then(Value::as_bool) == Some(true) {
        attrs.push("focused".into());
    }
    if let Some(props) = node.get("props").and_then(Value::as_object) {
        if let Some(ph) = props.get("placeholder").and_then(Value::as_str) {
            if !ph.is_empty() {
                attrs.push(format!("placeholder={}", quote_if_needed(ph)));
            }
        }
        if let Some(url) = props.get("url").and_then(Value::as_str) {
            if !url.is_empty() {
                attrs.push(format!("url={url}"));
            }
        }
    }

    let attr_str = if attrs.is_empty() {
        String::new()
    } else {
        format!(" [{}]", attrs.join(" "))
    };
    let name_str = if name.is_empty() {
        String::new()
    } else {
        format!(" {}", quote_if_needed(name))
    };

    if ref_first {
        let prefix = ref_id.map(|r| format!("@{r} ")).unwrap_or_default();
        format!("{prefix}[{role}]{name_str}{attr_str}")
    } else {
        let indent = "  ".repeat(depth);
        let ref_tag = ref_id.map(|r| format!(" [ref=@{r}]")).unwrap_or_default();
        format!("{indent}- {role}{name_str}{ref_tag}{attr_str}")
    }
}

fn quote_if_needed(s: &str) -> String {
    let clean = s.replace('\n', " ").replace('\r', "");
    format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Produce a compact unified-style line diff between two snapshots.
/// Returns `(diff_text, changed)`.
pub fn diff_snapshots(previous: &str, current: &str) -> (String, bool) {
    if previous == current {
        return ("(no changes)".to_string(), false);
    }
    let old_lines: Vec<&str> = previous.lines().collect();
    let new_lines: Vec<&str> = current.lines().collect();

    // LCS-based diff capped for very large snapshots so diff stays fast.
    if old_lines.len().saturating_mul(new_lines.len()) > 250_000 {
        let old_set: std::collections::HashSet<&str> = old_lines.iter().copied().collect();
        let new_set: std::collections::HashSet<&str> = new_lines.iter().copied().collect();
        let mut out = Vec::new();
        for l in &old_lines {
            if !new_set.contains(l) {
                out.push(format!("- {l}"));
            }
        }
        for l in &new_lines {
            if !old_set.contains(l) {
                out.push(format!("+ {l}"));
            }
        }
        return (out.join("\n"), true);
    }

    let n = old_lines.len();
    let m = new_lines.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            if old_lines[i] == new_lines[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old_lines[i] == new_lines[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(format!("- {}", old_lines[i]));
            i += 1;
        } else {
            out.push(format!("+ {}", new_lines[j]));
            j += 1;
        }
    }
    while i < n {
        out.push(format!("- {}", old_lines[i]));
        i += 1;
    }
    while j < m {
        out.push(format!("+ {}", new_lines[j]));
        j += 1;
    }
    (out.join("\n"), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interactive_snapshot_extracts_refs() {
        let tree = json!({
            "role": "fragment",
            "name": "",
            "children": [
                { "role": "heading", "name": "Welcome", "level": 1, "children": [] },
                { "role": "button", "name": "Sign in", "ref": "e1", "children": [] },
                { "role": "textbox", "name": "Email", "ref": "e2", "props": { "placeholder": "you@example.com" }, "children": [] }
            ]
        });
        let snap = render_snapshot(
            &tree,
            &SnapshotOptions {
                interactive: true,
                ..Default::default()
            },
        );
        assert!(snap.text.contains("@e1 [button] \"Sign in\""));
        assert!(snap.text.contains("@e2 [textbox] \"Email\""));
        assert!(!snap.text.contains("Welcome"));
        assert_eq!(snap.refs.len(), 2);
    }

    #[test]
    fn diff_detects_added_and_removed_lines() {
        let (diff, changed) = diff_snapshots("@e1 [button] \"Login\"\n@e2 [link] \"Help\"", "@e1 [button] \"Logout\"\n@e2 [link] \"Help\"");
        assert!(changed);
        assert!(diff.contains("- @e1 [button] \"Login\""));
        assert!(diff.contains("+ @e1 [button] \"Logout\""));
    }
}
