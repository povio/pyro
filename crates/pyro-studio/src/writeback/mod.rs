//! Write-back: turns the edit session's pending changes into minimal diffs of the project's own
//! source (docs/plans/design-tool.md, section 5 and 6).
//!
//! An [`Adapter`] reads the changes (`EditIntent`s, plain data) and the project folder and answers
//! with a [`WritePlan`]: byte-range [`Hunk`]s per file for what it can write, and a [`Refusal`] in
//! plain words for what is unsafe to write (an element repeated in a loop, a class that comes from
//! props, text that is an expression, ...). Nothing is written until [`WritePlan::apply`]; the
//! text outside the hunks is never touched, so formatting stays byte for byte. After apply, the
//! project's own formatter (prettier or biome) runs on the touched files, when it has one.
//!
//! Adapters: [`react_tailwind::ReactTailwind`] and [`structure::ReactStructure`] (JSX in
//! `.tsx/.jsx`, Tailwind v4 utilities), [`html_css::HtmlCss`] (plain `.html` and its CSS, phase 9)
//! and [`theme_css::ThemeCss`] for tokens. [`detect`] chooses per project and per change.

pub mod adapter;
pub mod css_src;
pub mod detect;
pub mod html_css;
pub mod html_src;
pub mod react_tailwind;
pub mod roundtrip;
pub mod structure;
pub mod tailwind;
pub mod theme_css;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use adapter::{Adapter, Choice, Options};

use crate::edit::Change;

/// A place in the project: `file` is relative to the project folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

/// Replace bytes `start..end` of the file as it is now by `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// What to write into one file.
#[derive(Clone, Debug)]
pub struct FileEdit {
    /// Absolute path.
    pub file: PathBuf,
    /// Sorted, not overlapping.
    pub hunks: Vec<Hunk>,
    /// The ids of the changes these hunks realise.
    pub intents: Vec<u64>,
    /// The file as it was when planned: apply refuses when it changed since.
    pub base: String,
}

impl FileEdit {
    pub fn result(&self) -> String {
        let mut out = String::with_capacity(self.base.len());
        let mut at = 0;
        for h in &self.hunks {
            out.push_str(&self.base[at..h.start]);
            out.push_str(&h.text);
            at = h.end;
        }
        out.push_str(&self.base[at..]);
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalKind {
    /// The element is made by a loop (`.map(...)`): one edit would change every item.
    Repeated,
    /// The element is in a component used in several places: pick one place or all.
    Shared,
    /// The class comes from props or a variable.
    FromProps,
    /// The class depends on a condition.
    Conditional,
    /// The element takes its props from a spread (`{...props}`).
    Spread,
    /// The text or attribute is an expression.
    Dynamic,
    /// The element or its position in the source was not found.
    NotFound,
    /// The inspector only guessed the position and the element cannot be told from others.
    Inferred,
    /// Nothing in the source can express this edit.
    Unsupported,
    /// The token is not declared in any CSS file of the project.
    NoTheme,
    /// The element is made by a script: it is not in the HTML file.
    Script,
    /// The rule that decides the value is in a third-party stylesheet.
    ThirdParty,
    /// An `!important` declaration decides the value.
    Important,
    /// The file is minified: an edit would rewrite its one long line.
    Minified,
}

/// An edit that is not written, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub change: u64,
    pub kind: RefusalKind,
    /// Plain words for the designer.
    pub reason: String,
    /// Where the problem is in the source.
    pub at: Option<Place>,
    /// For `Shared` and `Repeated`: the places to choose from (usages of the component).
    pub choices: Vec<Place>,
}

/// Something worth saying about an edit that is written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub change: u64,
    pub text: String,
    /// Where it will be written (`src/App.tsx:12`).
    pub at: Option<Place>,
}

#[derive(Clone, Debug, Default)]
pub struct WritePlan {
    pub edits: Vec<FileEdit>,
    pub refusals: Vec<Refusal>,
    pub notes: Vec<Note>,
}

