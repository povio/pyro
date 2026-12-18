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

const F_HAS_ROLE: u16 = 1 << 0;
const F_CURSOR_POINTER: u16 = 1 << 1;
const F_CHECKED_TRUE: u16 = 1 << 2;
const F_CHECKED_MIXED: u16 = 1 << 3;
const F_DISABLED: u16 = 1 << 4;
const F_EXPANDED_SET: u16 = 1 << 5;
const F_EXPANDED_TRUE: u16 = 1 << 6;
const F_SELECTED: u16 = 1 << 7;
const F_PRESSED: u16 = 1 << 8;
const F_ACTIVE: u16 = 1 << 9;
const F_HAS_ATTR: u16 = 1 << 10;
const F_HAS_LEVEL: u16 = 1 << 11;

struct NodeFields<'a> {
    role: &'a str,
    name: &'a str,
    ref_id: Option<&'a str>,
    children: Option<&'a Vec<Value>>,
    placeholder: Option<&'a str>,
    url: Option<&'a str>,
    level: u32,
    flags: u16,
}

impl<'a> NodeFields<'a> {
    /// Extract all known ARIA node fields in a single linear pass over the
    /// `serde_json::Map` (`BTreeMap`), avoiding 4–15 separate tree lookups per node.
    #[inline]
    fn parse(obj: &'a serde_json::Map<String, Value>) -> Self {
        let mut f = Self {
            role: "",
            name: "",
            ref_id: None,
            children: None,
            placeholder: None,
            url: None,
            level: 0,
            flags: 0,
        };
        for (k, v) in obj {
            match k.as_str() {
                "role" => {
                    if let Some(s) = v.as_str() {
                        f.role = s;
                        f.flags |= F_HAS_ROLE;
                    }
                }
                "name" => {
                    if let Some(s) = v.as_str() {
                        f.name = s;
                    }
                }
                "ref" => {
                    f.ref_id = v.as_str();
                }
                "children" => {
                    f.children = v.as_array();
                }
                "cursor" => {
                    if v.as_str() == Some("pointer") {
                        f.flags |= F_CURSOR_POINTER;
                    }
                }
                "level" => {
                    if let Some(l) = v.as_u64() {
                        f.level = l.min(u32::MAX as u64) as u32;
                        f.flags |= F_HAS_LEVEL | F_HAS_ATTR;
                    }
                }
                "checked" => match v {
                    Value::Bool(true) => {
                        f.flags |= F_CHECKED_TRUE | F_HAS_ATTR;
                    }
                    Value::String(s) if s == "mixed" => {
                        f.flags |= F_CHECKED_MIXED | F_HAS_ATTR;
                    }
                    _ => {}
                },
                "disabled" => {
                    if v.as_bool() == Some(true) {
                        f.flags |= F_DISABLED | F_HAS_ATTR;
                    }
                }
                "expanded" => {
                    if let Some(e) = v.as_bool() {
                        f.flags |= F_EXPANDED_SET | F_HAS_ATTR | if e { F_EXPANDED_TRUE } else { 0 };
                    }
                }
                "selected" => {
                    if v.as_bool() == Some(true) {
                        f.flags |= F_SELECTED | F_HAS_ATTR;
                    }
                }
                "pressed" => {
                    if v.as_bool() == Some(true) {
                        f.flags |= F_PRESSED | F_HAS_ATTR;
                    }
                }
                "active" => {
                    if v.as_bool() == Some(true) {
                        f.flags |= F_ACTIVE | F_HAS_ATTR;
                    }
                }
                "props" => {
                    if let Value::Object(props) = v {
                        for (pk, pv) in props {
                            match pk.as_str() {
                                "placeholder" => {
                                    if let Some(ph) = pv.as_str() {
                                        if !ph.is_empty() {
                                            f.placeholder = Some(ph);
                                            f.flags |= F_HAS_ATTR;
                                        }
                                    }
                                }
                                "url" => {
                                    if let Some(u) = pv.as_str() {
                                        if !u.is_empty() {
                                            f.url = Some(u);
                                            f.flags |= F_HAS_ATTR;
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
        f
    }

    #[inline]
    fn is_interactive(&self) -> bool {
        (self.flags & F_CURSOR_POINTER) != 0 || is_interactive_role(self.role)
    }

    #[inline]
    fn display_role(&self) -> &'a str {
        if (self.flags & F_HAS_ROLE) != 0 {
            self.role
        } else {
            "generic"
        }
    }
}

/// Render an AI-mode ARIA tree (as returned by `Pyro.run` `read: "aria", mode: "ai"`)
/// into compact `agent-browser`-style text and a ref map.
pub fn render_snapshot(tree: &Value, opts: &SnapshotOptions) -> RenderedSnapshot {
    let (text, refs, truncated) = render_snapshot_inner::<true>(tree, opts);
    RenderedSnapshot { text, refs, truncated }
}

/// Render an AI-mode ARIA tree into text without allocating or populating `refs`.
pub fn render_snapshot_text_only(tree: &Value, opts: &SnapshotOptions) -> (String, bool) {
    let (text, _refs, truncated) = render_snapshot_inner::<false>(tree, opts);
    (text, truncated)
}

fn render_snapshot_inner<const COLLECT_REFS: bool>(
    tree: &Value,
    opts: &SnapshotOptions,
) -> (String, HashMap<String, RefInfo>, bool) {
    let max_chars = opts.max_chars.unwrap_or(100_000);
    let mut text = String::with_capacity(max_chars.min(16_384));
    let mut refs: HashMap<String, RefInfo> = if COLLECT_REFS {
        HashMap::with_capacity(128)
    } else {
        HashMap::new()
    };
    let mut truncated = false;

    if opts.interactive {
        collect_interactive::<COLLECT_REFS>(
            tree,
            opts.depth,
            0,
            max_chars,
            &mut text,
            &mut refs,
            &mut truncated,
        );
    } else {
        render_node::<COLLECT_REFS>(tree, opts, 0, max_chars, &mut text, &mut refs, &mut truncated);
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

    (text, refs, truncated)
}

#[inline]
fn push_indent(out: &mut String, depth: usize) {
    const SPACES: &str = "                                ";
    let mut rem = depth * 2;
    while rem > 0 {
        let n = rem.min(SPACES.len());
        out.push_str(&SPACES[..n]);
        rem -= n;
    }
}

fn collect_interactive<const COLLECT_REFS: bool>(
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
        let f = NodeFields::parse(obj);

        if f.role != "fragment" && f.is_interactive() {
            if COLLECT_REFS {
                if let Some(r) = f.ref_id {
                    refs.insert(
                        r.to_string(),
                        RefInfo {
                            ref_id: r.to_string(),
                            role: f.role.to_string(),
                            name: f.name.to_string(),
                        },
                    );
                }
            }
            if !out.is_empty() {
                out.push('\n');
            }
            write_node_line(out, &f, 0, true);
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
        }

        if let Some(children) = f.children {
            let next_depth = if f.role == "fragment" { depth } else { depth + 1 };
            for child in children {
                if *truncated {
                    return;
                }
                if child.is_object() {
                    collect_interactive::<COLLECT_REFS>(
                        child,
                        max_depth,
                        next_depth,
                        max_chars,
                        out,
                        refs,
                        truncated,
                    );
                }
            }
        }
    }
}

fn render_node<const COLLECT_REFS: bool>(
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
            let f = NodeFields::parse(obj);

            if f.role == "fragment" {
                if let Some(children) = f.children {
                    for child in children {
                        if *truncated {
                            return;
                        }
                        render_node::<COLLECT_REFS>(child, opts, depth, max_chars, out, refs, truncated);
                    }
                }
                return;
            }

            if COLLECT_REFS {
                if let Some(r) = f.ref_id {
                    refs.insert(
                        r.to_string(),
                        RefInfo {
                            ref_id: r.to_string(),
                            role: f.role.to_string(),
                            name: f.name.to_string(),
                        },
                    );
                }
            }

            // Compact mode: skip anonymous generic wrappers by promoting their children.
            let skip_wrapper = opts.compact
                && f.role == "generic"
                && f.name.is_empty()
                && (f.flags & (F_CURSOR_POINTER | F_ACTIVE)) == 0;

            if skip_wrapper {
                if let Some(children) = f.children {
                    for child in children {
                        if *truncated {
                            return;
                        }
                        render_node::<COLLECT_REFS>(child, opts, depth, max_chars, out, refs, truncated);
                    }
                }
                return;
            }

            // Inline single text child when node has no name.
            if let Some(children) = f.children {
                if children.len() == 1 {
                    if let Some(Value::String(text)) = children.first() {
                        let t = text.trim();
                        if !t.is_empty() && f.name.is_empty() {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            write_node_line(out, &f, depth, false);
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
            write_node_line(out, &f, depth, false);
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
            if let Some(children) = f.children {
                for child in children {
                    if *truncated {
                        return;
                    }
                    render_node::<COLLECT_REFS>(child, opts, depth + 1, max_chars, out, refs, truncated);
                }
            }
        }
        _ => {}
    }
}

fn write_node_line(out: &mut String, f: &NodeFields<'_>, depth: usize, ref_first: bool) {
    use std::fmt::Write as _;

    let role = f.display_role();
    if ref_first {
        if let Some(r) = f.ref_id {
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

    if !f.name.is_empty() {
        out.push(' ');
        push_quoted(out, f.name);
    }

    if !ref_first {
        if let Some(r) = f.ref_id {
            out.push_str(" [ref=@");
            out.push_str(r);
            out.push(']');
        }
    }

    let interactive_value = if ref_first {
        f.children.and_then(|c| extract_interactive_value(role, c))
    } else {
        None
    };

    if (f.flags & F_HAS_ATTR) == 0 && interactive_value.is_none() {
        return;
    }

    let mut has_attr = false;
    let open_attr = |out: &mut String, has_attr: &mut bool| {
        if *has_attr {
            out.push(' ');
        } else {
            out.push_str(" [");
            *has_attr = true;
        }
    };

    if (f.flags & F_HAS_LEVEL) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("level=");
        if f.level < 10 {
            out.push((b'0' + f.level as u8) as char);
        } else {
            let _ = write!(out, "{}", f.level);
        }
    }
    if (f.flags & F_CHECKED_TRUE) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("checked");
    } else if (f.flags & F_CHECKED_MIXED) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("checked=mixed");
    }
    if (f.flags & F_DISABLED) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("disabled");
    }
    if (f.flags & F_EXPANDED_SET) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str(if (f.flags & F_EXPANDED_TRUE) != 0 {
            "expanded"
        } else {
            "collapsed"
        });
    }
    if (f.flags & F_SELECTED) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("selected");
    }
    if (f.flags & F_PRESSED) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("pressed");
    }
    if (f.flags & F_ACTIVE) != 0 {
        open_attr(out, &mut has_attr);
        out.push_str("focused");
    }
    if let Some(val) = interactive_value.as_deref() {
        open_attr(out, &mut has_attr);
        out.push_str("value=");
        push_quoted(out, val);
    }
    if let Some(ph) = f.placeholder {
        open_attr(out, &mut has_attr);
        out.push_str("placeholder=");
        push_quoted(out, ph);
    }
    if let Some(url) = f.url {
        open_attr(out, &mut has_attr);
        out.push_str("url=");
        out.push_str(url);
    }
    if has_attr {
        out.push(']');
    }
}

fn extract_interactive_value(role: &str, children: &[Value]) -> Option<String> {
    if !matches!(role, "textbox" | "searchbox" | "spinbutton" | "slider" | "combobox") {
        return None;
    }
    if role == "combobox" {
        let mut selected_names = Vec::new();
        for child in children {
            if let Some(s) = child.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            } else if let Some(cobj) = child.as_object() {
                let crole = cobj.get("role").and_then(Value::as_str).unwrap_or("");
                if crole == "option" && cobj.get("selected").and_then(Value::as_bool) == Some(true) {
                    if let Some(n) = cobj.get("name").and_then(Value::as_str) {
                        if !n.is_empty() {
                            selected_names.push(n.to_string());
                        }
                    }
                } else if crole == "listbox" {
                    if let Some(lchildren) = cobj.get("children").and_then(Value::as_array) {
                        for lc in lchildren {
                            if let Some(lobj) = lc.as_object() {
                                if lobj.get("role").and_then(Value::as_str) == Some("option")
                                    && lobj.get("selected").and_then(Value::as_bool) == Some(true)
                                {
                                    if let Some(n) = lobj.get("name").and_then(Value::as_str) {
                                        if !n.is_empty() {
                                            selected_names.push(n.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !selected_names.is_empty() {
            return Some(selected_names.join(", "));
        }
        return None;
    }
    let mut parts = Vec::new();
    for child in children {
        if let Some(s) = child.as_str() {
            if !s.is_empty() {
                parts.push(s);
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

>>>>>>> 30553b6d6 (session-core: fix #576, #577, #578, #579, #580)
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
        if !repl.is_empty() {
            out.push_str(repl);
        }
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

#[inline]
fn hash_line(s: &str) -> u64 {
    const K: u64 = 0x517cc1b727220a95;
    let bytes = s.as_bytes();
    let mut h: u64 = (bytes.len() as u64).wrapping_mul(K);
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h.rotate_left(5) ^ v).wrapping_mul(K);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = 0u64;
        for &b in rem {
            tail = (tail << 8) | b as u64;
        }
        h = (h.rotate_left(5) ^ tail).wrapping_mul(K);
    }
    h
}

#[inline]
fn common_prefix_bytes(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 8 <= n {
        let va = u64::from_ne_bytes([
            a[i], a[i + 1], a[i + 2], a[i + 3], a[i + 4], a[i + 5], a[i + 6], a[i + 7],
        ]);
        let vb = u64::from_ne_bytes([
            b[i], b[i + 1], b[i + 2], b[i + 3], b[i + 4], b[i + 5], b[i + 6], b[i + 7],
        ]);
        if va != vb {
            let diff = va ^ vb;
            #[cfg(target_endian = "little")]
            return i + (diff.trailing_zeros() as usize >> 3);
            #[cfg(target_endian = "big")]
            return i + (diff.leading_zeros() as usize >> 3);
        }
        i += 8;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

#[inline]
fn common_suffix_bytes(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let al = a.len();
    let bl = b.len();
    let mut s = 0;
    while s + 8 <= n {
        let ao = al - s - 8;
        let bo = bl - s - 8;
        let va = u64::from_ne_bytes([
            a[ao], a[ao + 1], a[ao + 2], a[ao + 3], a[ao + 4], a[ao + 5], a[ao + 6], a[ao + 7],
        ]);
        let vb = u64::from_ne_bytes([
            b[bo], b[bo + 1], b[bo + 2], b[bo + 3], b[bo + 4], b[bo + 5], b[bo + 6], b[bo + 7],
        ]);
        if va != vb {
            let diff = va ^ vb;
            #[cfg(target_endian = "little")]
            return s + (diff.leading_zeros() as usize >> 3);
            #[cfg(target_endian = "big")]
            return s + (diff.trailing_zeros() as usize >> 3);
        }
        s += 8;
    }
    while s < n && a[al - s - 1] == b[bl - s - 1] {
        s += 1;
    }
    s
}

/// Produce a compact unified-style line diff between two snapshots.
/// Returns `(diff_text, changed)`.
pub fn diff_snapshots(previous: &str, current: &str) -> (String, bool) {
    let a = previous.as_bytes();
    let b = current.as_bytes();
    let cp = common_prefix_bytes(a, b);
    if cp == a.len() && cp == b.len() {
        return ("(no changes)".to_string(), false);
    }

    // Snap common byte prefix back to the start of the differing line before splitting lines.
    let prefix_start = a[..cp].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
    let a_rem = &a[prefix_start..];
    let b_rem = &b[prefix_start..];
    let cs = common_suffix_bytes(a_rem, b_rem);
    let suffix_strip = if cs > 0 {
        let a_s = a_rem.len() - cs;
        let b_s = b_rem.len() - cs;
        let aligned_a = a_s == 0 || a_rem[a_s - 1] == b'\n';
        let aligned_b = b_s == 0 || b_rem[b_s - 1] == b'\n';
        if aligned_a && aligned_b {
            cs
        } else {
            a_rem[a_s..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(0, |nl| cs - nl - 1)
        }
    } else {
        0
    };

    let prev_slice = &previous[prefix_start..previous.len() - suffix_strip];
    let curr_slice = &current[prefix_start..current.len() - suffix_strip];

    #[inline]
    fn split_lines(s: &str) -> Vec<&str> {
        if s.is_empty() {
            return Vec::new();
        }
        let body = s.strip_suffix('\n').unwrap_or(s);
        let mut v = Vec::with_capacity((body.len() / 32).max(8));
        if body.as_bytes().contains(&b'\r') {
            v.extend(body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)));
        } else {
            v.extend(body.split('\n'));
        }
        v
    }
    let old_lines = split_lines(prev_slice);
    let new_lines = split_lines(curr_slice);

    // Trim any remaining 1-line boundary overlap (e.g. CRLF vs LF or trailing newline).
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
        let cap: usize = new_mid.iter().map(|l| l.len() + 3).sum();
        let mut out = String::with_capacity(cap);
        for l in new_mid {
            push_line(&mut out, "+ ", l);
        }
        return (out, true);
    }
    if m == 0 {
        let cap: usize = old_mid.iter().map(|l| l.len() + 3).sum();
        let mut out = String::with_capacity(cap);
        for l in old_mid {
            push_line(&mut out, "- ", l);
        }
        return (out, true);
    }

    // Myers O((N + M) * D) diff on a compact stack buffer `v` for d <= 64 (zero heap allocs)
    // spilling to heap only if d > 64, capped at MAX_D.
    const MAX_D: usize = 512;
    const STACK_V_D: usize = 64;
    const STACK_TRACE_D: usize = 8; // 8 * 8 = 64 i32s on stack
    const HASH_THRESHOLD_D: usize = 8;

    let max_d = (n + m).min(MAX_D);
    let found_d: Option<usize>;
    let mut trace_stack = [0i32; STACK_TRACE_D * STACK_TRACE_D];
    let mut trace_heap: Vec<i32> = Vec::new();

    if n <= i32::MAX as usize && m <= i32::MAX as usize {
        let n_i = n as i32;
        let m_i = m as i32;
        let mut v_stack = [0i32; 2 * STACK_V_D + 1];
        let mut v_heap: Vec<i32> = Vec::new();
        let mut offset = STACK_V_D as isize;
        let mut old_hashes: Vec<u64> = Vec::new();
        let mut new_hashes: Vec<u64> = Vec::new();
        let mut hit = None;

        for d in 0..=max_d {
            if d == HASH_THRESHOLD_D {
                old_hashes = old_mid.iter().map(|s| hash_line(s)).collect();
                new_hashes = new_mid.iter().map(|s| hash_line(s)).collect();
            }
            if d > STACK_V_D && v_heap.is_empty() {
                let new_offset = max_d as isize;
                v_heap = vec![0i32; 2 * max_d + 1];
                let dst_lo = (new_offset - STACK_V_D as isize) as usize;
                v_heap[dst_lo..dst_lo + v_stack.len()].copy_from_slice(&v_stack);
                offset = new_offset;
            }
            let v: &mut [i32] = if v_heap.is_empty() {
                &mut v_stack
            } else {
                &mut v_heap
            };
            let d_i = d as isize;
            let use_hash = !old_hashes.is_empty();
            for k in (-d_i..=d_i).step_by(2) {
                let k_idx = (k + offset) as usize;
                let mut x = if d == 0 {
                    0
                } else if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                    v[k_idx + 1]
                } else {
                    v[k_idx - 1] + 1
                };
                let mut y = x - k as i32;
                if use_hash {
                    while x < n_i
                        && y < m_i
                        && old_hashes[x as usize] == new_hashes[y as usize]
                        && old_mid[x as usize] == new_mid[y as usize]
                    {
                        x += 1;
                        y += 1;
                    }
                } else {
                    while x < n_i && y < m_i && old_mid[x as usize] == new_mid[y as usize] {
                        x += 1;
                        y += 1;
                    }
                }
                v[k_idx] = x;
                if x == n_i && y == m_i {
                    hit = Some(d);
                    break;
                }
            }
            if hit.is_some() {
                break;
            }
            let lo = (offset - d_i) as usize;
            let hi = (offset + d_i) as usize;
            let slice = &v[lo..=hi];
            if d < STACK_TRACE_D && trace_heap.is_empty() {
                let base = d * d;
                trace_stack[base..base + slice.len()].copy_from_slice(slice);
            } else {
                if trace_heap.is_empty() {
                    trace_heap.reserve(STACK_TRACE_D * STACK_TRACE_D + slice.len() * 4);
                    trace_heap.extend_from_slice(&trace_stack);
                }
                trace_heap.extend_from_slice(slice);
            }
        }
        found_d = hit;
    } else {
        found_d = None;
    }

    let Some(final_d) = found_d else {
        let old_set: std::collections::HashSet<&str> = old_mid.iter().copied().collect();
        let new_set: std::collections::HashSet<&str> = new_mid.iter().copied().collect();
        let mut out = String::with_capacity(prev_slice.len().min(curr_slice.len()));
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

    let trace: &[i32] = if trace_heap.is_empty() {
        &trace_stack
    } else {
        &trace_heap
    };
    let mut edits: Vec<(bool, &str)> = Vec::with_capacity(final_d);
    let mut x = n as i32;
    let mut y = m as i32;
    for d in (1..=final_d).rev() {
        let prev_d = d - 1;
        let base = prev_d * prev_d;
        let prev_v = &trace[base..base + 2 * prev_d + 1];
        let prev_offset = prev_d as isize;
        let d_i = d as isize;
        let k = (x - y) as isize;
        let prev_k = if k == -d_i
            || (k != d_i
                && prev_v[(k - 1 + prev_offset) as usize] < prev_v[(k + 1 + prev_offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + prev_offset) as usize];
        let prev_y = prev_x - prev_k as i32;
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

    let cap: usize = edits.iter().map(|(_, l)| l.len() + 3).sum();
    let mut out = String::with_capacity(cap);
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
    }

    #[test]
    fn diff_handles_edge_cases_and_large_edits() {
        // Identical
        let (d, ch) = diff_snapshots("a\nb\nc", "a\nb\nc");
        assert!(!ch);
        assert_eq!(d, "(no changes)");

        // Prefix & suffix byte trimming with partial line overlap
        let (d, ch) = diff_snapshots("same1\nold_10\nsame2\nsame3", "same1\nnew_10\nsame2\nsame3");
        assert!(ch);
        assert_eq!(d, "- old_10\n+ new_10");

        // Pure insertion at start / end
        let (d, ch) = diff_snapshots("foo\nbar", "baz\nfoo\nbar");
        assert!(ch);
        assert_eq!(d, "+ baz");
        let (d, ch) = diff_snapshots("foo", "foo\nbar");
        assert!(ch);
        assert_eq!(d, "+ bar");

        // Empty line deletion
        let (d, ch) = diff_snapshots("a\n\nb", "a\nb");
        assert!(ch);
        assert_eq!(d, "- ");

        // CRLF vs LF
        let (d, ch) = diff_snapshots("a\r\nb\r\nc", "a\nb\nc");
        assert!(!ch);
        assert_eq!(d, "(no changes)");

        // Scattered edits crossing HASH_THRESHOLD_D (d > 8)
        let prev_lines: Vec<String> = (0..100).map(|i| format!("line-{i}")).collect();
        let mut curr_lines = prev_lines.clone();
        for i in (2..98).step_by(8) {
            curr_lines[i] = format!("changed-{i}");
        }
        let (d, ch) = diff_snapshots(&prev_lines.join("\n"), &curr_lines.join("\n"));
        assert!(ch);
        for i in (2..98).step_by(8) {
            assert!(d.contains(&format!("- line-{i}")));
            assert!(d.contains(&format!("+ changed-{i}")));
        }
    }

    #[test]
    fn render_snapshot_handles_escaping_attrs_and_compact() {
        let tree = json!({
            "role": "fragment",
            "children": [
                {
                    "role": "generic",
                    "name": "",
                    "children": [
                        {
                            "role": "heading",
                            "name": "Hi \"World\"\nLine\\2\r",
                            "level": 2,
                            "children": []
                        },
                        {
                            "role": "checkbox",
                            "name": "Accept",
                            "ref": "e1",
                            "checked": "mixed",
                            "disabled": true,
                            "expanded": false,
                            "selected": true,
                            "pressed": true,
                            "active": true,
                            "props": { "placeholder": "ph\"1", "url": "https://a.test" },
                            "children": []
                        }
                    ]
                }
            ]
        });
        let snap = render_snapshot(
            &tree,
            &SnapshotOptions {
                compact: true,
                ..Default::default()
            },
        );
        assert!(snap.text.contains("- heading \"Hi \\\"World\\\" Line\\\\2\" [level=2]"));
        assert!(snap.text.contains(
            "- checkbox \"Accept\" [ref=@e1] [checked=mixed disabled collapsed selected pressed focused placeholder=\"ph\\\"1\" url=https://a.test]"
        ));
    }

    #[test]
    fn interactive_snapshot_renders_live_values() {
        let tree = json!({
            "role": "fragment",
            "name": "",
            "children": [
                { "role": "textbox", "name": "Email", "ref": "e1", "props": { "placeholder": "you@example.com" }, "children": ["alice@example.com"] },
                { "role": "searchbox", "name": "Search", "ref": "e2", "children": ["pyro"] },
                { "role": "spinbutton", "name": "Qty", "ref": "e3", "children": ["3"] },
                { "role": "slider", "name": "Volume", "ref": "e4", "children": ["75"] },
                { "role": "combobox", "name": "Country", "ref": "e5", "children": [
                    { "role": "option", "name": "USA", "selected": false },
                    { "role": "option", "name": "Canada", "selected": true }
                ]},
                { "role": "textbox", "name": "Empty", "ref": "e6", "children": [] }
            ]
        });
        let snap = render_snapshot(
            &tree,
            &SnapshotOptions {
                interactive: true,
                ..Default::default()
            },
        );
        assert!(snap.text.contains("@e1 [textbox] \"Email\" [value=\"alice@example.com\" placeholder=\"you@example.com\"]"), "{}", snap.text);
        assert!(snap.text.contains("@e2 [searchbox] \"Search\" [value=\"pyro\"]"), "{}", snap.text);
        assert!(snap.text.contains("@e3 [spinbutton] \"Qty\" [value=\"3\"]"), "{}", snap.text);
        assert!(snap.text.contains("@e4 [slider] \"Volume\" [value=\"75\"]"), "{}", snap.text);
        assert!(snap.text.contains("@e5 [combobox] \"Country\" [value=\"Canada\"]"), "{}", snap.text);
        assert!(snap.text.contains("@e6 [textbox] \"Empty\"\n") || snap.text.ends_with("@e6 [textbox] \"Empty\""), "{}", snap.text);
    }
}
