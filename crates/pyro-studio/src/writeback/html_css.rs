//! The plain HTML/CSS adapter: the second implementation of [`Adapter`], proof that the edit
//! contract is not React's.
//!
//! - `SetClass`, `SetAttribute`, `SetText` and the structure intents are span edits of the `.html`
//!   file, so the text outside the edited spans is byte for byte what it was.
//! - `SetStyle` finds the declaration that wins for the element in the project's own CSS, with the
//!   real cascade (importance, `@layer`, specificity, order) computed from the source, and edits it
//!   in place; an element with no rule of its own gets a class rule (or, by option, a `style`
//!   attribute); a rule that styles other elements too is a choice for the designer.
//! - `SetToken` is [`super::theme_css`]'s; `ExtractComponent` is refused (plain HTML has none).
//!
//! The adapter keeps a working copy of every file it touches. Each change is planned against the
//! text the earlier changes left, as the live page was, and the hunks are the line diff of the
//! working copy against the file on disk, narrowed to the bytes that differ.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::adapter::{Adapter, Choice, Options};
use super::css_src::{self as css, Css, Kind, Selector, Spec};
use super::html_src::{self as html, Doc};
use super::{project_files, rel, FileEdit, Hunk, Note, Place, Refusal, RefusalKind, WritePlan};
use crate::edit::{Change, EditIntent, NodeSpec, Target};

pub struct HtmlCss;

#[derive(Debug)]
struct Ref {
    kind: RefusalKind,
    reason: String,
    at: Option<Place>,
    choices: Vec<Place>,
}
type R<T> = Result<T, Ref>;

fn no<T>(kind: RefusalKind, reason: impl Into<String>) -> R<T> {
    Err(Ref { kind, reason: reason.into(), at: None, choices: vec![] })
}

type Op = (usize, usize, String);

/// A stylesheet that applies to the page, in cascade order.
struct Sheet {
    file: PathBuf,
    /// Where the CSS starts in the file (a `<style>` block is inside the HTML file).
    offset: usize,
    css: Css,
    third_party: bool,
    minified: bool,
}

struct Cand {
    sheet: usize,
    rule: usize,
    decl: usize,
    spec: Spec,
    important: bool,
    layer: Option<String>,
    conditional: bool,
    sel: String,
}

struct Work<'a> {
    root: PathBuf,
    opts: &'a Options,
    files: BTreeMap<PathBuf, (String, String)>,
    touched: BTreeMap<PathBuf, Vec<u64>>,
    html_files: Vec<PathBuf>,
    plan: WritePlan,
    id: u64,
}

impl Adapter for HtmlCss {
    fn name(&self) -> &'static str {
        "html-css"
    }

    fn handles(&self, change: &Change) -> bool {
        !matches!(change.intent, EditIntent::SetToken { .. })
    }

    fn plan(&self, changes: &[Change], root: &Path, opts: &Options) -> WritePlan {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let mut w = Work { root: root.clone(), opts, files: BTreeMap::new(), touched: BTreeMap::new(), html_files: project_files(&root, &["html", "htm"]), plan: WritePlan::default(), id: 0 };
        for c in changes {
            w.id = c.id;
            let saved = w.files.clone();
            let touched = w.touched.clone();
            let notes = w.plan.notes.len();
            if let Err(r) = w.change(c) {
                w.files = saved;
                w.touched = touched;
                w.plan.notes.truncate(notes);
                w.plan.refusals.push(Refusal { change: c.id, kind: r.kind, reason: r.reason, at: r.at, choices: r.choices });
            }
        }
        w.finish()
    }
}

/// The `.html` file a source position names: a path, a dev-server path (`/about/`), or a URL path
/// without extension.
pub fn resolve_html(root: &Path, name: &str) -> Option<PathBuf> {
    let n = name.strip_prefix("file://").unwrap_or(name);
    let n = n.split(['?', '#']).next().unwrap_or(n);
    let p = Path::new(n);
    if p.is_absolute() && p.is_file() {
        return p.canonicalize().ok();
    }
    let t = n.trim_start_matches('/');
    let mut names = vec![];
    if t.is_empty() || t.ends_with('/') {
        names.push(format!("{t}index.html"));
    } else if Path::new(t).extension().is_some() {
        names.push(t.to_string());
    } else {
        names.push(format!("{t}.html"));
        names.push(format!("{t}/index.html"));
    }
    for base in [root.to_path_buf(), root.join("public"), root.join("src")] {
        for f in &names {
            let c = base.join(f);
            if c.is_file() {
                return c.canonicalize().ok();
            }
        }
    }
    None
}

fn is_boolean_attr(n: &str) -> bool {
    matches!(n, "disabled" | "checked" | "hidden" | "required" | "readonly" | "selected" | "multiple" | "autofocus" | "open" | "controls" | "autoplay" | "loop" | "muted" | "novalidate")
}

