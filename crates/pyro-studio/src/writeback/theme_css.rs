//! Tokens: edits the custom property in the CSS file it is declared in (Tailwind v4 `@theme`,
//! `:root`, `.dark`), by byte range, so the rest of the file stays as it was.

use std::path::{Path, PathBuf};

use super::adapter::{Adapter, Options};
use super::{hunks_of, project_files, rel, FileEdit, Note, Place, Refusal, RefusalKind, WritePlan};
use crate::edit::{Change, EditIntent, Scope};

pub struct ThemeCss;

/// One `name: value;` inside a block.
#[derive(Clone, Debug)]
pub struct Decl {
    pub name: String,
    pub value: String,
    pub value_start: usize,
    pub value_end: usize,
}

/// A `{ ... }` block with what precedes it.
#[derive(Clone, Debug)]
pub struct Block {
    /// `@theme`, `:root`, `.dark`, `@media (prefers-color-scheme: dark)`.
    pub prelude: String,
    /// The enclosing blocks' preludes, outermost first.
    pub parents: Vec<String>,
    /// Byte of the `{`.
    pub open: usize,
    /// Byte of the `}`.
    pub close: usize,
    pub decls: Vec<Decl>,
}

impl Block {
    fn all_preludes(&self) -> impl Iterator<Item = &String> {
        self.parents.iter().chain(std::iter::once(&self.prelude))
    }
    pub fn is_dark(&self) -> bool {
        self.all_preludes().any(|p| {
            let p = p.replace(' ', "").replace('\'', "\"");
            p.contains(".dark") || p.contains("[data-theme=\"dark\"]") || p.contains("[data-theme=dark]") || p.contains("prefers-color-scheme:dark")
        })
    }
    pub fn is_light_root(&self) -> bool {
        if self.is_dark() {
            return false;
        }
        let p = self.prelude.trim();
        p.starts_with("@theme") || p.split(',').any(|s| matches!(s.trim(), ":root" | "html" | ":host" | "*" | "html, body"))
    }
}

/// Scans CSS text into blocks and their declarations. Comments, strings and `url(...)` are skipped
/// over; nested rules and at-rules are blocks of their own.
pub fn scan(css: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut parents = Vec::new();
    let mut top = Vec::new();
    scan_into_block(css, 0, css.len(), &mut parents, &mut blocks, &mut top);
    blocks
}

