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
    let max_chars = opts.max_chars.unwrap_or(100_000);
    let mut text = String::with_capacity(max_chars.min(4096));
    let mut refs: HashMap<String, RefInfo> = HashMap::new();
    let mut truncated = false;

    if opts.interactive {
        collect_interactive(tree, opts.depth, 0, max_chars, &mut text, &mut refs, &mut truncated);
    } else {
        render_node(tree, opts, 0, max_chars, &mut text, &mut refs, &mut truncated);
    }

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

fn push_indent(out: &mut String, depth: usize) {
    const SPACES: &str = "                                ";
    let mut rem = depth * 2;
    while rem > 0 {
        let n = rem.min(SPACES.len());
        out.push_str(&SPACES[..n]);
        rem -= n;
    }
}

fn collect_interactive(
    node: &Value,
    max_depth: Option<usize>,
    depth: usize,
    max_chars: usize,
    out: &mut String,
    refs: &mut HashMap<String, RefInfo>,
    truncated: &mut bool,
) {
    if out.len() > max_chars {
        *truncated = true;
        return;
    }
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
            if !out.is_empty() {
                out.push('\n');
            }
            write_node_line(out, node, 0, true);
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
        }

        if let Some(children) = obj.get("children").and_then(Value::as_array) {
            let next_depth = if role == "fragment" { depth } else { depth + 1 };
            for child in children {
                if *truncated {
                    return;
                }
                if child.is_object() {
                    collect_interactive(child, max_depth, next_depth, max_chars, out, refs, truncated);
                }
            }
        }
    }
}

fn render_node(
    node: &Value,
    opts: &SnapshotOptions,
    depth: usize,
    max_chars: usize,
    out: &mut String,
    refs: &mut HashMap<String, RefInfo>,
    truncated: &mut bool,
) {
    if out.len() > max_chars {
        *truncated = true;
        return;
    }
    if let Some(limit) = opts.depth {
        if depth > limit {
            return;
        }
    }
    match node {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                push_indent(out, depth);
                out.push_str("- text: ");
                push_quoted(out, trimmed);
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
                        if *truncated {
                            return;
                        }
                        render_node(child, opts, depth, max_chars, out, refs, truncated);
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
                        if *truncated {
                            return;
                        }
                        render_node(child, opts, depth, max_chars, out, refs, truncated);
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
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            write_node_line(out, node, depth, false);
                            out.push_str(": ");
                            push_quoted(out, t);
                            return;
                        }
                    }
                }
            }

            if !out.is_empty() {
                out.push('\n');
            }
            write_node_line(out, node, depth, false);
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
            if let Some(children) = children {
                for child in children {
                    if *truncated {
                        return;
                    }
                    render_node(child, opts, depth + 1, max_chars, out, refs, truncated);
                }
            }
        }
        _ => {}
    }
}