/// The unified diff of one file.
#[derive(Clone, Debug)]
pub struct FileDiff {
    pub file: PathBuf,
    pub diff: String,
}

/// What the project's formatter did.
#[derive(Clone, Debug, Default)]
pub struct FormatReport {
    /// `prettier` or `biome`; None when the project has neither.
    pub tool: Option<String>,
    pub error: Option<String>,
}

impl WritePlan {
    /// Folds `other` in: hunks of one file are merged (a hunk that overlaps one already there is
    /// dropped into a refusal).
    pub fn merge(&mut self, other: WritePlan) {
        for e in other.edits {
            match self.edits.iter_mut().find(|x| x.file == e.file) {
                None => self.edits.push(e),
                Some(x) => {
                    let mut all = std::mem::take(&mut x.hunks);
                    all.extend(e.hunks);
                    all.sort_by_key(|h| (h.start, h.end));
                    x.hunks = all;
                    for i in e.intents {
                        if !x.intents.contains(&i) {
                            x.intents.push(i);
                        }
                    }
                }
            }
        }
        self.refusals.extend(other.refusals);
        self.notes.extend(other.notes);
    }

    /// Ids of the changes that will be written.
    pub fn written(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.edits.iter().flat_map(|e| e.intents.iter().copied()).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// A unified diff per file (3 lines of context).
    pub fn preview(&self) -> Vec<FileDiff> {
        self.edits.iter().filter(|e| !e.hunks.is_empty()).map(|e| FileDiff { file: e.file.clone(), diff: unified_diff(&e.file.to_string_lossy(), &e.base, &e.result()) }).collect()
    }

    /// Writes the files. Refuses when a file changed since the plan was made. Returns the files
    /// written.
    pub fn apply(&self) -> Result<Vec<PathBuf>, String> {
        let mut out = Vec::new();
        for e in &self.edits {
            if e.hunks.is_empty() {
                continue;
            }
            let now = match std::fs::read_to_string(&e.file) {
                Ok(t) => t,
                // A new file (extract component): nothing there, nothing planned over.
                Err(x) if x.kind() == std::io::ErrorKind::NotFound && e.base.is_empty() => {
                    if let Some(dir) = e.file.parent() {
                        std::fs::create_dir_all(dir).map_err(|x| format!("{}: {x}", dir.display()))?;
                    }
                    String::new()
                }
                Err(x) => return Err(format!("{}: {x}", e.file.display())),
            };
            if now != e.base {
                return Err(format!("{} changed since the plan was made; plan again", e.file.display()));
            }
            std::fs::write(&e.file, e.result()).map_err(|x| format!("{}: {x}", e.file.display()))?;
            out.push(e.file.clone());
        }
        Ok(out)
    }
}

/// Plans every change with the adapter the project and the change's file call for
/// ([`detect::route`]).
pub fn plan(changes: &[Change], root: &Path, opts: &Options) -> WritePlan {
    let stack = detect::detect(root);
    let adapters: [&dyn Adapter; 4] = [&structure::ReactStructure, &react_tailwind::ReactTailwind, &theme_css::ThemeCss, &html_css::HtmlCss];
    let mut plan = WritePlan::default();
    let mut routed: Vec<(usize, &Change)> = Vec::new();
    for c in changes {
        match detect::route(c, &stack) {
            detect::Route::Adapter(name) => {
                if let Some(i) = adapters.iter().position(|a| a.name() == name) {
                    routed.push((i, c));
                }
            }
            detect::Route::Refuse(reason) => plan.refusals.push(Refusal { change: c.id, kind: RefusalKind::Unsupported, reason, at: None, choices: vec![] }),
        }
    }
    for (i, a) in adapters.iter().enumerate() {
        let mine: Vec<Change> = routed.iter().filter(|(k, c)| *k == i && a.handles(c)).map(|(_, c)| (*c).clone()).collect();
        if mine.is_empty() {
            continue;
        }
        let mut sub = a.plan(&mine, root, opts);
        if !plan.edits.is_empty() && a.name() != "react-structure" && a.name() != "html-css" {
            // Structure edits move the code the other edits' positions refer to: a file both
            // touch is written for the structure now and for the rest on the next Save.
            let taken: Vec<PathBuf> = plan.edits.iter().map(|e| e.file.clone()).collect();
            let (clash, keep): (Vec<FileEdit>, Vec<FileEdit>) = sub.edits.into_iter().partition(|e| taken.contains(&e.file));
            sub.edits = keep;
            for e in clash {
                for id in e.intents {
                    sub.refusals.push(Refusal { change: id, kind: RefusalKind::Unsupported, reason: format!("{} is rewritten by a structure edit in the same Save, which moves the code this edit points at. Save again: it is written next.", e.file.display()), at: None, choices: vec![] });
                }
            }
        }
        plan.merge(sub);
    }
    plan
}

/// Runs the project's formatter on `files`, if it has one: prettier (a `.prettierrc*`,
/// `prettier.config.*`, a `prettier` key or dependency) or biome (`biome.json[c]`), through `bunx`.
/// The formatter may reformat lines this write did not touch when the file was not formatted
/// before; with no formatter nothing else is touched.
pub fn format_files(root: &Path, files: &[PathBuf]) -> FormatReport {
    let Some(tool) = detect_formatter(root) else { return FormatReport::default() };
    if files.is_empty() {
        return FormatReport { tool: Some(tool.into()), error: None };
    }
    let mut cmd = std::process::Command::new("bunx");
    match tool {
        "biome" => cmd.args(["biome", "format", "--write"]),
        _ => cmd.args(["prettier", "--write"]),
    };
    cmd.args(files).current_dir(root);
    match cmd.output() {
        Ok(o) if o.status.success() => FormatReport { tool: Some(tool.into()), error: None },
        Ok(o) => FormatReport { tool: Some(tool.into()), error: Some(String::from_utf8_lossy(&o.stderr).trim().to_string()) },
        Err(e) => FormatReport { tool: Some(tool.into()), error: Some(e.to_string()) },
    }
}

pub fn detect_formatter(root: &Path) -> Option<&'static str> {
    let has = |n: &str| root.join(n).exists();
    if has("biome.json") || has("biome.jsonc") {
        return Some("biome");
    }
    let rc = ["prettierrc", "prettierrc.json", "prettierrc.yaml", "prettierrc.yml", "prettierrc.js", "prettierrc.cjs", "prettierrc.mjs", "prettierrc.toml"];
    if rc.iter().any(|n| has(&format!(".{n}"))) || ["prettier.config.js", "prettier.config.cjs", "prettier.config.mjs", "prettier.config.ts"].iter().any(|n| has(n)) {
        return Some("prettier");
    }
    let pkg = std::fs::read_to_string(root.join("package.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&pkg).ok()?;
    if v.get("prettier").is_some() || ["dependencies", "devDependencies"].iter().any(|k| v.get(k).and_then(|d| d.get("prettier")).is_some()) {
        return Some("prettier");
    }
    if ["dependencies", "devDependencies"].iter().any(|k| v.get(k).and_then(|d| d.get("@biomejs/biome")).is_some()) {
        return Some("biome");
    }
    None
}

// ───────────────────────────── helpers shared by adapters ─────────────────────────────

/// Hunks from `(start, end, text)` replacements, rejecting overlaps (the later one is returned).
pub(crate) fn hunks_of(mut ops: Vec<(usize, usize, String)>) -> (Vec<Hunk>, Vec<(usize, usize, String)>) {
    ops.sort_by_key(|o| (o.0, o.1));
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut rejected = Vec::new();
    for (s, e, t) in ops {
        if hunks.last().is_some_and(|h| s < h.end) {
            rejected.push((s, e, t));
        } else {
            hunks.push(Hunk { start: s, end: e, text: t });
        }
    }
    (hunks, rejected)
}

/// 1-based line and column of byte `at`.
pub(crate) fn line_col(text: &str, at: usize) -> (u32, u32) {
    let before = &text[..at.min(text.len())];
    let line = before.bytes().filter(|b| *b == b'\n').count() as u32 + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) as u32 + 1;
    (line, col)
}

/// Relative path of `file` under `root` for display.
pub(crate) fn rel(root: &Path, file: &Path) -> String {
    file.strip_prefix(root).unwrap_or(file).to_string_lossy().into_owned()
}

/// Unified diff of two texts, 3 lines of context.
pub fn unified_diff(name: &str, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    // LCS table over the middle only.
    let (n, m) = (am.len(), bm.len());
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if am[i] == bm[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    // Ops over the whole file: (' ' | '-' | '+', line).
    let mut ops: Vec<(char, &str)> = a[..pre].iter().map(|l| (' ', *l)).collect();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && am[i] == bm[j] {
            ops.push((' ', am[i]));
            i += 1;
            j += 1;
        } else if i < n && (j == m || t[i + 1][j] >= t[i][j + 1]) {
            ops.push(('-', am[i]));
            i += 1;
        } else {
            ops.push(('+', bm[j]));
            j += 1;
        }
    }
    ops.extend(a[a.len() - suf..].iter().map(|l| (' ', *l)));
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| o.0 != ' ').map(|(i, _)| i).collect();
    if changed.is_empty() {
        return String::new();
    }
    // Group changes whose context overlaps.
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &c in &changed {
        let (s, e) = (c.saturating_sub(3), (c + 4).min(ops.len()));
        match groups.last_mut() {
            Some(g) if s <= g.1 => g.1 = e,
            _ => groups.push((s, e)),
        }
    }
    let mut out = format!("--- a/{name}\n+++ b/{name}\n");
    for (s, e) in groups {
        let old_start = ops[..s].iter().filter(|o| o.0 != '+').count() + 1;
        let new_start = ops[..s].iter().filter(|o| o.0 != '-').count() + 1;
        let old_n = ops[s..e].iter().filter(|o| o.0 != '+').count();
        let new_n = ops[s..e].iter().filter(|o| o.0 != '-').count();
        out += &format!("@@ -{old_start},{old_n} +{new_start},{new_n} @@\n");
        for (k, line) in &ops[s..e] {
            out.push(*k);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    out
}

/// Files under `root` with one of `exts`, skipping dependency and build folders.
pub fn project_files(root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !matches!(name.as_str(), "node_modules" | "dist" | "build" | ".git" | ".next" | ".turbo" | "coverage" | ".vite" | "target") && !name.starts_with(".tmp") {
                    stack.push(p);
                }
            } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| exts.contains(&x)) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Which of `changes` ids map to which `Change`.
pub(crate) fn by_id(changes: &[Change]) -> HashMap<u64, &Change> {
    changes.iter().map(|c| (c.id, c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_has_context_and_hunk_header() {
        let d = unified_diff("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n");
        assert!(d.contains("@@ -2,7 +2,7 @@"), "{d}");
        assert!(d.contains("-5\n+five\n"), "{d}");
    }

    #[test]
    fn merge_sorts_hunks() {
        let mk = |s| WritePlan { edits: vec![FileEdit { file: "/a".into(), hunks: vec![Hunk { start: s, end: s + 1, text: "x".into() }], intents: vec![s as u64], base: "0123456789".into() }], ..Default::default() };
        let mut a = mk(5);
        a.merge(mk(2));
        assert_eq!(a.edits[0].result(), "01x34x6789");
        assert_eq!(a.written(), vec![2, 5]);
    }
}