/// Collects the declarations of the block whose body is `from..to`.
fn scan_into_block(css: &str, from: usize, to: usize, parents: &mut Vec<String>, out: &mut Vec<Block>, decls: &mut Vec<Decl>) {
    let b = css.as_bytes();
    let mut i = from;
    let mut at = from;
    let mut paren = 0i32;
    while i < to {
        match b[i] {
            b'/' if i + 1 < to && b[i + 1] == b'*' => {
                let end = css[i + 2..to].find("*/").map_or(to, |p| i + 2 + p + 2);
                if css[at..i].trim().is_empty() {
                    at = end;
                }
                i = end;
                continue;
            }
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                while i < to && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'{' if paren <= 0 => {
                let prelude = strip_comments(&css[at..i]).trim().to_string();
                let close = matching_brace(css, i, to);
                let idx = out.len();
                out.push(Block { prelude: prelude.clone(), parents: parents.clone(), open: i, close, decls: Vec::new() });
                parents.push(prelude);
                let mut inner = Vec::new();
                scan_into_block(css, i + 1, close, parents, out, &mut inner);
                parents.pop();
                out[idx].decls = inner;
                i = close;
                at = close + 1;
            }
            b';' if paren <= 0 => {
                if let Some(d) = decl_of(css, at, i) {
                    decls.push(d);
                }
                at = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    // The last declaration may have no `;`.
    if let Some(d) = decl_of(css, at, to) {
        decls.push(d);
    }
}

fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(p) = rest.find("/*") {
        out.push_str(&rest[..p]);
        rest = rest[p + 2..].find("*/").map_or("", |e| &rest[p + 2 + e + 2..]);
    }
    out + rest
}

fn matching_brace(css: &str, open: usize, to: usize) -> usize {
    let b = css.as_bytes();
    let mut depth = 0;
    let mut i = open;
    while i < to {
        match b[i] {
            b'/' if i + 1 < to && b[i + 1] == b'*' => {
                i = css[i + 2..to].find("*/").map_or(to, |p| i + 2 + p + 1);
            }
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                while i < to && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    to
}

/// `at..end` as a declaration (`--x: value`), when it is one.
fn decl_of(css: &str, at: usize, end: usize) -> Option<Decl> {
    let text = &css[at..end];
    // Skip leading comments.
    let mut start = at;
    let mut t = text;
    loop {
        let trimmed = t.trim_start();
        start += t.len() - trimmed.len();
        if let Some(rest) = trimmed.strip_prefix("/*") {
            let e = rest.find("*/").map(|e| e + 4)?;
            start += e;
            t = &trimmed[e..];
        } else {
            t = trimmed;
            break;
        }
    }
    let colon = t.find(':')?;
    let name = t[..colon].trim();
    if name.is_empty() || name.starts_with('@') || name.contains(char::is_whitespace) {
        return None;
    }
    let after = &t[colon + 1..];
    let lead = after.len() - after.trim_start().len();
    let value = after.trim();
    let value_start = start + colon + 1 + lead;
    Some(Decl { name: name.to_string(), value: value.to_string(), value_start, value_end: value_start + value.len() })
}

/// The `--color-*`, `--radius-*` and `--spacing` tokens the project declares, light scope only.
pub fn project_tokens(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for f in project_files(root, &["css"]) {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        for b in scan(&text).iter().filter(|b| b.is_light_root()) {
            for d in &b.decls {
                if d.name.starts_with("--") && !out.iter().any(|(n, _): &(String, String)| *n == d.name) {
                    out.push((d.name.clone(), d.value.clone()));
                }
            }
        }
    }
    out
}

struct Css {
    file: PathBuf,
    text: String,
    blocks: Vec<Block>,
}

impl Adapter for ThemeCss {
    fn name(&self) -> &'static str {
        "theme-css"
    }

    fn handles(&self, change: &Change) -> bool {
        matches!(change.intent, EditIntent::SetToken { .. })
    }

    fn plan(&self, changes: &[Change], root: &Path, opts: &Options) -> WritePlan {
        let mut plan = WritePlan::default();
        let mut files: Vec<Css> = project_files(root, &["css"])
            .into_iter()
            .filter_map(|f| {
                let text = std::fs::read_to_string(&f).ok()?;
                let blocks = scan(&text);
                Some(Css { file: f, text, blocks })
            })
            .collect();
        // Per file: replacements, and which changes they came from.
        let mut ops: Vec<Vec<(usize, usize, String)>> = vec![Vec::new(); files.len()];
        let mut ids: Vec<Vec<u64>> = vec![Vec::new(); files.len()];
        // Insertions into a block are collected so two tokens added to one block keep their order.
        let mut inserts: Vec<(usize, usize, Vec<String>, u64)> = Vec::new(); // (file, at, lines, id)

        for c in changes {
            let EditIntent::SetToken { name, value, scope } = &c.intent else { continue };
            let name = format!("--{}", name.trim_start_matches('-'));
            // The file: given, else the first that declares the token in a light block, else any.
            let declares = |f: &Css, dark: bool| f.blocks.iter().any(|b| b.is_dark() == dark && b.decls.iter().any(|d| d.name == name));
            let named = opts.token_files.get(name.trim_start_matches('-')).or_else(|| opts.token_files.get(&name));
            let fi = named
                .and_then(|n| files.iter().position(|f| rel(root, &f.file) == *n || f.file.ends_with(n)))
                .or_else(|| files.iter().position(|f| declares(f, false)))
                .or_else(|| files.iter().position(|f| declares(f, true)));
            let Some(fi) = fi else {
                plan.refusals.push(Refusal { change: c.id, kind: RefusalKind::NoTheme, reason: format!("{name} is not declared in any CSS file of the project, so there is nothing to change; add it to your theme first."), at: None, choices: vec![] });
                continue;
            };
            let f = &files[fi];
            let old = c.old.clone().unwrap_or_default();
            let want_light = matches!(scope, Scope::Light | Scope::Both);
            let want_dark = matches!(scope, Scope::Dark | Scope::Both);
            let mut wrote = false;
            for (wanted, dark) in [(want_light, false), (want_dark, true)] {
                if !wanted {
                    continue;
                }
                // Declarations of the token in this scope.
                let mut found = Vec::new();
                for b in f.blocks.iter().filter(|b| b.is_dark() == dark) {
                    for d in b.decls.iter().filter(|d| d.name == name) {
                        found.push(d.clone());
                    }
                }
                if !found.is_empty() {
                    for d in found {
                        let new = fit_value(&d.value, value, *scope, dark);
                        if new != d.value {
                            ops[fi].push((d.value_start, d.value_end, new));
                        }
                        wrote = true;
                    }
                    continue;
                }
                // Scope has none: the token's own declaration is in the other scope (or a block
                // in this one gets it).
                let target = if dark {
                    f.blocks.iter().find(|b| b.is_dark() && b.prelude.trim() != "" && !b.prelude.starts_with('@') && b.parents.iter().all(|p| !p.starts_with("@media"))).or_else(|| f.blocks.iter().find(|b| b.is_dark()))
                } else {
                    f.blocks.iter().find(|b| b.is_light_root() && b.decls.iter().any(|d| d.name == name)).or_else(|| f.blocks.iter().find(|b| b.is_light_root() && b.prelude.starts_with("@theme"))).or_else(|| f.blocks.iter().find(|b| b.is_light_root()))
                };
                match target {
                    Some(b) if !(dark && matches!(scope, Scope::Both)) => {
                        inserts.push((fi, b.close, vec![format!("{name}: {};", normalise_like(&old, value))], c.id));
                        wrote = true;
                    }
                    None if dark && matches!(scope, Scope::Both) => {}
                    None if dark => {
                        inserts.push((fi, usize::MAX, vec![format!(".dark {{\n  {name}: {};\n}}", normalise_like(&old, value))], c.id));
                        wrote = true;
                    }
                    _ => {}
                }
            }
            if wrote {
                ids[fi].push(c.id);
                plan.notes.push(Note { change: c.id, text: format!("sets {name} in {}", rel(root, &f.file)), at: Some(Place { file: rel(root, &f.file), line: super::line_col(&f.text, f.blocks.iter().flat_map(|b| b.decls.iter()).find(|d| d.name == name).map_or(0, |d| d.value_start)).0, column: 1 }) });
            } else {
                plan.refusals.push(Refusal { change: c.id, kind: RefusalKind::NoTheme, reason: format!("{name} has no place in the CSS to change for this scope."), at: None, choices: vec![] });
            }
        }

        // Insertions: at the end of a block's body, in the block's own indentation.
        for (fi, at, lines, _id) in inserts {
            let text = &files[fi].text;
            if at == usize::MAX {
                let sep = if text.ends_with('\n') { "\n" } else { "\n\n" };
                ops[fi].push((text.len(), text.len(), format!("{sep}{}\n", lines.join("\n"))));
                continue;
            }
            let b = files[fi].blocks.iter().find(|b| b.close == at).cloned();
            let Some(b) = b else { continue };
            let indent = match b.decls.last() {
                Some(d) => {
                    let ls = text[..d.value_start].rfind('\n').map_or(0, |p| p + 1);
                    text[ls..].chars().take_while(|c| *c == ' ' || *c == '\t').collect::<String>()
                }
                None => {
                    let ls = text[..b.open].rfind('\n').map_or(0, |p| p + 1);
                    let base: String = text[ls..].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                    format!("{base}  ")
                }
            };
            let body_end = text[..at].trim_end().len();
            let last_ends_semicolon = text[..body_end].ends_with(';') || b.decls.is_empty();
            let mut ins = String::new();
            if !last_ends_semicolon {
                ins.push(';');
            }
            for l in &lines {
                ins += &format!("\n{indent}{l}");
            }
            ops[fi].push((body_end, body_end, ins));
        }

        for (fi, f) in files.iter().enumerate() {
            if ops[fi].is_empty() && ids[fi].is_empty() {
                continue;
            }
            let (hunks, rejected) = hunks_of(std::mem::take(&mut ops[fi]));
            for (s, _, _) in rejected {
                let _ = s;
            }
            if !hunks.is_empty() {
                plan.edits.push(FileEdit { file: f.file.clone(), hunks, intents: std::mem::take(&mut ids[fi]), base: f.text.clone() });
            }
        }
        plan
    }
}

/// The text to write over `old` for `new`, keeping the shape of the old value: hex stays hex, and
/// a `light-dark(a, b)` gets the half the scope means.
fn fit_value(old: &str, new: &str, scope: Scope, in_dark_block: bool) -> String {
    let new = normalise_like(old, new);
    if let Some((a, b)) = light_dark_args(old) {
        return match (scope, in_dark_block) {
            (Scope::Both, _) => new,
            (Scope::Light, _) => format!("light-dark({new}, {b})"),
            (Scope::Dark, _) => format!("light-dark({a}, {new})"),
        };
    }
    new
}

fn light_dark_args(v: &str) -> Option<(String, String)> {
    let inner = v.trim().strip_prefix("light-dark(")?.strip_suffix(')')?;
    let mut depth = 0;
    for (i, c) in inner.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => return Some((inner[..i].trim().to_string(), inner[i + 1..].trim().to_string())),
            _ => {}
        }
    }
    None
}

/// An `rgb()` value written over a hex one becomes hex (keeping the case of the old one).
fn normalise_like(old: &str, new: &str) -> String {
    let old = old.trim();
    if old.starts_with('#') {
        if let Some(c) = super::tailwind::parse_color(new) {
            let hex = c.hex();
            return if old.chars().any(|c| c.is_ascii_uppercase()) { hex.to_uppercase() } else { hex };
        }
    }
    new.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_theme_root_dark_and_media() {
        let css = "@import \"tailwindcss\";\n/* c */\n@theme {\n  --color-brand: #336699; /* x */\n  --radius-md: 8px\n}\n:root { --a: 1px; }\n@media (prefers-color-scheme: dark) { :root { --a: 2px } }\n.dark { --a: 3px; }\n.btn { color: red; &:hover { color: blue } }\n";
        let blocks = scan(css);
        let theme = blocks.iter().find(|b| b.prelude == "@theme").unwrap();
        assert_eq!(theme.decls.len(), 2);
        assert_eq!(theme.decls[0].value, "#336699");
        assert_eq!(theme.decls[1].value, "8px");
        assert!(theme.is_light_root());
        let dark: Vec<_> = blocks.iter().filter(|b| b.is_dark()).collect();
        assert_eq!(dark.len(), 3, "{blocks:#?}"); // the media block, :root inside it, .dark
        assert!(blocks.iter().any(|b| b.prelude == "&:hover"));
    }
}