impl Work<'_> {
    // ───────────── files ─────────────

    fn load(&mut self, f: &Path) -> bool {
        if self.files.contains_key(f) {
            return true;
        }
        match std::fs::read_to_string(f) {
            Ok(t) => {
                self.files.insert(f.to_path_buf(), (t.clone(), t));
                true
            }
            Err(_) => false,
        }
    }

    fn cur(&self, f: &Path) -> &str {
        &self.files[f].1
    }

    fn place(&self, f: &Path, at: usize) -> Place {
        let (line, column) = super::line_col(&self.files.get(f).map_or("", |x| x.1.as_str()), at);
        Place { file: rel(&self.root, f), line, column }
    }

    fn splice(&mut self, f: &Path, mut ops: Vec<Op>) -> R<()> {
        ops.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
        for w in ops.windows(2) {
            // Descending: w[1] is before w[0]; they overlap when w[1] runs into w[0].
            if w[1].1 > w[0].0 {
                return no(RefusalKind::Unsupported, "Two edits of this change overlap in the file.");
            }
        }
        let t = &mut self.files.get_mut(f).expect("loaded").1;
        for (s, e, text) in ops {
            t.replace_range(s..e, &text);
        }
        let id = self.id;
        let v = self.touched.entry(f.to_path_buf()).or_default();
        if !v.contains(&id) {
            v.push(id);
        }
        Ok(())
    }

    fn note(&mut self, text: String, at: Option<Place>) {
        self.plan.notes.push(Note { change: self.id, text, at });
    }

    fn finish(mut self) -> WritePlan {
        let mut plan = std::mem::take(&mut self.plan);
        for (f, (base, cur)) in &self.files {
            if base == cur {
                continue;
            }
            let hunks = diff_hunks(base, cur);
            plan.edits.push(FileEdit { file: f.clone(), hunks, intents: self.touched.get(f).cloned().unwrap_or_default(), base: base.clone() });
        }
        plan
    }

    // ───────────── elements ─────────────

    fn find(&mut self, t: &Target) -> R<(PathBuf, Doc, usize)> {
        let hinted = t.source.as_ref().and_then(|s| resolve_html(&self.root, &s.file));
        let cands = match hinted {
            Some(f) => vec![f],
            None => self.html_files.clone(),
        };
        if cands.is_empty() {
            return no(RefusalKind::NotFound, "The project has no .html file for this element.");
        }
        let mut found = Vec::new();
        let mut errs = Vec::new();
        for f in cands {
            if !self.load(&f) {
                continue;
            }
            let doc = Doc::parse(self.cur(&f));
            match doc.locate(&t.path, &t.tag, &t.id, &t.classes, &t.text, t.source.as_ref().map(|s| s.line)) {
                Ok(n) => found.push((f, doc, n)),
                Err(e) => errs.push(e),
            }
        }
        match found.len() {
            1 => {
                let (f, doc, n) = found.remove(0);
                if doc.minified() {
                    return no(RefusalKind::Minified, format!("{} is minified (a long file in very few lines): edit the unminified source it is built from.", rel(&self.root, &f)));
                }
                Ok((f, doc, n))
            }
            0 => {
                let ambiguous = errs.iter().any(|e| e.contains("look the same"));
                let why = errs.into_iter().next().unwrap_or_default();
                if ambiguous {
                    no(RefusalKind::Inferred, format!("{why}. Give it an id or a unique class and try again."))
                } else {
                    no(RefusalKind::Script, format!("This <{}> is not in the page's HTML source ({why}): a script creates it, so there is no file to write it to.", t.tag))
                }
            }
            n => no(RefusalKind::Inferred, format!("{n} HTML files have a matching <{}>; it is not clear which one is meant.", t.tag)),
        }
    }

    // ───────────── changes ─────────────

    fn change(&mut self, c: &Change) -> R<()> {
        match &c.intent {
            EditIntent::SetClass { target, add, remove } => {
                let (f, doc, n) = self.find(target)?;
                let ops = class_ops(&doc, n, add, remove);
                let at = self.place(&f, doc.nodes[n].open.0);
                if ops.is_empty() {
                    self.note("the class list is already as wanted".into(), Some(at));
                    return Ok(());
                }
                self.splice(&f, ops)?;
                self.note(format!("edits the class list of <{}>", target.tag), Some(at));
                Ok(())
            }
            EditIntent::SetAttribute { target, name, value } => {
                let (f, doc, n) = self.find(target)?;
                let lname = name.to_ascii_lowercase();
                let ops = if lname == "class" || lname == "classname" {
                    let cur = doc.classes(n);
                    let want: Vec<String> = value.as_deref().unwrap_or("").split_whitespace().map(str::to_string).collect();
                    class_ops(&doc, n, &want.iter().filter(|w| !cur.contains(w)).cloned().collect::<Vec<_>>(), &cur.iter().filter(|w| !want.contains(w)).cloned().collect::<Vec<_>>())
                } else {
                    attr_ops(&doc, n, &lname, value.as_deref())
                };
                let at = self.place(&f, doc.nodes[n].open.0);
                self.splice(&f, ops)?;
                self.note(format!("sets {lname} on <{}>", target.tag), Some(at));
                Ok(())
            }
            EditIntent::SetText { target, text } => {
                let (f, doc, n) = self.find(target)?;
                let at = self.place(&f, doc.nodes[n].open.0);
                let op = text_op(&doc, n, text).map_err(|mut r| {
                    r.at = Some(at.clone());
                    r
                })?;
                self.splice(&f, vec![op])?;
                self.note("replaces the text".into(), Some(at));
                Ok(())
            }
            EditIntent::SetStyle { target, property, value } => self.style(c, target, property, value),
            EditIntent::SetToken { .. } => no(RefusalKind::Unsupported, "Tokens are written to the theme CSS."),
            EditIntent::ExtractComponent { .. } => no(RefusalKind::Unsupported, "Plain HTML has no components, so there is nothing to extract this into. Use a framework project, or copy the markup."),
            _ => self.structure(c),
        }
    }

    // ───────────── structure ─────────────

    fn structure(&mut self, c: &Change) -> R<()> {
        let unit_of = |d: &Doc| d.unit();
        match &c.intent {
            EditIntent::Delete { target } => {
                let (f, doc, n) = self.find(target)?;
                let at = self.place(&f, doc.nodes[n].open.0);
                let (s, e) = doc.removal(n);
                self.splice(&f, vec![(s, e, String::new())])?;
                self.note(format!("deletes <{}>", target.tag), Some(at));
                Ok(())
            }
            EditIntent::Duplicate { target } => {
                let (f, doc, n) = self.find(target)?;
                let at = self.place(&f, doc.nodes[n].open.0);
                let (s, e) = (doc.nodes[n].open.0, doc.nodes[n].end);
                let mut text = doc.src[s..e].to_string();
                // Two elements cannot share an id: the copy drops it.
                if let Some(a) = doc.attr(n, "id") {
                    let (as_, ae) = (a.span.0 - s, a.span.1 - s);
                    let ws = text[..as_].len() - text[..as_].trim_end().len();
                    text.replace_range(as_ - ws..ae, "");
                }
                let ins = if doc.starts_line(s) && doc.ends_line(e) { format!("\n{}{}", doc.indent_at(s), text) } else { text };
                self.splice(&f, vec![(e, e, ins)])?;
                self.note(format!("copies <{}> right after it (an id is not copied)", target.tag), Some(at));
                Ok(())
            }
            EditIntent::Insert { parent, index, node, before } => {
                let (f, doc, p) = self.find(parent)?;
                let anchor = match before {
                    Some(b) => Some(self.same_file(&f, &doc, b)?),
                    None => None,
                };
                let unit = unit_of(&doc);
                let ind = child_indent(&doc, p, &unit);
                let text = render(node, &ind, &unit)?;
                let op = place_op(&doc, p, *index as usize, anchor, None, &text, &unit)?;
                let at = self.place(&f, doc.nodes[p].open.0);
                self.splice(&f, vec![op])?;
                self.note(format!("inserts {} into <{}>", node.label(), parent.tag), Some(at));
                Ok(())
            }
            EditIntent::Move { target, new_parent, index, before } => self.relocate(target, Some(new_parent), *index, before.as_ref()),
            EditIntent::Reorder { target, index, before } => self.relocate(target, None, *index, before.as_ref()),
            EditIntent::Wrap { targets, wrapper } => {
                let mut els = Vec::new();
                let mut file = None;
                let mut doc0 = None;
                for t in targets {
                    let (f, doc, n) = self.find(t)?;
                    if file.get_or_insert_with(|| f.clone()) != &f {
                        return no(RefusalKind::Unsupported, "The elements to wrap are in different files.");
                    }
                    els.push(n);
                    doc0 = Some(doc);
                }
                let (f, doc) = (file.ok_or(Ref { kind: RefusalKind::NotFound, reason: "Nothing to wrap.".into(), at: None, choices: vec![] })?, doc0.expect("doc"));
                els.sort_by_key(|&n| doc.nodes[n].open.0);
                let parent = doc.nodes[els[0]].parent;
                let sib = doc.dom_children(parent.unwrap_or(0));
                let first = sib.iter().position(|&s| s == els[0]);
                let contiguous = first.is_some_and(|i| els.iter().enumerate().all(|(k, &e)| sib.get(i + k) == Some(&e)));
                if !contiguous || els.iter().any(|&e| doc.nodes[e].parent != parent) {
                    return no(RefusalKind::Unsupported, "Wrap needs siblings that are next to each other.");
                }
                let NodeSpec::Element { tag, classes, attrs, .. } = wrapper else { return no(RefusalKind::Unsupported, "Plain HTML has no components: wrap in an element.") };
                let unit = doc.unit();
                let open_tag = open_tag_of(tag, classes, attrs);
                let (s, e) = (doc.nodes[els[0]].open.0, doc.nodes[*els.last().unwrap()].end);
                let at = self.place(&f, s);
                let op = if doc.starts_line(s) && doc.ends_line(e) {
                    let ls = doc.line_start(s);
                    let le = doc.src[e..].find('\n').map_or(doc.src.len(), |p| e + p + 1);
                    let ind = doc.indent_at(s);
                    let block = &doc.src[ls..e];
                    let inner: String = block.split('\n').map(|l| if l.trim().is_empty() { l.to_string() } else { format!("{unit}{l}") }).collect::<Vec<_>>().join("\n");
                    let tail = &doc.src[e..le];
                    (ls, le, format!("{ind}{open_tag}\n{inner}\n{ind}</{tag}>{tail}"))
                } else {
                    (s, e, format!("{open_tag}{}</{tag}>", &doc.src[s..e]))
                };
                self.splice(&f, vec![op])?;
                self.note(format!("wraps {} element(s) in <{tag}>", els.len()), Some(at));
                Ok(())
            }
            EditIntent::Unwrap { target } => {
                let (f, doc, n) = self.find(target)?;
                let at = self.place(&f, doc.nodes[n].open.0);
                let node = &doc.nodes[n];
                let Some(close) = node.close else { return no(RefusalKind::Unsupported, format!("<{}> has no end tag to remove.", target.tag)) };
                let inner = &doc.src[node.open.1..close.0];
                let (s, e) = (node.open.0, node.end);
                let unit = doc.unit();
                let op = if doc.starts_line(s) && doc.ends_line(e) && inner.contains('\n') {
                    let ls = doc.line_start(s);
                    let le = doc.src[e..].find('\n').map_or(doc.src.len(), |p| e + p + 1);
                    let body: Vec<&str> = inner.trim_matches('\n').trim_end().split('\n').collect();
                    let text: String = body.iter().map(|l| format!("{}\n", l.strip_prefix(unit.as_str()).unwrap_or(l))).collect();
                    (ls, le, text)
                } else {
                    (s, e, inner.trim().to_string())
                };
                self.splice(&f, vec![op])?;
                self.note(format!("removes <{}> and keeps what is inside", target.tag), Some(at));
                Ok(())
            }
            _ => no(RefusalKind::Unsupported, "This edit is not supported for plain HTML."),
        }
    }

    fn same_file(&mut self, f: &Path, doc: &Doc, t: &Target) -> R<usize> {
        let (f2, doc2, n) = self.find(t)?;
        if f2 != *f || doc2.src != doc.src {
            return no(RefusalKind::Unsupported, "The neighbour is in another file.");
        }
        Ok(n)
    }

    fn relocate(&mut self, target: &Target, new_parent: Option<&Target>, index: u32, before: Option<&Target>) -> R<()> {
        let (f, doc, n) = self.find(target)?;
        let p = match new_parent {
            Some(np) => self.same_file(&f, &doc, np)?,
            None => doc.nodes[n].parent.unwrap_or(0),
        };
        if p == n || doc.is_ancestor(n, p) {
            return no(RefusalKind::Unsupported, "An element cannot be moved into itself.");
        }
        let anchor = match before {
            Some(b) => Some(self.same_file(&f, &doc, b)?),
            None => None,
        };
        let unit = doc.unit();
        let (s, e) = (doc.nodes[n].open.0, doc.nodes[n].end);
        let from = doc.indent_at(s);
        let to = child_indent(&doc, p, &unit);
        let text = reindent(&doc.src[s..e], &from, &to);
        let at = self.place(&f, s);
        let ins = place_op(&doc, p, index as usize, anchor, Some(n), &text, &unit)?;
        let (rs, re) = doc.removal(n);
        if ins.0 > rs && ins.0 < re {
            return no(RefusalKind::Unsupported, "The target position is inside the element being moved.");
        }
        self.splice(&f, vec![(rs, re, String::new()), ins])?;
        self.note(format!("moves <{}>", target.tag), Some(at));
        Ok(())
    }

    // ───────────── style ─────────────

    /// The stylesheets of the page, in cascade order.
    fn sheets(&mut self, html_file: &Path, doc: &Doc) -> (Vec<Sheet>, usize) {
        let mut out: Vec<Sheet> = Vec::new();
        let mut external = 0;
        let dir = html_file.parent().unwrap_or(&self.root).to_path_buf();
        let mut visited: Vec<PathBuf> = Vec::new();
        for n in doc.all() {
            let node = &doc.nodes[n];
            match node.tag.as_str() {
                "link" => {
                    let rel_ok = doc.attr(n, "rel").and_then(|a| a.value.as_deref()).is_some_and(|v| v.to_ascii_lowercase().split_whitespace().any(|t| t == "stylesheet"));
                    let Some(href) = doc.attr(n, "href").and_then(|a| a.value.clone()) else { continue };
                    if !rel_ok {
                        continue;
                    }
                    if href.starts_with("http:") || href.starts_with("https:") || href.starts_with("//") {
                        external += 1;
                        continue;
                    }
                    if let Some(f) = self.resolve_asset(&dir, &href) {
                        self.add_sheet_file(&f, &mut out, &mut visited, 0);
                    }
                }
                "style" => {
                    if let Some(&(s, e)) = node.texts.first() {
                        let text = doc.src[s..e].to_string();
                        let minified = text.len() > 800 && text.lines().count() <= 2;
                        out.push(Sheet { file: html_file.to_path_buf(), offset: s, css: Css::parse(&text), third_party: false, minified });
                    }
                }
                "script" => {
                    // Vite vanilla: `import "./style.css"` in the page's module.
                    if let Some(src) = doc.attr(n, "src").and_then(|a| a.value.clone()) {
                        if src.starts_with("http") || src.starts_with("//") || src.starts_with("/@") {
                            continue;
                        }
                        if let Some(f) = self.resolve_asset(&dir, &src) {
                            self.scan_js_css(&f, &mut out, &mut visited, 0);
                        }
                    } else if let Some(&(s, e)) = node.texts.first() {
                        let body = doc.src[s..e].to_string();
                        for css_ref in js_css_imports(&body) {
                            if let Some(f) = self.resolve_asset(&dir, &css_ref) {
                                self.add_sheet_file(&f, &mut out, &mut visited, 0);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        (out, external)
    }

    fn resolve_asset(&self, dir: &Path, href: &str) -> Option<PathBuf> {
        let h = href.split(['?', '#']).next().unwrap_or(href);
        let cands = if let Some(t) = h.strip_prefix('/') { vec![self.root.join(t), self.root.join("public").join(t)] } else { vec![dir.join(h), self.root.join(h)] };
        cands.into_iter().find(|c| c.is_file()).and_then(|c| c.canonicalize().ok())
    }

    fn scan_js_css(&mut self, js: &Path, out: &mut Vec<Sheet>, visited: &mut Vec<PathBuf>, depth: usize) {
        if depth > 3 || visited.contains(&js.to_path_buf()) {
            return;
        }
        visited.push(js.to_path_buf());
        let Ok(text) = std::fs::read_to_string(js) else { return };
        let dir = js.parent().unwrap_or(&self.root).to_path_buf();
        for r in js_css_imports(&text) {
            if let Some(f) = self.resolve_asset(&dir, &r) {
                self.add_sheet_file(&f, out, visited, 0);
            }
        }
        for r in js_local_imports(&text) {
            let cand = [r.clone(), format!("{r}.js"), format!("{r}.ts")].into_iter().map(|x| dir.join(x)).find(|c| c.is_file());
            if let Some(c) = cand.and_then(|c| c.canonicalize().ok()) {
                self.scan_js_css(&c, out, visited, depth + 1);
            }
        }
    }

    fn add_sheet_file(&mut self, f: &Path, out: &mut Vec<Sheet>, visited: &mut Vec<PathBuf>, depth: usize) {
        if depth > 4 || out.iter().any(|s| s.file == f && s.offset == 0) || !self.load(f) {
            return;
        }
        let text = self.cur(f).to_string();
        let parsed = Css::parse(&text);
        let dir = f.parent().unwrap_or(&self.root).to_path_buf();
        for imp in parsed.imports.clone() {
            if imp.starts_with("http") || imp.starts_with("//") {
                continue;
            }
            if let Some(g) = self.resolve_asset(&dir, &imp) {
                self.add_sheet_file(&g, out, visited, depth + 1);
            }
        }
        let third = f.components().any(|c| c.as_os_str() == "node_modules");
        let minified = f.to_string_lossy().ends_with(".min.css") || (text.len() > 800 && text.lines().count() <= 3);
        out.push(Sheet { file: f.to_path_buf(), offset: 0, css: parsed, third_party: third, minified });
    }

    fn style(&mut self, c: &Change, target: &Target, property: &str, value: &str) -> R<()> {
        let (hf, doc, n) = self.find(target)?;
        let at = self.place(&hf, doc.nodes[n].open.0);
        let prop = if property.starts_with("--") { property.to_string() } else { property.to_ascii_lowercase() };
        let choice = self.opts.choices.get(&c.id).cloned();
        let removing = value.trim().is_empty();

        // 1. A declaration in the element's own style attribute is the owner.
        if let Some(a) = doc.attr(n, "style") {
            if let Some((vs, ve)) = a.value_span.filter(|_| a.value.is_some()) {
                let inner = doc.src[vs..ve].to_string();
                let probe = Css::parse(&format!("x{{{inner}}}"));
                if let Some(d) = probe.rules.first().and_then(|r| r.decls.iter().find(|d| d.name == prop)) {
                    let off = vs as isize - 2;
                    let sh = |x: usize| (x as isize + off) as usize;
                    let op = if removing {
                        remove_decl_op(&doc.src, sh(d.span.0), sh(d.span.1), false)
                    } else {
                        (sh(d.value.0), sh(d.value.1), value.trim().to_string())
                    };
                    self.splice(&hf, vec![op])?;
                    self.note(format!("{} `{prop}` in the element's style attribute", if removing { "removes" } else { "sets" }), Some(at));
                    return Ok(());
                }
            }
        }

        let (sheets, external) = self.sheets(&hf, &doc);
        let layers = layer_order(&sheets);
        let cands = self.candidates(&sheets, &doc, n, &prop);
        let rank = |cd: &Cand| -> (u8, usize, Spec, (usize, usize)) {
            let l = cd.layer.as_ref().and_then(|l| layers.iter().position(|x| x == l));
            let total = layers.len() + 1;
            let key = match (cd.important, l) {
                (false, None) => total,
                (false, Some(i)) => i,
                (true, None) => 0,
                (true, Some(i)) => total - i,
            };
            (u8::from(cd.important), key, cd.spec, (cd.sheet, cd.rule))
        };
        let mut base: Vec<&Cand> = cands.iter().filter(|c| !c.conditional).collect();
        base.sort_by_key(|c| rank(c));
        let winner = base.last().copied();
        let cond: Vec<&Cand> = cands.iter().filter(|c| c.conditional).collect();
        if winner.is_none() && !cond.is_empty() && !removing {
            let w = cond[0];
            let sh = &sheets[w.sheet];
            let at_rule = sh.css.at_chain(w.rule).iter().map(|(n, p)| format!("@{n} {p}")).collect::<Vec<_>>().join(" ");
            return Err(Ref { kind: RefusalKind::Unsupported, reason: format!("`{prop}` is only set inside {at_rule} ({}); editing a rule that applies under a condition is not supported yet, so the page would show the old value.", self.rule_place(&sheets, w).map_or(String::new(), |p| p.to_string())), at: self.rule_place(&sheets, w), choices: vec![] });
        }
        let mut extra = String::new();
        if winner.is_some() && !cond.is_empty() {
            extra = format!("; also set inside {} conditional rule(s), which are left alone", cond.len());
        }
        if external > 0 {
            extra += &format!("; {external} external stylesheet(s) are not read");
        }

        if let Some(w) = winner {
            let sh = &sheets[w.sheet];
            let wplace = self.rule_place(&sheets, w);
            if sh.third_party {
                if matches!(choice, Some(Choice::Instance(_))) && !removing {
                    return self.add_class_rule(&hf, &doc, n, &sheets, &prop, value, w.spec, w.important, &extra);
                }
                return Err(Ref { kind: RefusalKind::ThirdParty, reason: format!("`{prop}` comes from a third-party stylesheet ({}), which is not edited. Choose \"only this one\" to add an override in your own CSS.", rel(&self.root, &sh.file)), at: wplace.clone(), choices: vec![self.place(&hf, doc.nodes[n].open.0)] });
            }
            if sh.minified {
                return Err(Ref { kind: RefusalKind::Minified, reason: format!("{} is minified, so an edit would rewrite the whole line: edit the unminified source it is built from.", rel(&self.root, &sh.file)), at: wplace, choices: vec![] });
            }
            let others = self.others(&sheets, w, &doc, n);
            if others > 0 && !matches!(choice, Some(Choice::AllInstances)) {
                if matches!(choice, Some(Choice::Instance(_))) {
                    if removing {
                        return no(RefusalKind::Unsupported, "A value that comes from a shared rule cannot be removed for one element only.");
                    }
                    if w.important {
                        return Err(Ref { kind: RefusalKind::Important, reason: format!("`{prop}` is `!important` in {}, so a class added for this element would lose to it. Edit the rule for all {others} other element(s), or remove the `!important`.", wplace.as_ref().map_or(String::new(), |p| p.to_string())), at: wplace, choices: vec![] });
                    }
                    return self.add_class_rule(&hf, &doc, n, &sheets, &prop, value, w.spec, false, &extra);
                }
                return Err(Ref {
                    kind: RefusalKind::Shared,
                    reason: format!("`{}` sets `{prop}` for this element and {others} other element(s) in this project ({}). Choose \"all {} elements\" to edit the rule, or \"only this one\" to add a class for this element.", w.sel, wplace.as_ref().map_or(String::new(), |p| p.to_string()), others + 1),
                    at: wplace,
                    choices: vec![self.place(&hf, doc.nodes[n].open.0)],
                });
            }
            // Edit in place.
            let rule = &sh.css.rules[w.rule];
            let d = &rule.decls[w.decl];
            let off = sh.offset;
            let op = if removing { remove_decl_op(&self.files[&sh.file].1, off + d.span.0, off + d.span.1, d.has_semi) } else { (off + d.value.0, off + d.value.1, value.trim().to_string()) };
            let file = sh.file.clone();
            self.splice(&file, vec![op])?;
            let shared = if others > 0 { format!(" (all {} elements that match)", others + 1) } else { String::new() };
            self.note(format!("{} `{prop}` in `{}`{shared}{extra}", if removing { "removes" } else { "edits" }, w.sel), wplace);
            return Ok(());
        }
        if removing {
            return no(RefusalKind::NotFound, format!("No rule in the project's CSS sets `{prop}` for this element, so there is nothing to remove."));
        }

        // No rule sets it: the element's own rule gets it, or a new one is made.
        let own = self.own_rule(&sheets, &doc, n);
        if let Some((si, ri, sel)) = own {
            let sh = &sheets[si];
            let w = Cand { sheet: si, rule: ri, decl: 0, spec: (0, 0, 0), important: false, layer: None, conditional: false, sel: sel.clone() };
            let others = self.others(&sheets, &w, &doc, n);
            if others > 0 && !matches!(choice, Some(Choice::AllInstances)) {
                if matches!(choice, Some(Choice::Instance(_))) {
                    return self.add_class_rule(&hf, &doc, n, &sheets, &prop, value, (0, 0, 0), false, &extra);
                }
                let wplace = self.rule_place(&sheets, &w);
                return Err(Ref { kind: RefusalKind::Shared, reason: format!("`{sel}` is the element's rule and it styles {others} other element(s) too ({}). Choose \"all {} elements\" to add `{prop}` to it, or \"only this one\" to add a class for this element.", wplace.as_ref().map_or(String::new(), |p| p.to_string()), others + 1), at: wplace, choices: vec![self.place(&hf, doc.nodes[n].open.0)] });
            }
            let rule = &sh.css.rules[ri];
            let unit = unit_of_text(&sh.css.src);
            let (pos, text) = sh.css.add_decl(ri, &prop, value.trim(), &unit);
            let _ = rule;
            let file = sh.file.clone();
            let place = self.rule_place(&sheets, &w);
            self.splice(&file, vec![(sh.offset + pos, sh.offset + pos, text)])?;
            self.note(format!("adds `{prop}` to `{sel}`{extra}"), place);
            return Ok(());
        }
        self.add_new_rule(&hf, &doc, n, &sheets, &prop, value, &extra)
    }

    /// The declarations of `prop` of the rules that match element `n`.
    fn candidates(&self, sheets: &[Sheet], doc: &Doc, n: usize, prop: &str) -> Vec<Cand> {
        let mut out = Vec::new();
        for (si, sh) in sheets.iter().enumerate() {
            for (ri, rule) in sh.css.rules.iter().enumerate() {
                if rule.kind != Kind::Style || sh.css.opaque(ri) {
                    continue;
                }
                let Some(di) = rule.decls.iter().rposition(|d| d.name == prop) else { continue };
                let mut best: Option<(Spec, String)> = None;
                for text in sh.css.full_selectors(ri) {
                    if let Some(sel) = css::parse_selector(&text) {
                        if css::matches(doc, n, &sel) {
                            let sp = css::specificity(&sel);
                            if best.as_ref().is_none_or(|b| sp > b.0) {
                                best = Some((sp, text));
                            }
                        }
                    }
                }
                if let Some((spec, sel)) = best {
                    out.push(Cand { sheet: si, rule: ri, decl: di, spec, important: rule.decls[di].important, layer: sh.css.layer_of(ri), conditional: sh.css.conditional(ri), sel });
                }
            }
        }
        out
    }

    /// How many other elements in the project's pages the rule of `w` styles.
    fn others(&self, sheets: &[Sheet], w: &Cand, doc: &Doc, n: usize) -> usize {
        let sh = &sheets[w.sheet];
        let sels: Vec<Selector> = sh.css.full_selectors(w.rule).iter().filter_map(|s| css::parse_selector(s)).collect();
        let mut count = 0;
        let mut seen_self = false;
        for f in &self.html_files {
            let text = match self.files.get(f) {
                Some(x) => x.1.clone(),
                None => std::fs::read_to_string(f).unwrap_or_default(),
            };
            let d = Doc::parse(&text);
            let same = d.src == doc.src;
            for e in d.all() {
                if sels.iter().any(|s| css::matches(&d, e, s)) {
                    if same && e == n {
                        seen_self = true;
                    } else {
                        count += 1;
                    }
                }
            }
        }
        let _ = seen_self;
        count
    }

    /// The rule of the element's own class or id selector that exists already (the last one).
    fn own_rule(&self, sheets: &[Sheet], doc: &Doc, n: usize) -> Option<(usize, usize, String)> {
        let mut best: Option<(Spec, usize, usize, String)> = None;
        for (si, sh) in sheets.iter().enumerate() {
            if sh.third_party || sh.minified {
                continue;
            }
            for (ri, rule) in sh.css.rules.iter().enumerate() {
                if rule.kind != Kind::Style || sh.css.opaque(ri) || sh.css.conditional(ri) || sh.css.layer_of(ri).is_some() {
                    continue;
                }
                for text in sh.css.full_selectors(ri) {
                    let Some(sel) = css::parse_selector(&text) else { continue };
                    if css::is_simple(&sel) && css::matches(doc, n, &sel) {
                        let sp = css::specificity(&sel);
                        if best.as_ref().is_none_or(|b| sp >= b.0) {
                            best = Some((sp, si, ri, text));
                        }
                    }
                }
            }
        }
        best.map(|b| (b.1, b.2, b.3))
    }

    /// A rule `.x` (one class) of a class only this element uses, at least as specific as `beat`.
    fn private_rule(&self, sheets: &[Sheet], doc: &Doc, n: usize, beat: Spec) -> Option<(usize, usize, String)> {
        for c in doc.classes(n) {
            let text = format!(".{c}");
            let sel = css::parse_selector(&text)?;
            if css::specificity(&sel) < beat {
                continue;
            }
            let mut users = 0;
            for f in &self.html_files {
                let t = match self.files.get(f) {
                    Some(x) => x.1.clone(),
                    None => std::fs::read_to_string(f).unwrap_or_default(),
                };
                let d = Doc::parse(&t);
                users += d.all().into_iter().filter(|&e| css::matches(&d, e, &sel) && !(d.src == doc.src && e == n)).count();
            }
            if users > 0 {
                continue;
            }
            for (si, sh) in sheets.iter().enumerate().rev() {
                if sh.third_party || sh.minified {
                    continue;
                }
                if let Some(ri) = sh.css.rules.iter().position(|r| r.kind == Kind::Style && r.prelude == text && sh.css.at_chain(0).is_empty() && !sh.css.conditional(sh.css.rules.iter().position(|x| x.prelude == text).unwrap_or(0))) {
                    return Some((si, ri, text));
                }
            }
        }
        None
    }

    fn rule_place(&self, sheets: &[Sheet], w: &Cand) -> Option<Place> {
        let sh = &sheets[w.sheet];
        let rule = &sh.css.rules[w.rule];
        Some(self.place(&sh.file, sh.offset + rule.prelude_start))
    }

    /// The sheet new rules are appended to: the last local one that can be edited.
    fn last_local(sheets: &[Sheet]) -> Option<usize> {
        sheets.iter().rposition(|s| !s.third_party && !s.minified)
    }

    fn append_rule_op(&self, sheets: &[Sheet], si: usize, rule_text: &str) -> (PathBuf, Op) {
        let sh = &sheets[si];
        let cur = &self.files[&sh.file].1;
        if sh.offset > 0 {
            // A `<style>` block: before its closing tag, one level in.
            let end = sh.offset + sh.css.src.len();
            let ls = cur[..end].rfind('\n').map_or(0, |p| p + 1);
            let tail_ws = cur[ls..end].trim().is_empty();
            let ind: String = cur[..sh.offset].rsplit('\n').next().map(|l| l.chars().take_while(|c| c.is_whitespace()).collect()).unwrap_or_default();
            let body: String = rule_text.trim_end().split('\n').map(|l| if l.is_empty() { String::new() } else { format!("{ind}{l}") }).collect::<Vec<_>>().join("\n");
            return if tail_ws { (sh.file.clone(), (ls, ls, format!("\n{body}\n"))) } else { (sh.file.clone(), (end, end, format!("\n{body}\n"))) };
        }
        let sep = if cur.ends_with("\n\n") || cur.is_empty() {
            ""
        } else if cur.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        (sh.file.clone(), (cur.len(), cur.len(), format!("{sep}{rule_text}")))
    }

    /// "Only this one": a new class on the element and a rule for it that wins over `beat`.
    #[allow(clippy::too_many_arguments)]
    fn add_class_rule(&mut self, hf: &Path, doc: &Doc, n: usize, sheets: &[Sheet], prop: &str, value: &str, beat: Spec, beat_important: bool, extra: &str) -> R<()> {
        if beat_important {
            return no(RefusalKind::Important, format!("`{prop}` is `!important` in an existing rule, so a new class would lose to it."));
        }
        if self.opts.html_style_attribute {
            return self.write_style_attr(hf, doc, n, prop, value, extra);
        }
        let Some(si) = Self::last_local(sheets) else {
            return self.write_style_attr(hf, doc, n, prop, value, " (the page has no stylesheet of its own)");
        };
        // A class of this element that only it uses and that has a rule of its own already (an
        // earlier edit of the same Save made it) takes the declaration.
        if let Some((si, ri, sel)) = self.private_rule(sheets, doc, n, beat) {
            let sh = &sheets[si];
            let file = sh.file.clone();
            let at = self.place(hf, doc.nodes[n].open.0);
            let op = match sh.css.rules[ri].decls.iter().rfind(|d| d.name == prop) {
                Some(d) => (sh.offset + d.value.0, sh.offset + d.value.1, value.trim().to_string()),
                None => {
                    let (pos, text) = sh.css.add_decl(ri, prop, value.trim(), &unit_of_text(&sh.css.src));
                    (sh.offset + pos, sh.offset + pos, text)
                }
            };
            self.splice(&file, vec![op])?;
            self.note(format!("adds `{prop}` to `{sel}`, this element's own class{extra}"), Some(at));
            return Ok(());
        }
        let all_text: String = sheets.iter().map(|s| s.css.src.as_str()).collect::<Vec<_>>().join("\n") + &doc.src;
        let base = doc.classes(n).first().cloned().unwrap_or_else(|| doc.nodes[n].tag.clone());
        let mut k = 2;
        let name = loop {
            let cand = format!("{base}-{k}");
            if !all_text.contains(&cand) {
                break cand;
            }
            k += 1;
        };
        let mut sel = format!(".{name}");
        let mut guard = 0;
        while css::specificity_of(&sel) < beat && guard < 4 {
            sel.push_str(&format!(".{name}"));
            guard += 1;
        }
        if css::specificity_of(&sel) < beat {
            return no(RefusalKind::Unsupported, format!("The rule that sets `{prop}` is more specific than a class can beat. Edit that rule for all its elements instead."));
        }
        let unit = unit_of_text(&sheets[si].css.src);
        let rule_text = format!("{sel} {{\n{unit}{prop}: {};\n}}\n", value.trim());
        let (file, op) = self.append_rule_op(sheets, si, &rule_text);
        let class_ops = class_ops(doc, n, std::slice::from_ref(&name), &[]);
        let at = self.place(hf, doc.nodes[n].open.0);
        if file == hf {
            // The rule is in the HTML file (`<style>`): both edits are in one text.
            let mut ops = class_ops;
            ops.push(op);
            self.splice(&file, ops)?;
        } else {
            self.splice(hf, class_ops)?;
            self.splice(&file, vec![op])?;
        }
        self.note(format!("adds the class `{name}` to this element and a rule `{sel}` for `{prop}` in {}{extra}", rel(&self.root, &file)), Some(at));
        Ok(())
    }

    /// An element nothing styles: an id rule, or a new class rule.
    fn add_new_rule(&mut self, hf: &Path, doc: &Doc, n: usize, sheets: &[Sheet], prop: &str, value: &str, extra: &str) -> R<()> {
        if self.opts.html_style_attribute {
            return self.write_style_attr(hf, doc, n, prop, value, extra);
        }
        let Some(si) = Self::last_local(sheets) else {
            return self.write_style_attr(hf, doc, n, prop, value, " (the page has no stylesheet of its own)");
        };
        // A class of the element that nothing else uses is its own rule; an id is.
        let id = doc.id(n).to_string();
        let unique_class = doc.classes(n).into_iter().find(|c| {
            let sel = css::parse_selector(&format!(".{c}"));
            sel.is_some_and(|s| {
                let mut count = 0;
                for f in &self.html_files {
                    let d = Doc::parse(&std::fs::read_to_string(f).unwrap_or_default());
                    count += d.all().into_iter().filter(|&e| css::matches(&d, e, &s)).count();
                }
                count <= 1
            })
        });
        if !id.is_empty() && unique_class.is_none() {
            let unit = unit_of_text(&sheets[si].css.src);
            let rule_text = format!("#{id} {{\n{unit}{prop}: {};\n}}\n", value.trim());
            let (file, op) = self.append_rule_op(sheets, si, &rule_text);
            let at = self.place(hf, doc.nodes[n].open.0);
            self.splice(&file, vec![op])?;
            self.note(format!("adds a rule `#{id}` for `{prop}` in {}{extra}", rel(&self.root, &file)), Some(at));
            return Ok(());
        }
        if let Some(c) = unique_class {
            let unit = unit_of_text(&sheets[si].css.src);
            let rule_text = format!(".{c} {{\n{unit}{prop}: {};\n}}\n", value.trim());
            let (file, op) = self.append_rule_op(sheets, si, &rule_text);
            let at = self.place(hf, doc.nodes[n].open.0);
            self.splice(&file, vec![op])?;
            self.note(format!("adds a rule `.{c}` for `{prop}` in {}{extra}", rel(&self.root, &file)), Some(at));
            return Ok(());
        }
        self.add_class_rule(hf, doc, n, sheets, prop, value, (0, 0, 0), false, extra)
    }

    fn write_style_attr(&mut self, hf: &Path, doc: &Doc, n: usize, prop: &str, value: &str, extra: &str) -> R<()> {
        let at = self.place(hf, doc.nodes[n].open.0);
        let existing = doc.attr(n, "style").and_then(|a| a.value.clone()).unwrap_or_default();
        let probe = Css::parse(&format!("x{{{existing}}}"));
        let has = probe.rules.first().is_some_and(|r| r.decls.iter().any(|d| d.name == prop));
        let new = if has {
            let r = &probe.rules[0];
            let d = r.decls.iter().find(|d| d.name == prop).expect("has");
            let mut t = format!("x{{{existing}}}");
            t.replace_range(d.value.0..d.value.1, value.trim());
            t[2..t.len() - 1].to_string()
        } else if existing.trim().is_empty() {
            format!("{prop}: {}", value.trim())
        } else {
            format!("{}; {prop}: {}", existing.trim().trim_end_matches(';'), value.trim())
        };
        let ops = attr_ops(doc, n, "style", Some(&new));
        self.splice(hf, ops)?;
        self.note(format!("writes `{prop}` in the element's style attribute{extra}"), Some(at));
        Ok(())
    }
}

fn layer_order(sheets: &[Sheet]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in sheets {
        for l in &s.css.layers {
            if !out.contains(l) {
                out.push(l.clone());
            }
        }
    }
    out
}

fn unit_of_text(s: &str) -> String {
    for l in s.lines() {
        let ind: String = l.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        if !ind.is_empty() && !l.trim().is_empty() {
            return ind;
        }
    }
    "  ".into()
}

/// `import "./x.css"` / `import './x.css'` in a script.
fn js_css_imports(js: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in js.match_indices("import") {
        let rest = js[i + 6..].trim_start();
        if let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
            if let Some(e) = rest[1..].find(q) {
                let p = &rest[1..1 + e];
                if p.ends_with(".css") {
                    out.push(p.to_string());
                }
            }
        }
    }
    out
}

fn js_local_imports(js: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in js.match_indices("from ").chain(js.match_indices("import ")) {
        let rest = js[i..].split_once(' ').map_or("", |x| x.1).trim_start();
        if let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
            if let Some(e) = rest[1..].find(q) {
                let p = &rest[1..1 + e];
                if p.starts_with("./") || p.starts_with("../") {
                    out.push(p.to_string());
                }
            }
        }
    }
    out
}

/// Removes the declaration at `s..e` of `text`: its whole line when it has one to itself.
fn remove_decl_op(text: &str, s: usize, e: usize, _semi: bool) -> Op {
    let ls = text[..s].rfind('\n').map_or(0, |p| p + 1);
    let le = text[e..].find('\n').map_or(text.len(), |p| e + p + 1);
    if text[ls..s].trim().is_empty() && text[e..le].trim().is_empty() {
        return (ls, le, String::new());
    }
    // Inline: take the separator after it too.
    let mut end = e;
    while end < text.len() && text.as_bytes()[end] == b' ' {
        end += 1;
    }
    (s, end, String::new())
}

/// Line diff of `base` against `cur` as hunks of `base`, each narrowed to the bytes that differ.
pub fn diff_hunks(base: &str, cur: &str) -> Vec<Hunk> {
    let a: Vec<&str> = base.split_inclusive('\n').collect();
    let b: Vec<&str> = cur.split_inclusive('\n').collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (n, m) = (am.len(), bm.len());
    let off_a: Vec<usize> = a.iter().scan(0, |s, l| {
        let o = *s;
        *s += l.len();
        Some(o)
    }).chain([base.len()]).collect();
    let off_b: Vec<usize> = b.iter().scan(0, |s, l| {
        let o = *s;
        *s += l.len();
        Some(o)
    }).chain([cur.len()]).collect();
    // Regions as (a_from, a_to, b_from, b_to) in lines.
    let mut regions: Vec<(usize, usize, usize, usize)> = Vec::new();
    if n * m > 4_000_000 {
        regions.push((pre, pre + n, pre, pre + m));
    } else {
        let mut t = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                t[i][j] = if am[i] == bm[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        let mut open: Option<(usize, usize)> = None;
        while i < n || j < m {
            if i < n && j < m && am[i] == bm[j] {
                if let Some((si, sj)) = open.take() {
                    regions.push((pre + si, pre + i, pre + sj, pre + j));
                }
                i += 1;
                j += 1;
            } else {
                open.get_or_insert((i, j));
                if i < n && (j == m || t[i + 1][j] >= t[i][j + 1]) {
                    i += 1;
                } else {
                    j += 1;
                }
            }
        }
        if let Some((si, sj)) = open {
            regions.push((pre + si, pre + n, pre + sj, pre + m));
        }
    }
    let mut out = Vec::new();
    for (a0, a1, b0, b1) in regions {
        let (mut s, mut e) = (off_a[a0], off_a[a1]);
        let new = &cur[off_b[b0]..off_b[b1]];
        let old = &base[s..e];
        // Narrow to the bytes that differ (on char boundaries).
        let mut p = old.bytes().zip(new.bytes()).take_while(|(x, y)| x == y).count();
        while !old.is_char_boundary(p) || !new.is_char_boundary(p) {
            p -= 1;
        }
        let (old_r, new_r) = (&old[p..], &new[p..]);
        let mut q = old_r.bytes().rev().zip(new_r.bytes().rev()).take_while(|(x, y)| x == y).count();
        while !old_r.is_char_boundary(old_r.len() - q) || !new_r.is_char_boundary(new_r.len() - q) {
            q -= 1;
        }
        s += p;
        e -= q;
        out.push(Hunk { start: s, end: e, text: new_r[..new_r.len() - q].to_string() });
    }
    out
}

// ───────────────────────────── HTML edits ─────────────────────────────

fn class_ops(doc: &Doc, n: usize, add: &[String], remove: &[String]) -> Vec<Op> {
    let cur = doc.classes(n);
    let mut next: Vec<String> = cur.iter().filter(|c| !remove.contains(c)).cloned().collect();
    for a in add {
        if !next.contains(a) {
            next.push(a.clone());
        }
    }
    if next == cur {
        return vec![];
    }
    let joined = next.join(" ");
    attr_ops(doc, n, "class", if next.is_empty() { None } else { Some(&joined) })
}

/// Sets (`Some`) or removes (`None`) an attribute of the start tag, touching nothing else.
fn attr_ops(doc: &Doc, n: usize, name: &str, value: Option<&str>) -> Vec<Op> {
    let node = &doc.nodes[n];
    match (doc.attr(n, name), value) {
        (Some(a), Some(v)) => match (a.value_span, a.quote) {
            (Some((vs, ve)), Some(_)) => vec![(vs, ve, html::escape_attr(v))],
            _ => vec![(a.span.0, a.span.1, attr_src(name, v))],
        },
        (Some(a), None) => {
            let ws = doc.src[..a.span.0].len() - doc.src[..a.span.0].trim_end().len();
            vec![(a.span.0 - ws, a.span.1, String::new())]
        }
        (None, Some(v)) => {
            let at = node.attrs.last().map_or(node.open.0 + 1 + node.tag.len(), |l| l.span.1);
            vec![(at, at, format!(" {}", attr_src(name, v)))]
        }
        (None, None) => vec![],
    }
}

fn attr_src(name: &str, value: &str) -> String {
    if value.is_empty() && is_boolean_attr(name) {
        name.to_string()
    } else {
        format!("{name}=\"{}\"", html::escape_attr(value))
    }
}

fn text_op(doc: &Doc, n: usize, text: &str) -> R<Op> {
    let node = &doc.nodes[n];
    if html::is_void(&node.tag) {
        return no(RefusalKind::Unsupported, format!("<{}> has no text.", node.tag));
    }
    if matches!(node.tag.as_str(), "script" | "style") {
        return no(RefusalKind::Unsupported, format!("The text of <{}> is code, not content.", node.tag));
    }
    let esc = if matches!(node.tag.as_str(), "textarea" | "title") { text.to_string() } else { html::escape_text(text) };
    let segs: Vec<(usize, usize)> = node.texts.iter().copied().filter(|&(s, e)| !doc.src[s..e].trim().is_empty()).collect();
    match segs.len() {
        1 => {
            let (s, e) = segs[0];
            let t = &doc.src[s..e];
            let lead = t.len() - t.trim_start().len();
            let trail = t.len() - t.trim_end().len();
            Ok((s + lead, e - trail, esc))
        }
        0 => match (node.close, node.children.is_empty()) {
            (Some(c), true) => Ok((node.open.1, c.0, esc)),
            _ => no(RefusalKind::Unsupported, format!("<{}> holds only other elements, so it has no text of its own to replace.", node.tag)),
        },
        k => no(RefusalKind::Unsupported, format!("The text of <{}> is split by child elements into {k} pieces; select the piece's own element or edit it in the file.", node.tag)),
    }
}

fn open_tag_of(tag: &str, classes: &[String], attrs: &[(String, String)]) -> String {
    let mut s = format!("<{tag}");
    if !classes.is_empty() {
        s += &format!(" class=\"{}\"", html::escape_attr(&classes.join(" ")));
    }
    for (k, v) in attrs {
        let k = match k.as_str() {
            "className" => "class",
            "htmlFor" => "for",
            o => o,
        };
        if k == "class" && !classes.is_empty() {
            continue;
        }
        s += &format!(" {}", attr_src(k, v));
    }
    s + ">"
}

/// The HTML of a node to insert: the first line without indentation, nested lines at `ind`.
fn render(spec: &NodeSpec, ind: &str, unit: &str) -> R<String> {
    match spec {
        NodeSpec::Component { name, .. } => no(RefusalKind::Unsupported, format!("<{name}> is a component, and plain HTML has none: insert an HTML element.")),
        NodeSpec::Element { tag, classes, text, attrs, children } => {
            let open = open_tag_of(tag, classes, attrs);
            if html::is_void(tag) {
                return Ok(open);
            }
            if children.is_empty() {
                return Ok(format!("{open}{}</{tag}>", html::escape_text(text)));
            }
            let inner = format!("{ind}{unit}");
            let mut s = format!("{open}\n");
            if !text.is_empty() {
                s += &format!("{inner}{}\n", html::escape_text(text));
            }
            for c in children {
                s += &format!("{inner}{}\n", render(c, &inner, unit)?);
            }
            Ok(s + &format!("{ind}</{tag}>"))
        }
    }
}

/// The indentation children of `p` have (or would have).
fn child_indent(doc: &Doc, p: usize, unit: &str) -> String {
    match doc.dom_children(p).first() {
        Some(&c) if doc.starts_line(doc.nodes[c].open.0) => doc.indent_at(doc.nodes[c].open.0),
        _ => format!("{}{unit}", if p == 0 { String::new() } else { doc.indent_at(doc.nodes[p].open.0) }),
    }
}

fn reindent(text: &str, from: &str, to: &str) -> String {
    let mut lines = text.split('\n');
    let mut out = lines.next().unwrap_or("").to_string();
    for l in lines {
        out.push('\n');
        match l.strip_prefix(from) {
            Some(rest) if !l.trim().is_empty() => {
                out.push_str(to);
                out.push_str(rest);
            }
            _ => out.push_str(l),
        }
    }
    out
}

/// Where `text` goes in `parent`: before the sibling `anchor`, at child `index` (not counting
/// `skip`), or at the end.
fn place_op(doc: &Doc, parent: usize, index: usize, anchor: Option<usize>, skip: Option<usize>, text: &str, unit: &str) -> R<Op> {
    let kids: Vec<usize> = doc.dom_children(parent).into_iter().filter(|&k| Some(k) != skip).collect();
    let before = anchor.filter(|a| kids.contains(a)).or_else(|| kids.get(index).copied());
    if let Some(a) = before {
        let s = doc.nodes[a].open.0;
        return Ok(if doc.starts_line(s) {
            let ls = doc.line_start(s);
            (ls, ls, format!("{}{text}\n", doc.indent_at(s)))
        } else {
            (s, s, text.to_string())
        });
    }
    if let Some(&last) = kids.last() {
        let e = doc.nodes[last].end;
        let s = doc.nodes[last].open.0;
        return Ok(if doc.starts_line(s) && doc.ends_line(e) { (e, e, format!("\n{}{text}", doc.indent_at(s))) } else { (e, e, text.to_string()) });
    }
    let node = &doc.nodes[parent];
    let Some(close) = node.close else {
        return no(RefusalKind::Unsupported, format!("<{}> has no end tag to insert before.", node.tag));
    };
    let inner = &doc.src[node.open.1..close.0];
    let pind = doc.indent_at(node.open.0);
    Ok(if inner.trim().is_empty() && inner.contains('\n') {
        (node.open.1, close.0, format!("\n{pind}{unit}{text}\n{pind}"))
    } else if inner.trim().is_empty() {
        (node.open.1, close.0, text.to_string())
    } else {
        (close.0, close.0, text.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_are_narrow_and_exact() {
        let a = "line1\nline2 here\nline3\n";
        let b = "line1\nline2 there\nline3\n";
        let h = diff_hunks(a, b);
        assert_eq!(h.len(), 1);
        assert_eq!(&a[h[0].start..h[0].end], "");
        assert_eq!(h[0].text, "t");
        let fe = FileEdit { file: "/x".into(), hunks: h, intents: vec![], base: a.into() };
        assert_eq!(fe.result(), b);
        let c = "a\nb\nc\nd\ne\n";
        let d = "a\nB\nc\nd\nE\n";
        let h = diff_hunks(c, d);
        assert_eq!(h.len(), 2);
        let fe = FileEdit { file: "/x".into(), hunks: h, intents: vec![], base: c.into() };
        assert_eq!(fe.result(), d);
    }

    #[test]
    fn insert_ops() {
        let doc = Doc::parse("<ul>\n  <li>a</li>\n  <li>b</li>\n</ul>\n");
        let ul = doc.all()[0];
        let (s, e, t) = place_op(&doc, ul, 1, None, None, "<li>x</li>", "  ").unwrap();
        let mut r = doc.src.clone();
        r.replace_range(s..e, &t);
        assert_eq!(r, "<ul>\n  <li>a</li>\n  <li>x</li>\n  <li>b</li>\n</ul>\n");
        let (s, e, t) = place_op(&doc, ul, 9, None, None, "<li>z</li>", "  ").unwrap();
        let mut r = doc.src.clone();
        r.replace_range(s..e, &t);
        assert_eq!(r, "<ul>\n  <li>a</li>\n  <li>b</li>\n  <li>z</li>\n</ul>\n");
    }
}