fn write_node_line(out: &mut String, node: &Value, depth: usize, ref_first: bool) {
    use std::fmt::Write as _;

    let role = node.get("role").and_then(Value::as_str).unwrap_or("generic");
    let name = node.get("name").and_then(Value::as_str).unwrap_or("");
    let ref_id = node.get("ref").and_then(Value::as_str);

    if ref_first {
        if let Some(r) = ref_id {
            out.push('@');
            out.push_str(r);
            out.push(' ');
        }
        out.push('[');
        out.push_str(role);
        out.push(']');
    } else {
        push_indent(out, depth);
        out.push_str("- ");
        out.push_str(role);
    }

    if !name.is_empty() {
        out.push(' ');
        push_quoted(out, name);
    }

    if !ref_first {
        if let Some(r) = ref_id {
            out.push_str(" [ref=@");
            out.push_str(r);
            out.push(']');
        }
    }

    // Stream attributes directly into `out` without intermediate Vec<String>.
    let mut has_attr = false;
    let open_attr = |out: &mut String, has_attr: &mut bool| {
        if *has_attr {
            out.push(' ');
        } else {
            out.push_str(" [");
            *has_attr = true;
        }
    };

    if let Some(level) = node.get("level").and_then(Value::as_u64) {
        open_attr(out, &mut has_attr);
        let _ = write!(out, "level={level}");
    }
    if let Some(checked) = node.get("checked") {
        match checked {
            Value::Bool(true) => {
                open_attr(out, &mut has_attr);
                out.push_str("checked");
            }
            Value::String(s) if s == "mixed" => {
                open_attr(out, &mut has_attr);
                out.push_str("checked=mixed");
            }
            _ => {}
        }
    }
    if node.get("disabled").and_then(Value::as_bool) == Some(true) {
        open_attr(out, &mut has_attr);
        out.push_str("disabled");
    }
    if let Some(expanded) = node.get("expanded").and_then(Value::as_bool) {
        open_attr(out, &mut has_attr);
        out.push_str(if expanded { "expanded" } else { "collapsed" });
    }
    if node.get("selected").and_then(Value::as_bool) == Some(true) {
        open_attr(out, &mut has_attr);
        out.push_str("selected");
    }
    if node.get("pressed").and_then(Value::as_bool) == Some(true) {
        open_attr(out, &mut has_attr);
        out.push_str("pressed");
    }
    if node.get("active").and_then(Value::as_bool) == Some(true) {
        open_attr(out, &mut has_attr);
        out.push_str("focused");
    }
    if let Some(props) = node.get("props").and_then(Value::as_object) {
        if let Some(ph) = props.get("placeholder").and_then(Value::as_str) {
            if !ph.is_empty() {
                open_attr(out, &mut has_attr);
                out.push_str("placeholder=");
                push_quoted(out, ph);
            }
        }
        if let Some(url) = props.get("url").and_then(Value::as_str) {
            if !url.is_empty() {
                open_attr(out, &mut has_attr);
                out.push_str("url=");
                out.push_str(url);
            }
        }
    }
    if has_attr {
        out.push(']');
    }
}

fn push_quoted(out: &mut String, s: &str) {
    out.push('"');
    if !s.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\\' | b'"')) {
        out.push_str(s);
    } else {
        for ch in s.chars() {
            match ch {
                '\n' => out.push(' '),
                '\r' => {}
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                _ => out.push(ch),
            }
        }
    }
    out.push('"');
}

/// Produce a compact unified-style line diff between two snapshots.
/// Returns `(diff_text, changed)`.
pub fn diff_snapshots(previous: &str, current: &str) -> (String, bool) {
    if previous == current {
        return ("(no changes)".to_string(), false);
    }
    let old_lines: Vec<&str> = previous.lines().collect();
    let new_lines: Vec<&str> = current.lines().collect();

    // Trim common prefix and suffix in O(N) before running LCS.
    let mut prefix = 0;
    let min_len = old_lines.len().min(new_lines.len());
    while prefix < min_len && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    let old_mid = &old_lines[prefix..old_end];
    let new_mid = &new_lines[prefix..new_end];

    let mut out = String::new();
    let push_line = |out: &mut String, sign: &str, line: &str| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(sign);
        out.push_str(line);
    };

    // LCS-based diff capped for very large changed regions so diff stays fast.
    if old_mid.len().saturating_mul(new_mid.len()) > 250_000 {
        let old_set: std::collections::HashSet<&str> = old_mid.iter().copied().collect();
        let new_set: std::collections::HashSet<&str> = new_mid.iter().copied().collect();
        for l in old_mid {
            if !new_set.contains(l) {
                push_line(&mut out, "- ", l);
            }
        }
        for l in new_mid {
            if !old_set.contains(l) {
                push_line(&mut out, "+ ", l);
            }
        }
        return (out, true);
    }

    let n = old_mid.len();
    let m = new_mid.len();
    let cols = m + 1;
    let mut dp = vec![0u32; (n + 1) * cols];
    for i in (0..n).rev() {
        let row = i * cols;
        let next_row = (i + 1) * cols;
        for j in (0..m).rev() {
            if old_mid[i] == new_mid[j] {
                dp[row + j] = dp[next_row + j + 1] + 1;
            } else {
                dp[row + j] = dp[next_row + j].max(dp[row + j + 1]);
            }
        }
    }

    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old_mid[i] == new_mid[j] {
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + j + 1] {
            push_line(&mut out, "- ", old_mid[i]);
            i += 1;
        } else {
            push_line(&mut out, "+ ", new_mid[j]);
            j += 1;
        }
    }
    while i < n {
        push_line(&mut out, "- ", old_mid[i]);
        i += 1;
    }
    while j < m {
        push_line(&mut out, "+ ", new_mid[j]);
        j += 1;
    }
    (out, true)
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
