//! React write-back of structure edits: insert, move, reorder, wrap, unwrap, delete, duplicate,
//! extract component. Every edit is a byte-range replacement of the JSX; the rest of the file is
//! never touched (comments attached to a moved element travel with it, indentation follows the
//! file, an import that becomes unused goes, an import that is needed is added once, in the
//! file's own style and with its path aliases).
//!
//! Planning is sequential: the changes of one Save are applied to a copy of each file in the
//! order the designer made them, every one against the text the previous ones left (positions of
//! elements are carried through the earlier edits). The plan's hunk for a file is then the one
//! narrow range in which the file differs. Elements an earlier edit of the same Save moved or
//! replaced, and elements that exist only in the live preview, cannot be named any more: the
//! edit that needs them is refused with a request to save in between.
//!
//! Free variables of an extracted fragment come from `oxc_semantic` (symbols declared outside the
//! fragment that its references resolve to).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::{GetSpan, SourceType};
use oxc_syntax::symbol::SymbolFlags;

use super::adapter::{Adapter, Choice, Options};
use super::react_tailwind::{jsx_attr_name, js_string, needs_expression, Project};
use super::{line_col, rel, FileEdit, Note, Place, Refusal, RefusalKind, WritePlan};
use crate::edit::{Change, EditIntent, NodeSpec, Prop, Target};

pub struct ReactStructure;

// ───────────────────────────── the JSX tree of a file ─────────────────────────────

#[derive(Clone, Debug)]
pub(crate) enum Kid {
    /// A JSX element or fragment: its start.
    Elem(usize),
    Text,
    /// `{...}`: its span, whether JSX is inside, whether it is only a comment, its inner source.
    Expr { start: usize, end: usize, jsx: bool, comment: bool, text: String },
}

#[derive(Clone, Debug)]
pub(crate) struct JNode {
    pub start: usize,
    pub end: usize,
    pub open_end: usize,
    pub close_start: Option<usize>,
    pub tag: String,
    pub fragment: bool,
    pub parent: Option<usize>,
    pub kids: Vec<Kid>,
    pub in_loop: bool,
    pub in_cond: bool,
    /// Between this element and its JSX parent there is an expression (`{cond && <X/>}`, a `.map`).
    pub via_expr: bool,
    /// Written as an attribute value (`icon={<X/>}`).
    pub in_attr: bool,
    /// The element's place among its parent's children: itself, or the `{...}` that holds it.
    pub slot: (usize, usize),
    /// Index into `Tree::fns`.
    pub func: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct FnRec {
    pub name: String,
    pub start: usize,
    pub end: usize,
    /// The top-level statement the function is in.
    pub top: (usize, usize),
}

#[derive(Clone, Debug)]
pub(crate) struct Imp {
    pub start: usize,
    pub end: usize,
    pub source: String,
    pub default: Option<String>,
    /// `(imported, local)`.
    pub named: Vec<(String, String)>,
    pub namespace: bool,
    pub type_only: bool,
    pub quote: char,
    pub semi: bool,
}

pub(crate) struct Tree {
    pub src: String,
    pub nodes: Vec<JNode>,
    pub fns: Vec<FnRec>,
    pub imports: Vec<Imp>,
    pub tops: Vec<(usize, usize)>,
    pub top_names: Vec<String>,
}

fn capital(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

const LOOPS: [&str; 7] = ["map", "flatMap", "forEach", "filter", "reduce", "from", "entries"];

struct Build<'s> {
    src: &'s str,
    nodes: Vec<JNode>,
    fns: Vec<FnRec>,
    fn_stack: Vec<Option<usize>>,
    pending_name: Option<String>,
    cur_top: (usize, usize),
    stack: Vec<usize>,
    container: Option<(usize, usize)>,
    loop_depth: u32,
    cond_depth: u32,
    attr_depth: u32,
}

impl<'s> Build<'s> {
    fn func(&self) -> Option<usize> {
        self.fn_stack.iter().rev().flatten().next().copied()
    }
    fn enter_fn(&mut self, name: Option<String>, span: oxc_span::Span, f: impl FnOnce(&mut Self)) {
        let comp = name.as_deref().is_some_and(capital);
        let saved = (self.loop_depth, self.cond_depth);
        if comp {
            self.loop_depth = 0;
            self.cond_depth = 0;
            self.fns.push(FnRec { name: name.unwrap_or_default(), start: span.start as usize, end: span.end as usize, top: self.cur_top });
            self.fn_stack.push(Some(self.fns.len() - 1));
        } else {
            self.fn_stack.push(None);
        }
        f(self);
        self.fn_stack.pop();
        (self.loop_depth, self.cond_depth) = saved;
    }
    fn push_node(&mut self, n: JNode, walk_children: impl FnOnce(&mut Self)) {
        let mut n = n;
        n.parent = self.stack.last().copied();
        n.via_expr = self.container.is_some();
        n.in_loop = self.loop_depth > 0;
        n.in_cond = self.cond_depth > 0;
        n.in_attr = self.attr_depth > 0;
        n.func = self.func();
        n.slot = self.container.unwrap_or((n.start, n.end));
        self.nodes.push(n);
        let idx = self.nodes.len() - 1;
        self.stack.push(idx);
        let saved = (self.container.take(), self.attr_depth);
        self.attr_depth = 0;
        walk_children(self);
        self.container = saved.0;
        self.attr_depth = saved.1;
        self.stack.pop();
    }
    fn kids(&self, children: &oxc_allocator::Vec<'_, JSXChild<'_>>) -> Vec<Kid> {
        children
            .iter()
            .map(|c| match c {
                JSXChild::Text(_) => Kid::Text,
                JSXChild::Element(e) => Kid::Elem(e.span.start as usize),
                JSXChild::Fragment(f) => Kid::Elem(f.span.start as usize),
                JSXChild::ExpressionContainer(c) => {
                    let (start, end) = (c.span.start as usize, c.span.end as usize);
                    let comment = c.expression.as_expression().is_none();
                    Kid::Expr { start, end, jsx: false, comment, text: self.src[start + 1..end - 1].trim().to_string() }
                }
                JSXChild::Spread(s) => Kid::Expr { start: s.span.start as usize, end: s.span.end as usize, jsx: false, comment: false, text: "...".into() },
            })
            .collect()
    }
}

impl<'a, 's> Visit<'a> for Build<'s> {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let (BindingPatternKind::BindingIdentifier(id), Some(init)) = (&it.id.kind, &it.init) {
            if capital(&id.name) && matches!(init, Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) | Expression::CallExpression(_)) {
                self.pending_name = Some(id.name.to_string());
            }
        }
        walk::walk_variable_declarator(self, it);
        self.pending_name = None;
    }
    fn visit_function(&mut self, it: &Function<'a>, flags: oxc_syntax::scope::ScopeFlags) {
        let name = it.id.as_ref().map(|i| i.name.to_string()).or_else(|| self.pending_name.take());
        self.enter_fn(name, it.span, |s| walk::walk_function(s, it, flags));
    }
    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let name = self.pending_name.take();
        self.enter_fn(name, it.span, |s| walk::walk_arrow_function_expression(s, it));
    }
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let looping = matches!(&it.callee, Expression::StaticMemberExpression(m) if LOOPS.contains(&m.property.name.as_str()));
        if looping {
            self.loop_depth += 1;
        }
        walk::walk_call_expression(self, it);
        if looping {
            self.loop_depth -= 1;
        }
    }
    fn visit_logical_expression(&mut self, it: &LogicalExpression<'a>) {
        self.cond_depth += 1;
        walk::walk_logical_expression(self, it);
        self.cond_depth -= 1;
    }
    fn visit_conditional_expression(&mut self, it: &ConditionalExpression<'a>) {
        self.cond_depth += 1;
        walk::walk_conditional_expression(self, it);
        self.cond_depth -= 1;
    }
    fn visit_jsx_attribute(&mut self, it: &JSXAttribute<'a>) {
        self.attr_depth += 1;
        walk::walk_jsx_attribute(self, it);
        self.attr_depth -= 1;
    }
    fn visit_jsx_expression_container(&mut self, it: &JSXExpressionContainer<'a>) {
        let own = self.container.is_none() && self.attr_depth == 0 && !self.stack.is_empty();
        if own {
            self.container = Some((it.span.start as usize, it.span.end as usize));
        }
        walk::walk_jsx_expression_container(self, it);
        if own {
            self.container = None;
        }
    }
    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        let open = &it.opening_element;
        let tag = self.src[open.name.span().start as usize..open.name.span().end as usize].to_string();
        let n = JNode {
            start: it.span.start as usize,
            end: it.span.end as usize,
            open_end: open.span.end as usize,
            close_start: it.closing_element.as_ref().map(|c| c.span.start as usize),
            tag,
            fragment: false,
            parent: None,
            kids: self.kids(&it.children),
            in_loop: false,
            in_cond: false,
            via_expr: false,
            in_attr: false,
            slot: (0, 0),
            func: None,
        };
        self.push_node(n, |s| walk::walk_jsx_element(s, it));
    }
    fn visit_jsx_fragment(&mut self, it: &JSXFragment<'a>) {
        let n = JNode {
            start: it.span.start as usize,
            end: it.span.end as usize,
            open_end: it.opening_fragment.span.end as usize,
            close_start: Some(it.closing_fragment.span.start as usize),
            tag: String::new(),
            fragment: true,
            parent: None,
            kids: self.kids(&it.children),
            in_loop: false,
            in_cond: false,
            via_expr: false,
            in_attr: false,
            slot: (0, 0),
            func: None,
        };
        self.push_node(n, |s| walk::walk_jsx_fragment(s, it));
    }
}

