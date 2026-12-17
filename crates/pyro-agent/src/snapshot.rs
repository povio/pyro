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

#[inline]
fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "link"
            | "button"
            | "textbox"
            | "searchbox"
            | "checkbox"
            | "radio"
            | "switch"
            | "combobox"
            | "listbox"
            | "option"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "slider"
            | "spinbutton"
            | "tab"
            | "treeitem"
            | "select"
            | "input"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckedState {
    None,
    True,
    Mixed,
}

/// Single-pass extracted view of an ARIA JSON node object, avoiding repeated
/// `BTreeMap::get` lookups per node.
struct ParsedNode<'a> {
    role: Option<&'a str>,
    name: &'a str,
    ref_id: Option<&'a str>,
    children: Option<&'a [Value]>,
    pointer: bool,
    active: bool,
    disabled: bool,
    selected: bool,
    pressed: bool,
    expanded: Option<bool>,
    level: Option<u64>,
    checked: CheckedState,
    placeholder: Option<&'a str>,
    url: Option<&'a str>,
    has_attr: bool,
}

#[inline]
fn parse_node_obj(obj: &serde_json::Map<String, Value>) -> ParsedNode<'_> {
    let mut n = ParsedNode {
        role: None,
        name: "",
        ref_id: None,
        children: None,
        pointer: false,
        active: false,
        disabled: false,
        selected: false,
        pressed: false,
        expanded: None,
        level: None,
        checked: CheckedState::None,
        placeholder: None,
        url: None,
        has_attr: false,
    };
    for (k, v) in obj {
        match k.as_str() {
            "role" => n.role = v.as_str(),
            "name" => {
                if let Some(s) = v.as_str() {
                    n.name = s;
                }
            }
            "ref" => n.ref_id = v.as_str(),
            "children" => n.children = v.as_array().map(Vec::as_slice),
            "cursor" => n.pointer = v.as_str() == Some("pointer"),
            "active" => {
                if v.as_bool() == Some(true) {
                    n.active = true;
                    n.has_attr = true;
                }
            }
            "disabled" => {
                if v.as_bool() == Some(true) {
                    n.disabled = true;
                    n.has_attr = true;
                }
            }
            "selected" => {
                if v.as_bool() == Some(true) {
                    n.selected = true;
                    n.has_attr = true;
                }
            }
            "pressed" => {
                if v.as_bool() == Some(true) {
                    n.pressed = true;
                    n.has_attr = true;
                }
            }
            "expanded" => {
                if let Some(b) = v.as_bool() {
                    n.expanded = Some(b);
                    n.has_attr = true;
                }
            }
            "level" => {
                if let Some(l) = v.as_u64() {
                    n.level = Some(l);
                    n.has_attr = true;
                }
            }
            "checked" => match v {
                Value::Bool(true) => {
                    n.checked = CheckedState::True;
                    n.has_attr = true;
                }
                Value::String(s) if s == "mixed" => {
                    n.checked = CheckedState::Mixed;
                    n.has_attr = true;
                }
                _ => {}
            },
            "props" => {
                if let Some(props) = v.as_object() {
                    for (pk, pv) in props {
                        match pk.as_str() {
                            "placeholder" => {
                                if let Some(s) = pv.as_str() {
                                    if !s.is_empty() {
                                        n.placeholder = Some(s);
                                        n.has_attr = true;
                                    }
                                }
                            }
                            "url" => {
                                if let Some(s) = pv.as_str() {
                                    if !s.is_empty() {
                                        n.url = Some(s);
                                        n.has_attr = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    n
}

#[inline]
fn is_interactive_parsed(n: &ParsedNode<'_>, role: &str) -> bool {
    n.pointer || is_interactive_role(role)
}

/// Render an AI-mode ARIA tree (as returned by `Pyro.run` `read: "aria", mode: "ai"`)
/// into compact `agent-browser`-style text and a ref map.
pub fn render_snapshot(tree: &Value, opts: &SnapshotOptions) -> RenderedSnapshot {
    render_snapshot_inner(tree, opts, true)
}

/// Render an AI-mode ARIA tree into text only, skipping `refs` map allocation.
pub fn render_snapshot_text(tree: &Value, opts: &SnapshotOptions) -> (String, bool) {
    let r = render_snapshot_inner(tree, opts, false);
    (r.text, r.truncated)
}

fn render_snapshot_inner(tree: &Value, opts: &SnapshotOptions, collect_refs: bool) -> RenderedSnapshot {
    let max_chars = opts.max_chars.unwrap_or(100_000);
    let mut text = String::with_capacity(max_chars.min(8192));
    let mut refs: HashMap<String, RefInfo> = if collect_refs {
        HashMap::with_capacity(256)
    } else {
        HashMap::new()
    };
    let mut truncated = false;
    let mut refs_opt = collect_refs.then_some(&mut refs);

    if opts.interactive {
        collect_interactive(tree, opts.depth, 0, max_chars, &mut text, &mut refs_opt, &mut truncated);
    } else {
        render_node(tree, opts, 0, max_chars, &mut text, &mut refs_opt, &mut truncated);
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
    refs: &mut Option<&mut HashMap<String, RefInfo>>,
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
        let n = parse_node_obj(obj);
        let role = n.role.unwrap_or("");

        if role != "fragment" && is_interactive_parsed(&n, role) {
            if let Some(r) = n.ref_id {
                if let Some(map) = refs.as_deref_mut() {
                    map.insert(
                        r.to_string(),
                        RefInfo {
                            ref_id: r.to_string(),
                            role: role.to_string(),
                            name: n.name.to_string(),
                        },
                    );
                }
            }
            if !out.is_empty() {
                out.push('\n');
            }
            write_node_line(out, &n, 0, true);
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
        }

        if let Some(children) = n.children {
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
    refs: &mut Option<&mut HashMap<String, RefInfo>>,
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
            let n = parse_node_obj(obj);
            let role = n.role.unwrap_or("");

            if role == "fragment" {
                if let Some(children) = n.children {
                    for child in children {
                        if *truncated {
                            return;
                        }
                        render_node(child, opts, depth, max_chars, out, refs, truncated);
                    }
                }
                return;
            }

            if let Some(r) = n.ref_id {
                if let Some(map) = refs.as_deref_mut() {
                    map.insert(
                        r.to_string(),
                        RefInfo {
                            ref_id: r.to_string(),
                            role: role.to_string(),
                            name: n.name.to_string(),
                        },
                    );
                }
            }

            // Compact mode: skip anonymous generic wrappers by promoting their children.
            let skip_wrapper = opts.compact
                && role == "generic"
                && n.name.is_empty()
                && !n.pointer
                && !n.active;

            if skip_wrapper {
                if let Some(children) = n.children {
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
            if let Some(children) = n.children {
                if children.len() == 1 {
                    if let Some(Value::String(text)) = children.first() {
                        let t = text.trim();
                        if !t.is_empty() && n.name.is_empty() {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            write_node_line(out, &n, depth, false);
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
            write_node_line(out, &n, depth, false);
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
            if let Some(children) = n.children {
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

fn write_node_line(out: &mut String, n: &ParsedNode<'_>, depth: usize, ref_first: bool) {
    use std::fmt::Write as _;

    let role = n.role.unwrap_or("generic");
    if ref_first {
        if let Some(r) = n.ref_id {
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

    if !n.name.is_empty() {
        out.push(' ');
        push_quoted(out, n.name);
    }

    if !ref_first {
        if let Some(r) = n.ref_id {
            out.push_str(" [ref=@");
            out.push_str(r);
            out.push(']');
        }
    }

    if !n.has_attr {
        return;
    }

    let mut opened = false;
    let open_attr = |out: &mut String, opened: &mut bool| {
        if *opened {
            out.push(' ');
        } else {
            out.push_str(" [");
            *opened = true;
        }
    };

    if let Some(level) = n.level {
        open_attr(out, &mut opened);
        let _ = write!(out, "level={level}");
    }
    match n.checked {
        CheckedState::True => {
            open_attr(out, &mut opened);
            out.push_str("checked");
        }
        CheckedState::Mixed => {
            open_attr(out, &mut opened);
            out.push_str("checked=mixed");
        }
        CheckedState::None => {}
    }
    if n.disabled {
        open_attr(out, &mut opened);
        out.push_str("disabled");
    }
    if let Some(expanded) = n.expanded {
        open_attr(out, &mut opened);
        out.push_str(if expanded { "expanded" } else { "collapsed" });
    }
    if n.selected {
        open_attr(out, &mut opened);
        out.push_str("selected");
    }
    if n.pressed {
        open_attr(out, &mut opened);
        out.push_str("pressed");
    }
    if n.active {
        open_attr(out, &mut opened);
        out.push_str("focused");
    }
    if let Some(ph) = n.placeholder {
        open_attr(out, &mut opened);
        out.push_str("placeholder=");
        push_quoted(out, ph);
    }
    if let Some(url) = n.url {
        open_attr(out, &mut opened);
        out.push_str("url=");
        out.push_str(url);
    }
    if opened {
        out.push(']');
    }
}

fn push_quoted(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let repl = match b {
            b'\n' => " ",
            b'\r' => "",
            b'\\' => "\\\\",
            b'"' => "\\\"",
            _ => continue,
        };
        if start < i {
            out.push_str(&s[start..i]);
        }
        out.push_str(repl);
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

#[inline]
fn hash_line(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Find the byte-level common prefix and suffix on line boundaries using 8-byte
/// word comparisons before splitting into lines.
fn trim_common_lines<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let min_len = ab.len().min(bb.len());

    // 1. Common prefix in 8-byte chunks.
    let mut p = 0usize;
    while p + 8 <= min_len {
        let aw = u64::from_ne_bytes(ab[p..p + 8].try_into().unwrap());
        let bw = u64::from_ne_bytes(bb[p..p + 8].try_into().unwrap());
        if aw != bw {
            break;
        }
        p += 8;
    }
    while p < min_len && ab[p] == bb[p] {
        p += 1;
    }
    // Snap prefix back to line start (just after the previous '\n', or 0).
    let line_start = if p == ab.len() && p == bb.len() {
        p
    } else if (p == ab.len() || ab[p] == b'\n') && (p == bb.len() || bb[p] == b'\n') {
        // Exact line boundary match; include the '\n' if both have it.
        if p < min_len && ab[p] == b'\n' {
            p + 1
        } else {
            p
        }
    } else {
        match ab[..p].iter().rposition(|&c| c == b'\n') {
            Some(nl) => nl + 1,
            None => 0,
        }
    };

    let a_rem = &ab[line_start..];
    let b_rem = &bb[line_start..];
    let rem_min = a_rem.len().min(b_rem.len());

    // 2. Common suffix in 8-byte chunks.
    let mut s = 0usize;
    while s + 8 <= rem_min {
        let ai = a_rem.len() - s - 8;
        let bi = b_rem.len() - s - 8;
        let aw = u64::from_ne_bytes(a_rem[ai..ai + 8].try_into().unwrap());
        let bw = u64::from_ne_bytes(b_rem[bi..bi + 8].try_into().unwrap());
        if aw != bw {
            break;
        }
        s += 8;
    }
    while s < rem_min && a_rem[a_rem.len() - 1 - s] == b_rem[b_rem.len() - 1 - s] {
        s += 1;
    }

    // Snap suffix forward to a line boundary.
    let (a_end, b_end) = if s == 0 {
        (a_rem.len(), b_rem.len())
    } else {
        let a_cut = a_rem.len() - s;
        let b_cut = b_rem.len() - s;
        // Check if both cuts sit right at a line start (either index 0 or preceded by '\n').
        let a_at_bol = a_cut == 0 || a_rem[a_cut - 1] == b'\n';
        let b_at_bol = b_cut == 0 || b_rem[b_cut - 1] == b'\n';
        if a_at_bol && b_at_bol {
            (a_cut, b_cut)
        } else {
            // Advance past the next '\n' inside the common suffix.
            match a_rem[a_cut..].iter().position(|&c| c == b'\n') {
                Some(rel) => (a_cut + rel + 1, b_cut + rel + 1),
                None => (a_rem.len(), b_rem.len()),
            }
        }
    };

    (
        &a[line_start..line_start + a_end],
        &b[line_start..line_start + b_end],
    )
}

/// Produce a compact unified-style line diff between two snapshots.
/// Returns `(diff_text, changed)`.
pub fn diff_snapshots(previous: &str, current: &str) -> (String, bool) {
    if previous == current {
        return ("(no changes)".to_string(), false);
    }

    // Trim common prefix and suffix on line boundaries in O(N/8) word comparisons
    // before splitting into lines.
    let (prev_mid_str, curr_mid_str) = trim_common_lines(previous, current);

    let old_lines: Vec<&str> = prev_mid_str.lines().collect();
    let new_lines: Vec<&str> = curr_mid_str.lines().collect();

    // Final exact line trim (handles trailing newline differences cleanly).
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

    let n = old_mid.len();
    let m = new_mid.len();
    if n == 0 && m == 0 {
        return ("(no changes)".to_string(), false);
    }
    if n == 0 {
        for l in new_mid {
            push_line(&mut out, "+ ", l);
        }
        return (out, true);
    }
    if m == 0 {
        for l in old_mid {
            push_line(&mut out, "- ", l);
        }
        return (out, true);
    }

    // Fast stack-allocated Myers path for small edit distances (d <= 32):
    // zero heap allocations for `v`, `trace`, or line hashes.
    const SMALL_MAX_D: usize = 32;
    let small_limit = (n + m).min(SMALL_MAX_D);
    let n_i = n as isize;
    let m_i = m as isize;
    {
        const V_LEN: usize = 2 * SMALL_MAX_D + 1;
        const OFFSET: isize = SMALL_MAX_D as isize;
        let mut v = [0isize; V_LEN];
        // Flat trace buffer: row `d` has `2*d + 1` entries starting at `d * d`.
        // Sum_{d=0..32} (2d+1) = 33^2 = 1089 entries (~8.7 KB on stack).
        let mut trace = [0isize; (SMALL_MAX_D + 1) * (SMALL_MAX_D + 1)];
        let mut found_d: Option<usize> = None;

        for d in 0..=small_limit {
            let d_i = d as isize;
            for k in (-d_i..=d_i).step_by(2) {
                let k_idx = (k + OFFSET) as usize;
                let mut x = if d == 0 {
                    0
                } else if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                    v[k_idx + 1]
                } else {
                    v[k_idx - 1] + 1
                };
                let mut y = x - k;
                while x < n_i && y < m_i && old_mid[x as usize] == new_mid[y as usize] {
                    x += 1;
                    y += 1;
                }
                v[k_idx] = x;
                if x == n_i && y == m_i {
                    found_d = Some(d);
                    break;
                }
            }
            if found_d.is_some() {
                break;
            }
            let lo = (OFFSET - d_i) as usize;
            let width = 2 * d + 1;
            let row_start = d * d;
            trace[row_start..row_start + width].copy_from_slice(&v[lo..lo + width]);
        }

        if let Some(final_d) = found_d {
            let mut edits: Vec<(bool, &str)> = Vec::with_capacity(final_d);
            let mut x = n_i;
            let mut y = m_i;
            for d in (1..=final_d).rev() {
                let prev_d = d - 1;
                let row_start = prev_d * prev_d;
                let prev_v = &trace[row_start..row_start + 2 * prev_d + 1];
                let prev_offset = prev_d as isize;
                let d_i = d as isize;
                let k = x - y;
                let prev_k = if k == -d_i
                    || (k != d_i
                        && prev_v[(k - 1 + prev_offset) as usize]
                            < prev_v[(k + 1 + prev_offset) as usize])
                {
                    k + 1
                } else {
                    k - 1
                };
                let prev_x = prev_v[(prev_k + prev_offset) as usize];
                let prev_y = prev_x - prev_k;
                if x > prev_x && y > prev_y {
                    let snake = (x - prev_x).min(y - prev_y);
                    x -= snake;
                }
                if x == prev_x {
                    edits.push((true, new_mid[prev_y as usize]));
                } else {
                    edits.push((false, old_mid[prev_x as usize]));
                }
                x = prev_x;
                y = prev_y;
            }
            for (is_add, line) in edits.into_iter().rev() {
                push_line(&mut out, if is_add { "+ " } else { "- " }, line);
            }
            return (out, true);
        }
    }

    // Large-d fallback: Myers O((N + M) * D) with line hashes, capped at 512.
    let old_hashes: Vec<u64> = old_mid.iter().map(|s| hash_line(s)).collect();
    let new_hashes: Vec<u64> = new_mid.iter().map(|s| hash_line(s)).collect();

    let max_d = (n + m).min(512);
    let offset = max_d as isize;
    let mut v = vec![0isize; 2 * max_d + 1];
    let mut trace: Vec<isize> = Vec::with_capacity(64 * 64);
    let mut found_d: Option<usize> = None;

    for d in 0..=max_d {
        let d_i = d as isize;
        for k in (-d_i..=d_i).step_by(2) {
            let k_idx = (k + offset) as usize;
            let mut x = if d == 0 {
                0
            } else if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                v[k_idx + 1]
            } else {
                v[k_idx - 1] + 1
            };
            let mut y = x - k;
            while x < n_i
                && y < m_i
                && old_hashes[x as usize] == new_hashes[y as usize]
                && old_mid[x as usize] == new_mid[y as usize]
            {
                x += 1;
                y += 1;
            }
            v[k_idx] = x;
            if x == n_i && y == m_i {
                found_d = Some(d);
                break;
            }
        }
        if found_d.is_some() {
            break;
        }
        let lo = (offset - d_i) as usize;
        let hi = (offset + d_i) as usize;
        trace.extend_from_slice(&v[lo..=hi]);
    }

    let Some(final_d) = found_d else {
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
    };

    let mut edits: Vec<(bool, &str)> = Vec::with_capacity(final_d);
    let mut x = n_i;
    let mut y = m_i;
    for d in (1..=final_d).rev() {
        let prev_d = d - 1;
        let row_start = prev_d * prev_d;
        let prev_v = &trace[row_start..row_start + 2 * prev_d + 1];
        let prev_offset = prev_d as isize;
        let d_i = d as isize;
        let k = x - y;
        let prev_k = if k == -d_i
            || (k != d_i
                && prev_v[(k - 1 + prev_offset) as usize] < prev_v[(k + 1 + prev_offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + prev_offset) as usize];
        let prev_y = prev_x - prev_k;
        if x > prev_x && y > prev_y {
            let snake = (x - prev_x).min(y - prev_y);
            x -= snake;
        }
        if x == prev_x {
            edits.push((true, new_mid[prev_y as usize]));
        } else {
            edits.push((false, old_mid[prev_x as usize]));
        }
        x = prev_x;
        y = prev_y;
    }

    for (is_add, line) in edits.into_iter().rev() {
        push_line(&mut out, if is_add { "+ " } else { "- " }, line);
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

        let (same, ch2) = diff_snapshots("a\nb\nc", "a\nb\nc");
        assert!(!ch2);
        assert_eq!(same, "(no changes)");

        let (mid, ch3) = diff_snapshots("line1\nline2\nline3\nline4\nline5", "line1\nline2\nLINE3\nline4\nline5");
        assert!(ch3);
        assert_eq!(mid, "- line3\n+ LINE3");
    }
}