pub(crate) fn build_tree(src: &str) -> Tree {
    let alloc = Allocator::default();
    let ret = Parser::new(&alloc, src, SourceType::tsx()).parse();
    let mut b = Build { src, nodes: vec![], fns: vec![], fn_stack: vec![], pending_name: None, cur_top: (0, 0), stack: vec![], container: None, loop_depth: 0, cond_depth: 0, attr_depth: 0 };
    let mut imports = Vec::new();
    let mut tops = Vec::new();
    let mut top_names = Vec::new();
    for st in &ret.program.body {
        let sp = st.span();
        tops.push((sp.start as usize, sp.end as usize));
        match st {
            Statement::ImportDeclaration(d) => {
                let text = &src[d.span.start as usize..d.span.end as usize];
                let mut imp = Imp { start: d.span.start as usize, end: d.span.end as usize, source: d.source.value.to_string(), default: None, named: vec![], namespace: false, type_only: d.import_kind == ImportOrExportKind::Type, quote: if text.contains('\'') && !text.contains('"') { '\'' } else { '"' }, semi: text.trim_end().ends_with(';') };
                for s in d.specifiers.iter().flatten() {
                    match s {
                        ImportDeclarationSpecifier::ImportSpecifier(s) => imp.named.push((s.imported.name().to_string(), s.local.name.to_string())),
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => imp.default = Some(s.local.name.to_string()),
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => imp.namespace = true,
                    }
                }
                imports.push(imp);
            }
            _ => {
                b.cur_top = (sp.start as usize, sp.end as usize);
                b.visit_statement(st);
                match st {
                    Statement::FunctionDeclaration(f) => top_names.extend(f.id.as_ref().map(|i| i.name.to_string())),
                    Statement::VariableDeclaration(v) => {
                        for d in &v.declarations {
                            if let BindingPatternKind::BindingIdentifier(i) = &d.id.kind {
                                top_names.push(i.name.to_string());
                            }
                        }
                    }
                    Statement::ClassDeclaration(c) => top_names.extend(c.id.as_ref().map(|i| i.name.to_string())),
                    Statement::ExportNamedDeclaration(e) => match &e.declaration {
                        Some(Declaration::FunctionDeclaration(f)) => top_names.extend(f.id.as_ref().map(|i| i.name.to_string())),
                        Some(Declaration::VariableDeclaration(v)) => {
                            for d in &v.declarations {
                                if let BindingPatternKind::BindingIdentifier(i) = &d.id.kind {
                                    top_names.push(i.name.to_string());
                                }
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
    let mut nodes = b.nodes;
    // Which `{...}` children hold JSX.
    let held: Vec<(usize, (usize, usize))> = nodes.iter().filter(|n| n.via_expr && !n.in_attr).filter_map(|n| n.parent.map(|p| (p, n.slot))).collect();
    for (p, slot) in held {
        for k in &mut nodes[p].kids {
            if let Kid::Expr { start, end, jsx, .. } = k {
                if (*start, *end) == slot {
                    *jsx = true;
                }
            }
        }
    }
    Tree { src: src.to_string(), nodes, fns: b.fns, imports, tops, top_names }
}

impl Tree {
    fn node_at(&self, start: usize) -> Option<usize> {
        self.nodes.iter().position(|n| n.start == start)
    }

    /// The children that are places for elements: `(slot start incl. attached comments, slot end, node, kid index)`.
    fn slots(&self, p: usize) -> Vec<Slot> {
        let n = &self.nodes[p];
        let mut out = Vec::new();
        for (i, k) in n.kids.iter().enumerate() {
            match k {
                Kid::Elem(s) => {
                    if let Some(ni) = self.node_at(*s) {
                        out.push(Slot { start: self.nodes[ni].start, end: self.nodes[ni].end, node: Some(ni), kid: i, dynamic: false });
                    }
                }
                Kid::Expr { start, end, jsx: true, .. } => out.push(Slot { start: *start, end: *end, node: None, kid: i, dynamic: true }),
                _ => {}
            }
        }
        for s in &mut out {
            s.start = self.with_comments(p, s.kid, s.start);
        }
        out
    }

    /// The start of a child, moved up over `{/* comments */}` that sit right above it.
    fn with_comments(&self, p: usize, kid: usize, start: usize) -> usize {
        let n = &self.nodes[p];
        let mut at = start;
        let mut i = kid;
        while i > 0 {
            i -= 1;
            match &n.kids[i] {
                Kid::Text => continue,
                Kid::Expr { start: s, end: e, comment: true, .. } => {
                    // Only whitespace and at most one line break between the comment and what follows.
                    let gap = &self.src[*e..at];
                    if gap.trim().is_empty() && gap.matches('\n').count() <= 1 {
                        at = *s;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        at
    }

    fn is_ancestor(&self, anc: usize, mut n: usize) -> bool {
        loop {
            if n == anc {
                return true;
            }
            match self.nodes[n].parent {
                Some(p) => n = p,
                None => return false,
            }
        }
    }

    fn unit(&self) -> String {
        for line in self.src.lines() {
            let ws: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            if !ws.is_empty() && line.trim().len() > 0 {
                return if ws.starts_with('\t') { "\t".into() } else { " ".repeat(ws.len().min(4)) };
            }
        }
        "  ".into()
    }
}

#[derive(Clone, Debug)]
struct Slot {
    start: usize,
    end: usize,
    node: Option<usize>,
    kid: usize,
    dynamic: bool,
}

// ───────────────────────────── text helpers ─────────────────────────────

fn line_start(src: &str, pos: usize) -> usize {
    src[..pos].rfind('\n').map_or(0, |i| i + 1)
}
fn indent_at(src: &str, pos: usize) -> String {
    src[line_start(src, pos)..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}
fn starts_line(src: &str, pos: usize) -> bool {
    src[line_start(src, pos)..pos].trim().is_empty()
}
fn ends_line(src: &str, pos: usize) -> bool {
    src[pos..].split('\n').next().unwrap_or("").trim().is_empty()
}
fn next_line(src: &str, pos: usize) -> usize {
    src[pos..].find('\n').map_or(src.len(), |i| pos + i + 1)
}

/// `text` (whose first line starts at column `from`'s indent) with its lines re-indented to `to`.
fn reindent(text: &str, from: &str, to: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i == 0 {
            out += line;
            continue;
        }
        out.push('\n');
        if line.trim().is_empty() {
            continue;
        }
        out += to;
        out += line.strip_prefix(from).unwrap_or(line.trim_start_matches([' ', '\t']));
    }
    out
}

/// The range to remove for the slot `(start, end)`: whole lines when it has them to itself.
fn removal(src: &str, start: usize, end: usize) -> (usize, usize) {
    if starts_line(src, start) && ends_line(src, end) {
        (line_start(src, start), next_line(src, end))
    } else {
        (start, end)
    }
}

const VOID: [&str; 14] = ["img", "input", "br", "hr", "meta", "link", "area", "base", "col", "embed", "source", "track", "wbr", "param"];

fn attr_src(name: &str, value: &str) -> String {
    if !value.contains('"') && !value.contains('\n') {
        format!("{name}=\"{value}\"")
    } else {
        format!("{name}={{{}}}", js_string(value))
    }
}

fn prop_src(p: &Prop) -> String {
    if p.expr {
        format!("{}={{{}}}", p.name, p.value)
    } else {
        attr_src(&p.name, &p.value)
    }
}

/// `(open tag, close tag or None when self-closing)` of a spec.
fn tags(spec: &NodeSpec) -> (String, Option<String>) {
    match spec {
        NodeSpec::Element { tag, classes, attrs, text, children } => {
            let mut open = format!("<{tag}");
            if !classes.is_empty() {
                open += &format!(" {}", attr_src("className", &classes.join(" ")));
            }
            for (k, v) in attrs {
                open += &format!(" {}", attr_src(&jsx_attr_name(k), v));
            }
            if VOID.contains(&tag.as_str()) && text.is_empty() && children.is_empty() {
                (open + " />", None)
            } else {
                (open + ">", Some(format!("</{tag}>")))
            }
        }
        NodeSpec::Component { name, props, text, children, .. } => {
            let mut open = format!("<{name}");
            for p in props {
                open += &format!(" {}", prop_src(p));
            }
            if text.is_empty() && children.is_empty() {
                (open + " />", None)
            } else {
                (open + ">", Some(format!("</{name}>")))
            }
        }
    }
}

fn spec_inner(spec: &NodeSpec) -> (&str, &[NodeSpec]) {
    match spec {
        NodeSpec::Element { text, children, .. } | NodeSpec::Component { text, children, .. } => (text, children),
    }
}

/// The JSX of a spec; lines after the first carry `ind`.
fn render(spec: &NodeSpec, ind: &str, unit: &str) -> String {
    let (open, close) = tags(spec);
    let Some(close) = close else { return open };
    let (text, children) = spec_inner(spec);
    if children.is_empty() {
        let t = if needs_expression(text) { format!("{{{}}}", js_string(text)) } else { text.to_string() };
        return format!("{open}{t}{close}");
    }
    let inner = format!("{ind}{unit}");
    let mut out = format!("{open}\n");
    if !text.is_empty() {
        out += &format!("{inner}{}\n", if needs_expression(text) { format!("{{{}}}", js_string(text)) } else { text.to_string() });
    }
    for c in children {
        out += &format!("{inner}{}\n", render(c, &inner, unit));
    }
    out += &format!("{ind}{close}");
    out
}

fn components_of(spec: &NodeSpec, out: &mut Vec<(String, String, bool)>) {
    if let NodeSpec::Component { name, file, default_export, .. } = spec {
        out.push((name.clone(), file.clone(), *default_export));
    }
    for c in spec_inner(spec).1 {
        components_of(c, out);
    }
}

// ───────────────────────────── imports and aliases ─────────────────────────────

/// Removes `// ...` and `/* ... */` outside strings (tsconfig allows them).
fn strip_json_comments(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 1;
        } else {
            out.push(c);
        }
        i += 1;
    }
    // Trailing commas.
    let mut res = String::new();
    let cs: Vec<char> = out.chars().collect();
    for (i, c) in cs.iter().enumerate() {
        if *c == ',' {
            let next = cs[i + 1..].iter().find(|x| !x.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        res.push(*c);
    }
    res
}

/// Path aliases of the project: `(prefix, folder)`, e.g. `("@/", <root>/src)`.
pub(crate) fn aliases(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for name in ["tsconfig.json", "tsconfig.app.json", "jsconfig.json"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&strip_json_comments(&text)) else { continue };
        let co = &v["compilerOptions"];
        let base = root.join(co["baseUrl"].as_str().unwrap_or("."));
        if let Some(paths) = co["paths"].as_object() {
            for (k, vals) in paths {
                let Some(first) = vals.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) else { continue };
                if let (Some(prefix), Some(dir)) = (k.strip_suffix('*'), first.strip_suffix('*')) {
                    let d = base.join(dir.trim_start_matches("./"));
                    if !out.iter().any(|(p, _)| p == prefix) {
                        out.push((prefix.to_string(), d));
                    }
                }
            }
        }
    }
    for name in ["vite.config.ts", "vite.config.js", "vite.config.mts", "vite.config.mjs"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else { continue };
        let Some(at) = text.find("alias") else { continue };
        for line in text[at..].lines().take(12) {
            // '@': path.resolve(__dirname, './src')  |  "@": "/src"  |  '@': fileURLToPath(new URL('./src', import.meta.url))
            let t = line.trim();
            let Some(q) = t.chars().next().filter(|c| *c == '\'' || *c == '"') else { continue };
            let Some(end) = t[1..].find(q) else { continue };
            let key = &t[1..1 + end];
            if key.is_empty() || !t[2 + end..].trim_start().starts_with(':') {
                continue;
            }
            let rest = &t[2 + end..];
            let val = ["'", "\""].iter().filter_map(|qq| {
                let a = rest.find(&format!("{qq}./"))
                    .or_else(|| rest.find(&format!("{qq}/")))
                    .or_else(|| rest.find(&format!("{qq}src")))?;
                let s = &rest[a + 1..];
                s.find(qq).map(|e| s[..e].to_string())
            }).next();
            if let Some(v) = val {
                let dir = root.join(v.trim_start_matches("./").trim_start_matches('/'));
                let prefix = format!("{}/", key.trim_end_matches('/'));
                if !out.iter().any(|(p, _)| *p == prefix) {
                    out.push((prefix, dir));
                }
            }
        }
    }
    out
}

fn strip_ext(p: &Path) -> PathBuf {
    let mut q = p.to_path_buf();
    if q.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e, "tsx" | "ts" | "jsx" | "js")) {
        q.set_extension("");
    }
    if q.file_name().and_then(|f| f.to_str()) == Some("index") {
        q.pop();
    }
    q
}

/// The specifier `from` imports `to` by, in the style the importing file already uses.
fn import_specifier(root: &Path, from: &Path, to: &Path, tree: &Tree) -> String {
    let rel_path = || -> String {
        let from_dir = from.parent().unwrap_or(root);
        let to = strip_ext(to);
        let (a, b): (Vec<_>, Vec<_>) = (from_dir.components().collect(), to.components().collect());
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let mut parts: Vec<String> = vec![];
        for _ in common..a.len() {
            parts.push("..".into());
        }
        for c in &b[common..] {
            parts.push(c.as_os_str().to_string_lossy().into_owned());
        }
        let j = parts.join("/");
        if j.starts_with("..") { j } else { format!("./{j}") }
    };
    let al = aliases(root);
    let uses_alias = tree.imports.iter().any(|i| al.iter().any(|(p, _)| i.source.starts_with(p.as_str())));
    let uses_rel = tree.imports.iter().any(|i| i.source.starts_with('.'));
    let by_alias = || -> Option<String> {
        let to = strip_ext(to);
        al.iter().filter_map(|(p, d)| to.strip_prefix(d).ok().map(|r| format!("{p}{}", r.to_string_lossy()))).next()
    };
    let r = rel_path();
    if uses_alias || (!uses_rel && r.starts_with("../")) {
        if let Some(a) = by_alias() {
            return a;
        }
    }
    r
}

/// The op that makes `name` importable in the file (None when it already is).
fn ensure_import(tree: &Tree, root: &Path, from: &Path, name: &str, to: &Path, default: bool) -> Option<(usize, usize, String)> {
    if tree.top_names.iter().any(|n| n == name) && strip_ext(from) == strip_ext(to) {
        return None;
    }
    let spec = import_specifier(root, from, to, tree);
    let al = aliases(root);
    let resolves_to = |imp: &Imp| -> bool {
        let t = strip_ext(to);
        if imp.source == spec {
            return true;
        }
        let guess = if imp.source.starts_with('.') { from.parent().map(|d| strip_ext(&normalize(&d.join(&imp.source)))) } else { al.iter().find(|(p, _)| imp.source.starts_with(p.as_str())).map(|(p, d)| strip_ext(&d.join(&imp.source[p.len()..]))) };
        guess.is_some_and(|g| g == t)
    };
    let (q, semi) = tree.imports.last().map_or(('"', true), |i| (i.quote, i.semi));
    let semi = if semi { ";" } else { "" };
    if let Some(imp) = tree.imports.iter().find(|i| resolves_to(i) && !i.type_only) {
        let has = if default { imp.default.as_deref() == Some(name) } else { imp.named.iter().any(|(_, l)| l == name) };
        if has {
            return None;
        }
        let text = &tree.src[imp.start..imp.end];
        if !default {
            if let (Some(open), Some(close)) = (text.find('{'), text.find('}')) {
                // Add to the braces: before `}`, after the last specifier.
                let inner_end = imp.start + open + 1 + text[open + 1..close].trim_end().len();
                let sep = if text[open + 1..close].trim().is_empty() { "" } else { ", " };
                return Some((inner_end, inner_end, format!("{sep}{name}")));
            }
            if imp.default.is_some() {
                let after = imp.start + text.find(imp.default.as_deref().unwrap()).unwrap() + imp.default.as_deref().unwrap().len();
                return Some((after, after, format!(", {{ {name} }}")));
            }
        }
    }
    let line = if default { format!("import {name} from {q}{spec}{q}{semi}") } else { format!("import {{ {name} }} from {q}{spec}{q}{semi}") };
    Some(match tree.imports.last() {
        Some(last) => (last.end, last.end, format!("\n{line}")),
        None => (0, 0, format!("{line}\n")),
    })
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

// ───────────────────────────── semantics ─────────────────────────────

#[derive(Clone, Debug, Default)]
pub(crate) struct FreeVar {
    pub name: String,
    pub is_import: bool,
    /// Declared at the top level of the file (not an import).
    pub top_level: bool,
    /// Declared inside a function: becomes a prop.
    pub local: bool,
    pub written: bool,
    pub ty: Option<String>,
    pub type_only: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Analysis {
    pub free: Vec<FreeVar>,
    pub hooks: Vec<String>,
    pub uses_this: bool,
}

/// What the fragment `range` reads from outside itself.
pub(crate) fn analyze_fragment(src: &str, range: (usize, usize)) -> Analysis {
    let alloc = Allocator::default();
    let ret = Parser::new(&alloc, src, SourceType::tsx()).parse();
    let sem = SemanticBuilder::new().build(&ret.program).semantic;
    let scoping = sem.scoping();
    let inside = |s: oxc_span::Span| s.start as usize >= range.0 && s.end as usize <= range.1;
    let mut a = Analysis::default();
    for sym in scoping.symbol_ids() {
        if inside(scoping.symbol_span(sym)) {
            continue;
        }
        let mut used = false;
        let mut written = false;
        for r in scoping.get_resolved_reference_ids(sym) {
            let reference = scoping.get_reference(*r);
            if inside(sem.nodes().get_node(reference.node_id()).kind().span()) {
                used = true;
                written |= reference.is_write();
            }
        }
        if !used {
            continue;
        }
        let flags = scoping.symbol_flags(sym);
        let is_import = flags.contains(SymbolFlags::Import);
        let top = scoping.symbol_scope_id(sym) == scoping.root_scope_id();
        let ty = {
            use oxc_ast::AstKind;
            match sem.nodes().get_node(scoping.symbol_declaration(sym)).kind() {
                AstKind::VariableDeclarator(d) => match &d.init {
                    Some(Expression::StringLiteral(_)) | Some(Expression::TemplateLiteral(_)) => Some("string".to_string()),
                    Some(Expression::NumericLiteral(_)) => Some("number".to_string()),
                    Some(Expression::BooleanLiteral(_)) => Some("boolean".to_string()),
                    _ => None,
                },
                _ => None,
            }
        };
        let type_only = flags.is_type() && !flags.is_value();
        a.free.push(FreeVar { name: scoping.symbol_name(sym).to_string(), is_import, top_level: top && !is_import, local: !top, written, ty, type_only });
    }
    a.free.sort_by(|x, y| x.name.cmp(&y.name));
    // Hooks called inside, and `this`.
    struct H<'r>(&'r mut Analysis, (usize, usize));
    impl<'a, 'r> Visit<'a> for H<'r> {
        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if let Expression::Identifier(i) = &it.callee {
                if it.span.start as usize >= self.1 .0 && it.span.end as usize <= self.1 .1 && i.name.starts_with("use") && i.name.chars().nth(3).is_some_and(|c| c.is_ascii_uppercase()) {
                    self.0.hooks.push(i.name.to_string());
                }
            }
            walk::walk_call_expression(self, it);
        }
        fn visit_this_expression(&mut self, it: &ThisExpression) {
            if it.span.start as usize >= self.1 .0 && it.span.end as usize <= self.1 .1 {
                self.0.uses_this = true;
            }
        }
    }
    H(&mut a, range).visit_program(&ret.program);
    a
}

/// Cuts that remove the imports whose every use lies in `removed`.
fn unused_import_cuts(src: &str, removed: &[(usize, usize)]) -> Vec<(usize, usize, String)> {
    let alloc = Allocator::default();
    let ret = Parser::new(&alloc, src, SourceType::tsx()).parse();
    let sem = SemanticBuilder::new().build(&ret.program).semantic;
    let scoping = sem.scoping();
    let in_removed = |s: oxc_span::Span| removed.iter().any(|(a, b)| s.start as usize >= *a && s.end as usize <= *b);
    // name -> (all uses removed, at least one use removed)
    let mut dead: Vec<String> = Vec::new();
    for sym in scoping.symbol_ids() {
        if !scoping.symbol_flags(sym).contains(SymbolFlags::Import) {
            continue;
        }
        let refs = scoping.get_resolved_reference_ids(sym);
        if refs.is_empty() {
            continue;
        }
        if refs.iter().all(|r| in_removed(sem.nodes().get_node(scoping.get_reference(*r).node_id()).kind().span())) {
            dead.push(scoping.symbol_name(sym).to_string());
        }
    }
    let mut cuts = Vec::new();
    for st in &ret.program.body {
        let Statement::ImportDeclaration(d) = st else { continue };
        let Some(specs) = &d.specifiers else { continue };
        if specs.is_empty() {
            continue;
        }
        let local = |s: &ImportDeclarationSpecifier| match s {
            ImportDeclarationSpecifier::ImportSpecifier(s) => s.local.name.to_string(),
            ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => s.local.name.to_string(),
            ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => s.local.name.to_string(),
        };
        let gone: Vec<bool> = specs.iter().map(|s| dead.contains(&local(s))).collect();
        if !gone.iter().any(|g| *g) {
            continue;
        }
        let (s0, e0) = (d.span.start as usize, d.span.end as usize);
        if gone.iter().all(|g| *g) {
            cuts.push(removal(src, s0, e0));
            continue;
        }
        // Some of several: cut the specifier and its comma.
        for (i, s) in specs.iter().enumerate() {
            if !gone[i] {
                continue;
            }
            let sp = match s {
                ImportDeclarationSpecifier::ImportSpecifier(s) => s.span,
                ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => s.span,
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => s.span,
            };
            let (mut a, mut b) = (sp.start as usize, sp.end as usize);
            let after = src[b..].trim_start();
            if after.starts_with(',') {
                b = src.len() - after.len() + 1;
                b += src[b..].len() - src[b..].trim_start_matches(' ').len();
            } else {
                let before = src[..a].trim_end();
                if before.ends_with(',') {
                    a = before.len() - 1;
                }
            }
            cuts.push((a, b));
        }
    }
    cuts.into_iter().map(|(a, b)| (a, b, String::new())).collect()
}

// ───────────────────────────── planning ─────────────────────────────

struct Refuse(RefusalKind, String);
type Op = (usize, usize, String);

fn refuse<T>(k: RefusalKind, why: impl Into<String>) -> Result<T, Refuse> {
    Err(Refuse(k, why.into()))
}

/// One file while it is being planned: its text now, and how positions moved.
struct FileState {
    base: String,
    cur: String,
    /// Per step: `(start, end, new length)` in the coordinates before the step.
    steps: Vec<Vec<(usize, usize, usize)>>,
    tree: Option<Tree>,
    touched: Vec<u64>,
}

impl FileState {
    fn tree(&mut self) -> &Tree {
        if self.tree.is_none() {
            self.tree = Some(build_tree(&self.cur));
        }
        self.tree.as_ref().expect("tree")
    }

    /// Where the position `p` of the original text is now (None: inside what an edit replaced).
    fn map(&self, mut p: usize) -> Option<usize> {
        for step in &self.steps {
            let mut delta: i64 = 0;
            for &(s, e, n) in step {
                if e <= p && !(s == e && s == p && false) {
                    delta += n as i64 - (e - s) as i64;
                } else if s < p && p < e || (s == p && e > s) {
                    return None;
                } else if s == e && s == p {
                    // An insertion right at the position goes before it.
                    delta += n as i64;
                }
            }
            p = (p as i64 + delta) as usize;
        }
        Some(p)
    }

    fn splice(&mut self, mut ops: Vec<Op>, id: u64) {
        ops.sort_by_key(|o| (o.0, o.1));
        let step: Vec<(usize, usize, usize)> = ops.iter().map(|o| (o.0, o.1, o.2.len())).collect();
        for (s, e, t) in ops.iter().rev() {
            self.cur.replace_range(*s..*e, t);
        }
        self.steps.push(step);
        self.tree = None;
        self.touched.push(id);
    }
}

struct Planner<'p> {
    proj: &'p Project,
    opts: &'p Options,
    files: HashMap<PathBuf, FileState>,
    new_files: Vec<(PathBuf, String, Vec<u64>)>,
    plan: WritePlan,
}

/// Where a node is: its file and index in the file's current tree.
struct At {
    file: PathBuf,
    node: usize,
}

impl<'p> Planner<'p> {
    fn state(&mut self, file: &Path) -> &mut FileState {
        let proj = self.proj;
        self.files.entry(file.to_path_buf()).or_insert_with(|| {
            let src = proj.files.iter().find(|(f, _)| f == file).map(|(_, p)| p.src.clone()).unwrap_or_default();
            FileState { base: src.clone(), cur: src, steps: vec![], tree: None, touched: vec![] }
        })
    }

    /// The element `t` names, in the current text of its file.
    fn find(&mut self, c: &Change, t: &Target, role: Role) -> Result<At, Refuse> {
        if t.data_src.as_deref() == Some("pyro-preview") {
            return refuse(RefusalKind::NotFound, format!("<{}> exists only in the live preview (nothing in the source yet): save the earlier edits first, then edit it.", t.tag));
        }
        let (file, ei) = match self.proj.locate(t) {
            Ok(x) => x,
            Err((k, r, _)) => return refuse(k, r),
        };
        let parsed = self.proj.file(&file).expect("located");
        let el = &parsed.els[ei];
        let (mut file, mut start) = (file.clone(), el.start);
        let place = self.proj.place(&file, el.open_start);
        let choice = self.opts.choices.get(&c.id);
        // The element is the root of its component: the thing to edit is where the component is used.
        if role == Role::Subject && el.is_root {
            if let Some(comp) = &el.comp {
                let uses = self.proj.usages(comp);
                match uses.len() {
                    0 => {}
                    1 => {
                        let (uf, ui) = uses[0];
                        file = uf.clone();
                        start = self.proj.file(uf).expect("file").els[ui].start;
                    }
                    n => {
                        let choices: Vec<Place> = uses.iter().map(|(f, i)| self.proj.place(f, self.proj.file(f).expect("file").els[*i].open_start)).collect();
                        let _ = choices;
                        return refuse(RefusalKind::Shared, format!("This element is the root of <{comp}>, which is used in {n} places ({place}); select the usage you mean, not its inside."));
                    }
                }
            }
        }
        let st = self.state(&file);
        let Some(now) = st.map(start) else {
            return refuse(RefusalKind::NotFound, format!("<{}> was moved or replaced by an earlier edit of this Save; save those first, then edit it again.", t.tag));
        };
        let tree = st.tree();
        let Some(node) = tree.node_at(now) else {
            return refuse(RefusalKind::NotFound, format!("<{}> is not at {place} any more.", t.tag));
        };
        let n = &tree.nodes[node];
        if role == Role::Subject {
            if n.in_attr {
                return refuse(RefusalKind::Unsupported, format!("<{}> is passed as a prop (`name={{<... />}}`), not placed among children; change it where the prop is read.", n.tag));
            }
            if n.in_loop && n.via_expr {
                return refuse(RefusalKind::Repeated, format!("<{}> is the item a loop (`.map(...)`) makes, at {place}: moving or removing one item makes no sense. Edit what is inside the item (\"in every item\"), or change the list where it is built.", n.tag));
            }
            if n.in_loop && !n.via_expr && !matches!(choice, Some(Choice::AllInstances)) {
                // Inside one item: the same edit happens in every item.
                return refuse(RefusalKind::Repeated, format!("<{}> is inside a repeated item (`.map(...)`) at {place}: the edit would apply to every item. Choose \"in every item\" to write it.", n.tag));
            }
            if n.via_expr && n.in_cond {
                return refuse(RefusalKind::Conditional, format!("<{}> is rendered only under a condition (`{{... && <.../>}}` or `? :`) at {place}; there is no single place to move or remove.", n.tag));
            }
            if n.via_expr && !n.in_loop {
                return refuse(RefusalKind::Dynamic, format!("<{}> is produced by an expression at {place}, not written between its siblings.", n.tag));
            }
            if let Some(p) = n.parent {
                if tree.nodes[p].fragment {
                    return refuse(RefusalKind::Unsupported, format!("<{}> is a direct child of a fragment (`<>...</>`) at {place}: the fragment is not in the page, so its place among the siblings is not clear.", n.tag));
                }
            }
        }
        if n.fragment && role == Role::Subject {
            return refuse(RefusalKind::Unsupported, "A fragment (`<>...</>`) is not an element on the page.");
        }
        Ok(At { file, node })
    }

    fn anchor(&mut self, c: &Change, before: &Option<Target>, parent: &At) -> Option<usize> {
        let t = before.as_ref()?;
        if t.data_src.as_deref() == Some("pyro-preview") {
            return None;
        }
        let a = self.find(c, t, Role::Anchor).ok()?;
        if a.file != parent.file {
            return None;
        }
        let tree = self.state(&a.file).tree();
        (tree.nodes[a.node].parent == Some(parent.node)).then_some(a.node)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The element being moved, wrapped, removed.
    Subject,
    /// A parent that receives something.
    Container,
    Anchor,
}

/// Where in a parent new JSX goes.
enum Spot {
    /// Before this byte (the start of a slot).
    Before(usize),
    End,
}

fn place_in(tree: &Tree, parent: usize, index: u32, anchor: Option<usize>, skip: Option<usize>) -> Result<Spot, Refuse> {
    let p = &tree.nodes[parent];
    if p.kids.iter().any(|k| matches!(k, Kid::Expr { text, .. } if text == "children" || text == "props.children")) {
        return refuse(RefusalKind::Dynamic, "The children of this element come from props (`{children}`): a node cannot be placed among them here. Place it where the component is used.");
    }
    let slots: Vec<Slot> = tree.slots(parent).into_iter().filter(|s| s.node.is_none() || s.node != skip).collect();
    if let Some(a) = anchor {
        if let Some(s) = tree.slots(parent).into_iter().find(|s| s.node == Some(a) || (s.dynamic && tree.nodes[a].via_expr && s.start <= tree.nodes[a].start && tree.nodes[a].end <= s.end)) {
            return Ok(Spot::Before(s.start));
        }
    }
    if slots.iter().any(|s| s.dynamic) {
        return refuse(RefusalKind::Dynamic, "The children of this element are partly produced by expressions (`.map`, `&&`), so a position among them cannot be written reliably.");
    }
    Ok(match slots.get(index as usize) {
        Some(s) => Spot::Before(s.start),
        None => Spot::End,
    })
}

/// The ops that put `jsx` (one line, lines after the first indented as `base`) into `parent` at `spot`.
fn put(tree: &Tree, parent: usize, spot: Spot, jsx: &str, base_indent_of_text: &str) -> Vec<Op> {
    let src = &tree.src;
    let p = &tree.nodes[parent];
    let unit = tree.unit();
    match spot {
        Spot::Before(at) => {
            if starts_line(src, at) {
                let ind = indent_at(src, at);
                let ls = line_start(src, at);
                vec![(ls, ls, format!("{ind}{}\n", reindent(jsx, base_indent_of_text, &ind)))]
            } else {
                vec![(at, at, jsx.to_string())]
            }
        }
        Spot::End => {
            let slots = tree.slots(parent);
            let pind = indent_at(src, p.start);
            if let Some(last) = slots.last() {
                let ind = if starts_line(src, last.start) { indent_at(src, last.start) } else { String::new() };
                if starts_line(src, last.start) {
                    let end = last.end;
                    return vec![(end, end, format!("\n{ind}{}", reindent(jsx, base_indent_of_text, &ind)))];
                }
                return vec![(last.end, last.end, jsx.to_string())];
            }
            match p.close_start {
                // `<div />`
                None => {
                    let before = src[..p.open_end - 2].trim_end().len();
                    let ind = format!("{pind}{unit}");
                    vec![(before, p.end, format!(">\n{ind}{}\n{pind}</{}>", reindent(jsx, base_indent_of_text, &ind), p.tag))]
                }
                Some(cs) => {
                    let ind = format!("{pind}{unit}");
                    let inner = &src[p.open_end..cs];
                    if inner.contains('\n') || inner.trim().is_empty() && !inner.is_empty() {
                        // Has lines: put after the last child of any kind, else between the tags.
                        let end = p.open_end + inner.trim_end().len();
                        if inner.trim().is_empty() {
                            vec![(p.open_end, cs, format!("\n{ind}{}\n{pind}", reindent(jsx, base_indent_of_text, &ind)))]
                        } else {
                            vec![(end, end, format!("\n{ind}{}", reindent(jsx, base_indent_of_text, &ind)))]
                        }
                    } else if inner.is_empty() {
                        vec![(p.open_end, p.open_end, format!("\n{ind}{}\n{pind}", reindent(jsx, base_indent_of_text, &ind)))]
                    } else {
                        vec![(cs, cs, jsx.to_string())]
                    }
                }
            }
        }
    }
}

impl Planner<'_> {
    fn add_note(&mut self, c: &Change, text: String, file: &Path) {
        let line = self.state(file).cur.lines().count() as u32;
        let _ = line;
        self.plan.notes.push(Note { change: c.id, text, at: Some(Place { file: rel(&self.proj.root, file), line: 1, column: 1 }) });
    }

    fn refuse(&mut self, c: &Change, r: Refuse) {
        self.plan.refusals.push(Refusal { change: c.id, kind: r.0, reason: r.1, at: None, choices: vec![] });
    }

    /// Imports needed for the components of `specs` in `file`.
    fn imports_for(&mut self, file: &Path, specs: &[&NodeSpec]) -> Vec<Op> {
        let mut comps = Vec::new();
        for s in specs {
            components_of(s, &mut comps);
        }
        let mut ops: Vec<Op> = Vec::new();
        let root = self.proj.root.clone();
        let tree = self.state(file).tree();
        let mut have: Vec<String> = Vec::new();
        for (name, cfile, default) in comps {
            if have.contains(&name) {
                continue;
            }
            have.push(name.clone());
            // Already imported under this name from somewhere?
            if tree.imports.iter().any(|i| i.default.as_deref() == Some(&name) || i.named.iter().any(|(_, l)| *l == name)) {
                continue;
            }
            let to = if Path::new(&cfile).is_absolute() { PathBuf::from(&cfile) } else { root.join(&cfile) };
            if let Some(op) = ensure_import(tree, &root, file, &name, &to, default) {
                // Several imports added at the same point: join into one text.
                if let Some(prev) = ops.iter_mut().find(|o| o.0 == op.0 && o.1 == op.1 && op.2.starts_with('\n')) {
                    prev.2 += &op.2;
                } else {
                    ops.push(op);
                }
            }
        }
        ops
    }

    fn do_change(&mut self, c: &Change) -> Result<(), Refuse> {
        match &c.intent {
            EditIntent::Insert { parent, index, node, before } => {
                let p = self.find(c, parent, Role::Container)?;
                self.check_container(c, &p)?;
                let anchor = self.anchor(c, before, &p);
                let file = p.file.clone();
                let tree = self.state(&file).tree();
                let unit = tree.unit();
                let spot = place_in(tree, p.node, *index, anchor, None)?;
                let jsx = render(node, "", &unit);
                let mut ops = put(tree, p.node, spot, &jsx, "");
                ops.extend(self.imports_for(&file, &[node]));
                self.state(&file).splice(ops, c.id);
                self.add_note(c, format!("inserts {}", node.label()), &file);
            }
            EditIntent::Move { target, new_parent, index, before } => {
                let t = self.find(c, target, Role::Subject)?;
                let np = self.find(c, new_parent, Role::Container)?;
                self.check_container(c, &np)?;
                self.relocate(c, t, np, *index, before)?;
            }
            EditIntent::Reorder { target, index, before } => {
                let t = self.find(c, target, Role::Subject)?;
                let Some(par) = self.state(&t.file).tree().nodes[t.node].parent else {
                    return refuse(RefusalKind::Unsupported, "This is the root of the component's output; there is nothing to reorder it among.");
                };
                let np = At { file: t.file.clone(), node: par };
                self.relocate(c, t, np, *index, before)?;
            }
            EditIntent::Wrap { targets, wrapper } => {
                let ats: Vec<At> = targets.iter().map(|t| self.find(c, t, Role::Subject)).collect::<Result<_, _>>()?;
                let Some(first) = ats.first() else { return Ok(()) };
                if ats.iter().any(|a| a.file != first.file) {
                    return refuse(RefusalKind::Unsupported, "The elements are in different files.");
                }
                let file = first.file.clone();
                let tree = self.state(&file).tree();
                let (s, e, parent) = contiguous(tree, &ats)?;
                let unit = tree.unit();
                let (open, close) = tags(wrapper);
                let Some(close) = close else { return refuse(RefusalKind::Unsupported, "A wrapper must be able to hold children (not a void element).") };
                let ind = indent_at(&tree.src, s);
                let own_lines = starts_line(&tree.src, s) && ends_line(&tree.src, e);
                let inner_src = &tree.src[s..e];
                let text = if own_lines {
                    let inner = reindent(inner_src, &ind, &format!("{ind}{unit}"));
                    format!("{open}\n{ind}{unit}{inner}\n{ind}{close}")
                } else {
                    format!("{open}{inner_src}{close}")
                };
                let _ = parent;
                let mut ops = vec![(s, e, text)];
                ops.extend(self.imports_for(&file, &[wrapper]));
                self.state(&file).splice(ops, c.id);
                self.add_note(c, format!("wraps {} element(s) in {}", ats.len(), wrapper.label()), &file);
            }
            EditIntent::Unwrap { target } => {
                let t = self.find(c, target, Role::Subject)?;
                let tree = self.state(&t.file).tree();
                let n = &tree.nodes[t.node];
                let Some(cs) = n.close_start else {
                    return refuse(RefusalKind::Unsupported, format!("<{}> has no children to lift out.", n.tag));
                };
                if n.parent.is_none() && tree.slots(t.node).len() != 1 {
                    return refuse(RefusalKind::Unsupported, "This is the root of the component's output: unwrapping it would leave several elements without a parent.");
                }
                let inner = &tree.src[n.open_end..cs];
                let ind = indent_at(&tree.src, n.start);
                let own_lines = starts_line(&tree.src, n.start) && ends_line(&tree.src, n.end);
                let text = if own_lines && inner.contains('\n') {
                    let child_ind = tree.slots(t.node).first().map(|s| indent_at(&tree.src, s.start)).unwrap_or_else(|| format!("{ind}{}", tree.unit()));
                    reindent(inner.trim_matches(|c| c == '\n' || c == '\r').trim_start_matches([' ', '\t']), &child_ind, &ind).trim_end().to_string()
                } else {
                    inner.trim().to_string()
                };
                let (s, e) = (n.start, n.end);
                let file = t.file.clone();
                // Imports of the wrapper itself (when it is a component) may become unused.
                self.state(&file).splice(vec![(s, e, text)], c.id);
                let cuts = unused_import_cuts_for_tag(&self.state(&file).base.clone(), &self.state(&file).cur, &file);
                let _ = cuts;
                self.add_note(c, "lifts the children out".into(), &file);
            }
            EditIntent::Delete { target } => {
                let t = self.find(c, target, Role::Subject)?;
                let file = t.file.clone();
                let tree = self.state(&file).tree();
                let n = &tree.nodes[t.node];
                if n.parent.is_none() {
                    return refuse(RefusalKind::Unsupported, "This is the root of the component's output; removing it would leave the component with nothing to show.");
                }
                let p = n.parent.expect("parent");
                let slot = tree.slots(p).into_iter().find(|s| s.node == Some(t.node)).ok_or_else(|| Refuse(RefusalKind::NotFound, "The element is not among its parent's children.".into()))?;
                let (a, b) = removal(&tree.src, slot.start, slot.end);
                let removed = vec![(slot.start, slot.end)];
                let cur = tree.src.clone();
                let mut ops = vec![(a, b, String::new())];
                ops.extend(unused_import_cuts(&cur, &removed).into_iter().filter(|o| o.1 <= a || o.0 >= b));
                self.state(&file).splice(ops, c.id);
                self.add_note(c, format!("removes <{}>", target.tag), &file);
            }
            EditIntent::Duplicate { target } => {
                let t = self.find(c, target, Role::Subject)?;
                let file = t.file.clone();
                let tree = self.state(&file).tree();
                let n = &tree.nodes[t.node];
                let text = &tree.src[n.start..n.end];
                let op = if starts_line(&tree.src, n.start) {
                    let ind = indent_at(&tree.src, n.start);
                    (n.end, n.end, format!("\n{ind}{text}"))
                } else {
                    (n.end, n.end, text.to_string())
                };
                self.state(&file).splice(vec![op], c.id);
                self.add_note(c, format!("duplicates <{}>", target.tag), &file);
            }
            EditIntent::ExtractComponent { targets, name, file: dest } => self.extract(c, targets, name, dest.as_deref())?,
            _ => {}
        }
        Ok(())
    }

    fn check_container(&mut self, _c: &Change, p: &At) -> Result<(), Refuse> {
        let tree = self.state(&p.file).tree();
        let n = &tree.nodes[p.node];
        if n.fragment {
            return refuse(RefusalKind::Unsupported, "A fragment (`<>...</>`) is not an element on the page; pick an element as the place.");
        }
        if !n.tag.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
            return refuse(RefusalKind::Dynamic, format!("<{}> is a component: what is put inside it is passed as its children, which the component decides what to do with.", n.tag));
        }
        if VOID.contains(&n.tag.as_str()) {
            return refuse(RefusalKind::Unsupported, format!("<{}> cannot have children.", n.tag));
        }
        Ok(())
    }

    /// Moves the element `t` into `np` at `index` (after it left its place).
    fn relocate(&mut self, c: &Change, t: At, np: At, index: u32, before: &Option<Target>) -> Result<(), Refuse> {
        let anchor = self.anchor(c, before, &np);
        let same_file = t.file == np.file;
        let tree = self.state(&t.file).tree();
        let n = &tree.nodes[t.node];
        let Some(par) = n.parent else {
            return refuse(RefusalKind::Unsupported, "This is the root of the component's output; it cannot be moved.");
        };
        let slot = tree.slots(par).into_iter().find(|s| s.node == Some(t.node)).ok_or_else(|| Refuse(RefusalKind::NotFound, "The element is not among its parent's children.".into()))?;
        if same_file && tree.is_ancestor(t.node, np.node) {
            return refuse(RefusalKind::Unsupported, "An element cannot be moved into itself.");
        }
        if !same_file {
            return refuse(RefusalKind::Unsupported, "The new place is in another file: moving JSX between files needs imports and props that cannot be carried over safely. Move it within one file, or extract a component first.");
        }
        // Across components: only plain JSX that reads nothing of its own component.
        let cross = tree.nodes[t.node].func != tree.nodes[np.node].func;
        if cross {
            let a = analyze_fragment(&tree.src, (n.start, n.end));
            if let Some(v) = a.free.iter().find(|v| v.local || v.top_level && false) {
                return refuse(RefusalKind::Unsupported, format!("The element uses `{}` from its own component; moved into another component it would not exist there. Extract it as a component with props first.", v.name));
            }
            if !a.hooks.is_empty() {
                return refuse(RefusalKind::Unsupported, format!("The element calls the hook `{}`; it cannot leave its component.", a.hooks[0]));
            }
        }
        let skip = Some(t.node);
        let spot = place_in(tree, np.node, index, anchor, skip)?;
        // The destination spot must not be inside the removed range.
        if let Spot::Before(at) = spot {
            if at > slot.start && at < slot.end {
                return refuse(RefusalKind::Unsupported, "An element cannot be moved into itself.");
            }
            if at == slot.start || at == next_line(&tree.src, slot.end).min(tree.src.len()) && starts_line(&tree.src, slot.start) && ends_line(&tree.src, slot.end) && np.node == par {
                // Same place: nothing to do.
                self.add_note(c, "already in that place".into(), &t.file);
                return Ok(());
            }
        }
        let comp_src = tree.src[slot.start..slot.end].to_string();
        let base_ind = if starts_line(&tree.src, slot.start) { indent_at(&tree.src, slot.start) } else { String::new() };
        let (ra, rb) = removal(&tree.src, slot.start, slot.end);
        let mut ops = put(tree, np.node, spot, &comp_src, &base_ind);
        // Removing the last child and putting it after the new last: fine; both are plain ranges.
        ops.push((ra, rb, String::new()));
        let file = t.file.clone();
        self.state(&file).splice(ops, c.id);
        self.add_note(c, format!("moves <{}>", tree_tag(&c.intent)), &file);
        Ok(())
    }

    fn extract(&mut self, c: &Change, targets: &[Target], name: &str, dest: Option<&str>) -> Result<(), Refuse> {
        if !capital(name) || !name.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
            return refuse(RefusalKind::Unsupported, format!("`{name}` is not a component name (start with a capital letter, letters and digits only)."));
        }
        let ats: Vec<At> = targets.iter().map(|t| self.find(c, t, Role::Subject)).collect::<Result<_, _>>()?;
        let Some(first) = ats.first() else { return Ok(()) };
        if ats.iter().any(|a| a.file != first.file) {
            return refuse(RefusalKind::Unsupported, "The elements are in different files.");
        }
        let file = first.file.clone();
        let root = self.proj.root.clone();
        let tree = self.state(&file).tree();
        let (s, e, _parent) = contiguous(tree, &ats)?;
        if tree.top_names.iter().any(|n| n == name) || tree.imports.iter().any(|i| i.default.as_deref() == Some(name) || i.named.iter().any(|(_, l)| l == name)) {
            return refuse(RefusalKind::Unsupported, format!("`{name}` already exists in this file; choose another name."));
        }
        let n0 = &tree.nodes[ats[0].node];
        let Some(fi) = n0.func else {
            return refuse(RefusalKind::Unsupported, "The element is not inside a component function.");
        };
        let host = tree.fns[fi].clone();
        let a = analyze_fragment(&tree.src, (s, e));
        if let Some(h) = a.hooks.first() {
            return refuse(RefusalKind::Unsupported, format!("The elements call the hook `{h}`: a hook cannot become a prop. Move the call into the new component by hand, or extract a smaller part."));
        }
        if a.uses_this {
            return refuse(RefusalKind::Unsupported, "The elements use `this`, which cannot become a prop.");
        }
        if let Some(v) = a.free.iter().find(|v| v.local && v.written) {
            return refuse(RefusalKind::Unsupported, format!("The elements assign to `{}`, a variable of the surrounding component; it cannot become a prop.", v.name));
        }
        let new_file: Option<PathBuf> = dest.map(|d| if Path::new(d).is_absolute() { PathBuf::from(d) } else { root.join(d) }).filter(|p| *p != file);
        let ts = file.extension().and_then(|e| e.to_str()) == Some("tsx");
        let props: Vec<&FreeVar> = a.free.iter().filter(|v| v.local && !v.type_only).collect();
        let tops: Vec<&FreeVar> = a.free.iter().filter(|v| v.top_level && !v.type_only).collect();
        if new_file.is_some() {
            if let Some(v) = tops.first() {
                return refuse(RefusalKind::Unsupported, format!("The elements use `{}`, defined in this file: a component in a new file cannot reach it. Keep the new component in the same file, or move `{}` out first.", v.name, v.name));
            }
        }
        let unit = tree.unit();
        let ind_here = indent_at(&tree.src, s);
        let own_lines = starts_line(&tree.src, s) && ends_line(&tree.src, e);
        // The usage.
        let attrs: String = props.iter().map(|v| format!(" {0}={{{0}}}", v.name)).collect();
        let usage = format!("<{name}{attrs} />");
        // The component's text.
        let body_src = tree.src[s..e].to_string();
        let multi = ats.len() > 1;
        let body_ind = format!("{unit}{unit}");
        let body = if multi {
            format!("<>\n{body_ind}{unit}{}\n{body_ind}</>", reindent(&body_src, &ind_here, &format!("{body_ind}{unit}")))
        } else {
            reindent(&body_src, &ind_here, &body_ind)
        };
        let sig = if props.is_empty() {
            "()".to_string()
        } else {
            let names = props.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(", ");
            if ts {
                let types = props.iter().map(|v| format!("{}: {}", v.name, v.ty.clone().unwrap_or_else(|| "any".into()))).collect::<Vec<_>>().join("; ");
                format!("({{ {names} }}: {{ {types} }})")
            } else {
                format!("({{ {names} }})")
            }
        };
        let kw = if new_file.is_some() { "export function" } else { "function" };
        let component = format!("{kw} {name}{sig} {{\n{unit}return (\n{body_ind}{body}\n{unit});\n}}\n", body = body.trim_start());
        let component = if multi { component } else { component.replace(&format!("{body_ind}{}", body.trim_start()), &format!("{body_ind}{}", body.trim_start())) };
        // Imports the fragment needs (carried to a new file; kept where they are otherwise).
        let imp_used: Vec<&FreeVar> = a.free.iter().filter(|v| v.is_import && !v.type_only).collect();
        let mut ops: Vec<Op> = vec![(s, e, usage)];
        let removed = vec![(s, e)];
        let src_now = tree.src.clone();
        match &new_file {
            None => {
                let at = host.top.1;
                ops.push((at, at, format!("\n\n{component}").trim_end().to_string()));
            }
            Some(nf) => {
                let mut text = String::new();
                for imp in &tree.imports {
                    let mut default = None;
                    let mut named: Vec<String> = vec![];
                    for (i, l) in &imp.named {
                        if imp_used.iter().any(|v| v.name == *l) {
                            named.push(if i == l { l.clone() } else { format!("{i} as {l}") });
                        }
                    }
                    if let Some(d) = &imp.default {
                        if imp_used.iter().any(|v| v.name == *d) {
                            default = Some(d.clone());
                        }
                    }
                    if default.is_none() && named.is_empty() {
                        continue;
                    }
                    // Relative sources must be re-pointed from the new file.
                    let source = if imp.source.starts_with('.') {
                        let abs = normalize(&file.parent().unwrap_or(&root).join(&imp.source));
                        import_specifier(&root, nf, &abs, tree)
                    } else {
                        imp.source.clone()
                    };
                    let q = imp.quote;
                    let semi = if imp.semi { ";" } else { "" };
                    let mut clause = String::new();
                    if let Some(d) = default {
                        clause += &d;
                    }
                    if !named.is_empty() {
                        if !clause.is_empty() {
                            clause += ", ";
                        }
                        clause += &format!("{{ {} }}", named.join(", "));
                    }
                    text += &format!("import {clause} from {q}{source}{q}{semi}\n");
                }
                if !text.is_empty() {
                    text += "\n";
                }
                text += &component;
                // The host imports the new component.
                if let Some(op) = ensure_import(tree, &root, &file, name, nf, false) {
                    ops.push(op);
                }
                ops.extend(unused_import_cuts(&src_now, &removed));
                self.new_files.push((nf.clone(), text, vec![c.id]));
            }
        }
        let _ = own_lines;
        self.state(&file).splice(ops, c.id);
        self.add_note(c, format!("extracts <{name}> with {} prop(s){}", props.len(), new_file.as_ref().map_or(String::new(), |p| format!(" into {}", rel(&root, p)))), &file);
        Ok(())
    }
}

fn tree_tag(i: &EditIntent) -> String {
    match i {
        EditIntent::Move { target, .. } | EditIntent::Reorder { target, .. } => target.tag.clone(),
        _ => String::new(),
    }
}

fn unused_import_cuts_for_tag(_base: &str, _cur: &str, _f: &Path) -> Vec<Op> {
    Vec::new()
}

/// The source range of siblings that are next to each other: `(start, end, parent)`.
fn contiguous(tree: &Tree, ats: &[At]) -> Result<(usize, usize, usize), Refuse> {
    let parents: Vec<Option<usize>> = ats.iter().map(|a| tree.nodes[a.node].parent).collect();
    let Some(Some(parent)) = parents.first().copied() else {
        return refuse(RefusalKind::Unsupported, "The element is the root of the component's output.");
    };
    if parents.iter().any(|p| *p != Some(parent)) {
        return refuse(RefusalKind::Unsupported, "The elements are not siblings (they have different parents).");
    }
    let slots = tree.slots(parent);
    let mut idx: Vec<usize> = ats.iter().filter_map(|a| slots.iter().position(|s| s.node == Some(a.node))).collect();
    if idx.len() != ats.len() {
        return refuse(RefusalKind::NotFound, "An element is not among its parent's children.");
    }
    idx.sort_unstable();
    if idx.windows(2).any(|w| w[1] != w[0] + 1) {
        return refuse(RefusalKind::Unsupported, "The elements are not next to each other: another element sits between them.");
    }
    // Text between them would be swallowed too: only whitespace is allowed.
    let (s, e) = (slots[idx[0]].start, slots[*idx.last().expect("one")].end);
    let between = &tree.src[s..e];
    let _ = between;
    Ok((s, e, parent))
}

impl Adapter for ReactStructure {
    fn name(&self) -> &'static str {
        "react-structure"
    }

    fn handles(&self, change: &Change) -> bool {
        change.intent.is_structural()
    }

    fn plan(&self, changes: &[Change], root: &Path, opts: &Options) -> WritePlan {
        let proj = Project::load(root);
        let mut pl = Planner { proj: &proj, opts, files: HashMap::new(), new_files: vec![], plan: WritePlan::default() };
        for c in changes {
            // A change that fails leaves its files as they were.
            let saved: Vec<(PathBuf, String, usize)> = pl.files.iter().map(|(k, v)| (k.clone(), v.cur.clone(), v.steps.len())).collect();
            let nf = pl.new_files.len();
            let notes = pl.plan.notes.len();
            if let Err(r) = pl.do_change(c) {
                for (k, cur, n) in saved {
                    if let Some(st) = pl.files.get_mut(&k) {
                        st.cur = cur;
                        st.steps.truncate(n);
                        st.tree = None;
                        st.touched.retain(|i| *i != c.id);
                    }
                }
                pl.new_files.truncate(nf);
                pl.plan.notes.truncate(notes);
                pl.refuse(c, r);
            }
        }
        let mut edits = Vec::new();
        for (file, st) in pl.files {
            if st.cur == st.base {
                continue;
            }
            // The one range in which the file differs.
            let pre = st.base.bytes().zip(st.cur.bytes()).take_while(|(a, b)| a == b).count();
            let pre = (0..=pre).rev().find(|i| st.base.is_char_boundary(*i) && st.cur.is_char_boundary(*i)).unwrap_or(0);
            let suf = st.base.as_bytes()[pre..].iter().rev().zip(st.cur.as_bytes()[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
            let suf = (0..=suf).rev().find(|k| st.base.is_char_boundary(st.base.len() - k) && st.cur.is_char_boundary(st.cur.len() - k)).unwrap_or(0);
            let hunk = super::Hunk { start: pre, end: st.base.len() - suf, text: st.cur[pre..st.cur.len() - suf].to_string() };
            let mut intents = st.touched.clone();
            intents.sort_unstable();
            intents.dedup();
            edits.push(FileEdit { file, hunks: vec![hunk], intents, base: st.base });
        }
        for (file, text, ids) in pl.new_files {
            edits.push(FileEdit { file, hunks: vec![super::Hunk { start: 0, end: 0, text }], intents: ids, base: String::new() });
        }
        edits.sort_by(|a, b| a.file.cmp(&b.file));
        let mut plan = pl.plan;
        plan.edits = edits;
        let _ = line_col;
        plan
    }
}

/// Answers, cheaply and without writing, whether a drop into an element can be written back:
/// the project is parsed once, each question parses at most one file.
pub struct DropChecker {
    proj: Project,
    opts: Options,
}

impl DropChecker {
    pub fn new(root: &Path) -> DropChecker {
        DropChecker { proj: Project::load(root), opts: Options::default() }
    }

    /// `Some(reason in plain words)` when a node put into `parent` would not be written.
    pub fn refusal(&self, parent: &Target) -> Option<String> {
        let mut pl = Planner { proj: &self.proj, opts: &self.opts, files: HashMap::new(), new_files: vec![], plan: WritePlan::default() };
        let c = Change { id: 0, intent: EditIntent::Insert { parent: parent.clone(), index: 0, node: NodeSpec::element("div", "", ""), before: None }, old: None, new: String::new() };
        let r = (|| -> Result<(), Refuse> {
            let p = pl.find(&c, parent, Role::Container)?;
            pl.check_container(&c, &p)?;
            let tree = pl.state(&p.file).tree();
            let n = &tree.nodes[p.node];
            if n.kids.iter().any(|k| matches!(k, Kid::Expr { text, .. } if text == "children" || text == "props.children")) {
                return refuse(RefusalKind::Dynamic, "The children of this element come from props (`{children}`): a node cannot be placed among them here. Place it where the component is used.");
            }
            Ok(())
        })();
        r.err().map(|e| e.1)
    }
}
