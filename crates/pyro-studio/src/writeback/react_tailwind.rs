//! React + Tailwind v4: writes element edits into the JSX of `.tsx/.jsx` files.
//!
//! Parser: `oxc_parser` (exact byte spans for every node; builds with the workspace's toolchain
//! and has a visitor). Each file is parsed once into an owned list of [`El`] (spans of the opening
//! tag, attributes, class strings, children, and what surrounds the element: a loop, a component),
//! and every edit is a byte-range replacement, so the rest of the file is never touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

use super::adapter::{Adapter, Choice, Options};
use super::tailwind::{conflicts, group_of, map_style, split_variant, Theme};
use super::{hunks_of, line_col, project_files, rel, FileEdit, Note, Place, Refusal, RefusalKind, WritePlan};
use crate::edit::{Change, EditIntent, Target};

pub struct ReactTailwind;

// ───────────────────────────── parsed model ─────────────────────────────

/// A run of class text inside a string or template: bytes `start..end` are the content.
#[derive(Clone, Debug)]
pub(crate) struct Seg {
    pub start: usize,
    pub end: usize,
    /// A `${...}` follows (`right_open`) or precedes (`left_open`) this run.
    pub left_open: bool,
    pub right_open: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum ClassSite {
    Absent,
    Segs(Vec<Seg>),
    /// `cn(cond && "x")`: no plain string among the arguments; a new one goes in at this byte.
    CallInsert(usize),
    Refuse(RefusalKind, String, usize),
}

#[derive(Clone, Debug)]
pub(crate) enum AttrVal {
    Bool,
    /// `"..."`: the literal with its quotes.
    Str { start: usize, end: usize, value: String },
    Expr { start: usize, end: usize },
}

#[derive(Clone, Debug)]
pub(crate) struct Attr {
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub val: AttrVal,
}

#[derive(Clone, Debug)]
pub(crate) struct StyleProp {
    pub key: String,
    pub start: usize,
    pub end: usize,
    /// `Some(quote)` for a string literal, None for a number.
    pub quote: Option<u8>,
}

#[derive(Clone, Debug)]
pub(crate) enum Child {
    Text { start: usize, end: usize },
    /// `{...}` with the source of what is inside.
    Expr { start: usize, end: usize, lit: Option<(usize, usize)>, what: String },
    Element(usize),
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct El {
    pub start: usize,
    pub tag: String,
    pub name_end: usize,
    pub open_start: usize,
    pub attrs: Vec<Attr>,
    pub spreads: Vec<usize>,
    pub class: ClassSite,
    pub class_attr_start: Option<usize>,
    pub style: Option<Vec<StyleProp>>,
    pub children: Vec<Child>,
    pub in_loop: bool,
    pub comp: Option<String>,
    pub is_root: bool,
}

impl El {
    fn intrinsic(&self) -> bool {
        self.tag.chars().next().is_some_and(|c| c.is_ascii_lowercase())
    }
    fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

pub(crate) struct Parsed {
    pub src: String,
    pub els: Vec<El>,
}

const CLASS_FUNCS: [&str; 7] = ["cn", "clsx", "classNames", "classnames", "twMerge", "cx", "twJoin"];
const LOOP_METHODS: [&str; 7] = ["map", "flatMap", "forEach", "filter", "reduce", "from", "entries"];

struct Collect<'s> {
    src: &'s str,
    els: Vec<El>,
    pending_name: Option<String>,
    /// Names of the functions being visited (None for callbacks).
    fns: Vec<Option<String>>,
    loop_depth: u32,
    jsx_depth: u32,
}

fn capital(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

impl<'s> Collect<'s> {
    fn component(&self) -> Option<String> {
        self.fns.iter().rev().flatten().find(|n| capital(n)).cloned()
    }

    fn tag_name(&self, name: &JSXElementName) -> (String, usize) {
        match name {
            JSXElementName::Identifier(i) => (i.name.to_string(), i.span.end as usize),
            JSXElementName::IdentifierReference(i) => (i.name.to_string(), i.span.end as usize),
            JSXElementName::NamespacedName(n) => (self.src[n.span.start as usize..n.span.end as usize].to_string(), n.span.end as usize),
            JSXElementName::MemberExpression(m) => (self.src[m.span.start as usize..m.span.end as usize].to_string(), m.span.end as usize),
            JSXElementName::ThisExpression(t) => ("this".into(), t.span.end as usize),
        }
    }

    fn lit_seg(&self, s: &StringLiteral) -> Seg {
        Seg { start: s.span.start as usize + 1, end: s.span.end as usize - 1, left_open: false, right_open: false }
    }

    fn template_segs(&self, t: &TemplateLiteral) -> Vec<Seg> {
        let n = t.quasis.len();
        t.quasis.iter().enumerate().map(|(i, q)| Seg { start: q.span.start as usize, end: q.span.end as usize, left_open: i > 0, right_open: i + 1 < n }).collect()
    }

    fn class_expr(&self, e: &Expression) -> ClassSite {
        let at = e.span().start as usize;
        let text = |e: &Expression| self.src[e.span().start as usize..e.span().end as usize].to_string();
        match e {
            Expression::StringLiteral(s) => ClassSite::Segs(vec![self.lit_seg(s)]),
            Expression::TemplateLiteral(t) => {
                if t.expressions.is_empty() {
                    ClassSite::Segs(self.template_segs(t))
                } else {
                    ClassSite::Segs(self.template_segs(t))
                }
            }
            Expression::ParenthesizedExpression(p) => self.class_expr(&p.expression),
            Expression::TSAsExpression(p) => self.class_expr(&p.expression),
            Expression::CallExpression(c) => {
                let callee = match &c.callee {
                    Expression::Identifier(i) => i.name.to_string(),
                    _ => String::new(),
                };
                if CLASS_FUNCS.contains(&callee.as_str()) {
                    let mut segs = Vec::new();
                    for a in &c.arguments {
                        match a {
                            Argument::StringLiteral(s) => segs.push(self.lit_seg(s)),
                            Argument::TemplateLiteral(t) => segs.extend(self.template_segs(t)),
                            _ => {}
                        }
                    }
                    if segs.is_empty() {
                        match c.arguments.first() {
                            Some(a) => ClassSite::CallInsert(a.span().start as usize),
                            None => ClassSite::CallInsert(c.span.end as usize - 1),
                        }
                    } else {
                        ClassSite::Segs(segs)
                    }
                } else {
                    ClassSite::Refuse(RefusalKind::FromProps, format!("The class is computed by a function call (`{}`), not written on the element; change it where that function decides the classes.", text(e)), at)
                }
            }
            Expression::ConditionalExpression(_) | Expression::LogicalExpression(_) => ClassSite::Refuse(RefusalKind::Conditional, format!("The class depends on a condition (`{}`), so there is no single class to change.", short(&text(e))), at),
            Expression::Identifier(i) => ClassSite::Refuse(RefusalKind::FromProps, format!("The class comes from the variable `{}`, not from the element; change it where `{}` is defined.", i.name, i.name), at),
            Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_) => ClassSite::Refuse(RefusalKind::FromProps, format!("The class comes from `{}` (props or data), not from the element; change it where the component is used.", short(&text(e))), at),
            _ => ClassSite::Refuse(RefusalKind::Conditional, format!("The class is built by an expression (`{}`) that cannot be edited safely.", short(&text(e))), at),
        }
    }

    fn style_props(&self, e: &Expression) -> Option<Vec<StyleProp>> {
        let Expression::ObjectExpression(o) = e else { return None };
        let mut out = Vec::new();
        for p in &o.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else { continue };
            let key = match &p.key {
                PropertyKey::StaticIdentifier(i) => i.name.to_string(),
                PropertyKey::StringLiteral(s) => s.value.to_string(),
                _ => continue,
            };
            match &p.value {
                Expression::StringLiteral(s) => out.push(StyleProp { key, start: s.span.start as usize, end: s.span.end as usize, quote: Some(self.src.as_bytes()[s.span.start as usize]) }),
                Expression::NumericLiteral(n) => out.push(StyleProp { key, start: n.span.start as usize, end: n.span.end as usize, quote: None }),
                _ => {}
            }
        }
        Some(out)
    }
}

fn short(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(60).collect::<String>())
    } else {
        one
    }
}

impl<'a, 's> Visit<'a> for Collect<'s> {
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
        self.enter_fn(name, |s| walk::walk_function(s, it, flags));
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let name = self.pending_name.take();
        self.enter_fn(name, |s| walk::walk_arrow_function_expression(s, it));
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let looping = match &it.callee {
            Expression::StaticMemberExpression(m) => LOOP_METHODS.contains(&m.property.name.as_str()),
            _ => false,
        };
        if looping {
            self.loop_depth += 1;
        }
        walk::walk_call_expression(self, it);
        if looping {
            self.loop_depth -= 1;
        }
    }

    fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
        self.loop_depth += 1;
        walk::walk_for_statement(self, it);
        self.loop_depth -= 1;
    }
    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.loop_depth += 1;
        walk::walk_for_of_statement(self, it);
        self.loop_depth -= 1;
    }
    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        self.loop_depth += 1;
        walk::walk_for_in_statement(self, it);
        self.loop_depth -= 1;
    }
    fn visit_while_statement(&mut self, it: &WhileStatement<'a>) {
        self.loop_depth += 1;
        walk::walk_while_statement(self, it);
        self.loop_depth -= 1;
    }

    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        let open = &it.opening_element;
        let (tag, name_end) = self.tag_name(&open.name);
        let mut attrs = Vec::new();
        let mut spreads = Vec::new();
        let mut class = ClassSite::Absent;
        let mut class_attr_start = None;
        let mut style = None;
        for a in &open.attributes {
            match a {
                JSXAttributeItem::SpreadAttribute(s) => spreads.push(s.span.start as usize),
                JSXAttributeItem::Attribute(a) => {
                    let name = match &a.name {
                        JSXAttributeName::Identifier(i) => i.name.to_string(),
                        JSXAttributeName::NamespacedName(n) => self.src[n.span.start as usize..n.span.end as usize].to_string(),
                    };
                    let val = match &a.value {
                        None => AttrVal::Bool,
                        Some(JSXAttributeValue::StringLiteral(s)) => AttrVal::Str { start: s.span.start as usize, end: s.span.end as usize, value: s.value.to_string() },
                        Some(v) => AttrVal::Expr { start: v.span().start as usize, end: v.span().end as usize },
                    };
                    if name == "className" {
                        class_attr_start = Some(a.span.start as usize);
                        class = match &a.value {
                            Some(JSXAttributeValue::StringLiteral(s)) => ClassSite::Segs(vec![self.lit_seg(s)]),
                            Some(JSXAttributeValue::ExpressionContainer(c)) => match c.expression.as_expression() {
                                Some(e) => self.class_expr(e),
                                None => ClassSite::Absent,
                            },
                            _ => ClassSite::Refuse(RefusalKind::Dynamic, "The className is not a string.".into(), a.span.start as usize),
                        };
                    }
                    if name == "style" {
                        if let Some(JSXAttributeValue::ExpressionContainer(c)) = &a.value {
                            style = c.expression.as_expression().and_then(|e| self.style_props(e));
                        }
                    }
                    attrs.push(Attr { name, start: a.span.start as usize, end: a.span.end as usize, val });
                }
            }
        }
        let children = it
            .children
            .iter()
            .map(|c| match c {
                JSXChild::Text(t) => Child::Text { start: t.span.start as usize, end: t.span.end as usize },
                JSXChild::Element(e) => Child::Element(e.span.start as usize),
                JSXChild::ExpressionContainer(c) => {
                    let (start, end) = (c.span.start as usize, c.span.end as usize);
                    let (lit, what) = match c.expression.as_expression() {
                        Some(Expression::StringLiteral(s)) => (Some((s.span.start as usize, s.span.end as usize)), String::new()),
                        Some(e) => (None, describe_expr(e, self.src)),
                        None => (None, "an empty expression".into()),
                    };
                    Child::Expr { start, end, lit, what }
                }
                _ => Child::Other,
            })
            .collect();
        let el = El {
            start: it.span.start as usize,
            tag,
            name_end,
            open_start: open.span.start as usize,
            attrs,
            spreads,
            class,
            class_attr_start,
            style,
            children,
            in_loop: self.loop_depth > 0,
            comp: self.component(),
            is_root: self.jsx_depth == 0,
        };
        self.els.push(el);
        self.jsx_depth += 1;
        walk::walk_jsx_element(self, it);
        self.jsx_depth -= 1;
    }
}

impl<'s> Collect<'s> {
    fn enter_fn(&mut self, name: Option<String>, f: impl FnOnce(&mut Self)) {
        let component = name.as_deref().is_some_and(capital);
        let saved = (self.loop_depth, self.jsx_depth);
        if component {
            self.loop_depth = 0;
            self.jsx_depth = 0;
        }
        self.fns.push(name);
        f(self);
        self.fns.pop();
        (self.loop_depth, self.jsx_depth) = saved;
    }
}

fn describe_expr(e: &Expression, src: &str) -> String {
    let t = short(&src[e.span().start as usize..e.span().end as usize]);
    match e {
        Expression::Identifier(i) => format!("the variable `{}`", i.name),
        Expression::StaticMemberExpression(_) => format!("`{t}` (props or data)"),
        Expression::CallExpression(_) => format!("a function call (`{t}`, a translation or a computed value)"),
        Expression::TemplateLiteral(_) => format!("a template (`{t}`)"),
        _ => format!("an expression (`{t}`)"),
    }
}

pub(crate) fn parse(src: String) -> Parsed {
    let alloc = Allocator::default();
    let st = SourceType::tsx();
    let ret = Parser::new(&alloc, &src, st).parse();
    let mut c = Collect { src: &src, els: Vec::new(), pending_name: None, fns: Vec::new(), loop_depth: 0, jsx_depth: 0 };
    c.visit_program(&ret.program);
    let els = c.els;
    Parsed { src, els }
}

// ───────────────────────────── the project ─────────────────────────────

pub(crate) struct Project {
    pub root: PathBuf,
    pub files: Vec<(PathBuf, Parsed)>,
    pub theme: Theme,
}

impl Project {
    pub(crate) fn load(root: &Path) -> Project {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let files = project_files(&root, &["tsx", "jsx"]).into_iter().filter_map(|f| Some((f.clone(), parse(std::fs::read_to_string(&f).ok()?)))).collect();
        let theme = Theme::load(&root);
        Project { root, files, theme }
    }

    pub(crate) fn file(&self, p: &Path) -> Option<&Parsed> {
        self.files.iter().find(|(f, _)| f == p).map(|(_, x)| x)
    }

    pub(crate) fn place(&self, file: &Path, at: usize) -> Place {
        let (line, column) = self.file(file).map_or((1, 1), |p| line_col(&p.src, at));
        Place { file: rel(&self.root, file), line, column }
    }

    /// The parsed file `name` (a path, a `file://` URL or a dev-server path like `/src/App.tsx`) is.
    pub(crate) fn resolve(&self, name: &str) -> Option<&PathBuf> {
        let n = name.strip_prefix("file://").unwrap_or(name);
        let n = n.split(['?', '#']).next().unwrap_or(n);
        let exact = self.files.iter().find(|(f, _)| f.to_str() == Some(n));
        if let Some((f, _)) = exact {
            return Some(f);
        }
        if let Ok(canon) = Path::new(n).canonicalize() {
            if let Some((f, _)) = self.files.iter().find(|(f, _)| *f == canon) {
                return Some(f);
            }
        }
        let trimmed = n.trim_start_matches('/');
        if let Some((f, _)) = self.files.iter().find(|(f, _)| f.strip_prefix(&self.root).is_ok_and(|r| r.to_str() == Some(trimmed))) {
            return Some(f);
        }
        self.files.iter().find(|(f, _)| f.ends_with(trimmed)).map(|(f, _)| f)
    }

    /// Usages of the component `name`: `(file, element index)`.
    pub(crate) fn usages(&self, name: &str) -> Vec<(&PathBuf, usize)> {
        let mut out = Vec::new();
        for (f, p) in &self.files {
            for (i, e) in p.els.iter().enumerate() {
                if e.tag == name {
                    out.push((f, i));
                }
            }
        }
        out
    }

    /// The element a target is, or why not.
    pub(crate) fn locate(&self, t: &Target) -> Result<(PathBuf, usize), (RefusalKind, String, Option<Place>)> {
        let tag_ok = |e: &El| e.tag.eq_ignore_ascii_case(&t.tag) && e.intrinsic();
        if let Some(s) = t.source.as_ref().filter(|s| !s.inferred) {
            let Some(file) = self.resolve(&s.file) else {
                return Err((RefusalKind::NotFound, format!("The source file {} is not in this project folder.", s.file), None));
            };
            let p = self.file(file).expect("resolved");
            let mut best: Option<(usize, i64)> = None;
            for (i, e) in p.els.iter().enumerate() {
                let (l, c) = line_col(&p.src, e.open_start);
                if l == s.line && tag_ok(e) {
                    let d = (i64::from(c) - i64::from(s.column)).abs();
                    if best.is_none_or(|b| d < b.1) {
                        best = Some((i, d));
                    }
                }
            }
            return match best {
                Some((i, d)) if d <= 1 || p.els.iter().filter(|e| line_col(&p.src, e.open_start).0 == s.line && tag_ok(e)).count() == 1 => Ok((file.clone(), i)),
                _ => Err((RefusalKind::NotFound, format!("There is no <{}> at {}:{} any more; the file changed since the page was loaded.", t.tag, rel(&self.root, file), s.line), Some(Place { file: rel(&self.root, file), line: s.line, column: s.column }))),
            };
        }
        // No usable position: tag, classes and text must pick exactly one element.
        let scope: Vec<&(PathBuf, Parsed)> = match t.source.as_ref().and_then(|s| self.resolve(&s.file)) {
            Some(f) => self.files.iter().filter(|(x, _)| x == f).collect(),
            None => self.files.iter().collect(),
        };
        let dom: Vec<&str> = t.classes.iter().map(String::as_str).collect();
        let mut found = Vec::new();
        for (f, p) in scope {
            for (i, e) in p.els.iter().enumerate() {
                if tag_ok(e) && class_matches(p, e, &dom) && text_matches(p, e, &t.text) {
                    found.push((f.clone(), i));
                }
            }
        }
        let why = if t.source.is_some() { "The source position is only a guess" } else { "The inspector did not find where this element is written" };
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err((RefusalKind::Inferred, format!("{why}, and no <{}> with these classes and this text is in the project, so it was not written.", t.tag), None)),
            n => Err((RefusalKind::Inferred, format!("{why}, and {n} elements <{}> have these classes and this text, so it is not clear which to change. Select the element from the code or give it a unique class.", t.tag), None)),
        }
    }
}

fn static_tokens(p: &Parsed, e: &El) -> Option<Vec<String>> {
    match &e.class {
        ClassSite::Absent => Some(vec![]),
        ClassSite::Segs(segs) => Some(segs.iter().flat_map(|s| p.src[s.start..s.end].split_whitespace().map(str::to_string)).collect()),
        _ => None,
    }
}

fn class_matches(p: &Parsed, e: &El, dom: &[&str]) -> bool {
    match (&e.class, static_tokens(p, e)) {
        (ClassSite::Segs(s), Some(t)) if s.len() == 1 && !s[0].left_open => t.len() == dom.len() && t.iter().all(|c| dom.contains(&c.as_str())),
        (_, Some(t)) => t.iter().all(|c| dom.contains(&c.as_str())),
        _ => true,
    }
}

fn own_text(p: &Parsed, e: &El) -> String {
    let mut out = String::new();
    for c in &e.children {
        match c {
            Child::Text { start, end } => out += &p.src[*start..*end],
            Child::Expr { lit: Some((s, e)), .. } => out += &p.src[*s + 1..*e - 1],
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_matches(p: &Parsed, e: &El, text: &str) -> bool {
    own_text(p, e) == text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ───────────────────────────── planning ─────────────────────────────

/// What to write on one element.
#[derive(Default)]
struct Acc {
    /// `(class, group)` to put in the class list.
    add: Vec<(String, Option<String>)>,
    remove: Vec<String>,
    /// Changes by id, for refusals and notes.
    class_changes: Vec<u64>,
    /// Utility groups to take out (a style declaration removed).
    drop_groups: Vec<String>,
    notes: Vec<(u64, String)>,
}

#[derive(Default)]
struct FileOps {
    ops: Vec<(usize, usize, String)>,
    intents: Vec<u64>,
}

impl Adapter for ReactTailwind {
    fn name(&self) -> &'static str {
        "react-tailwind"
    }

    fn handles(&self, change: &Change) -> bool {
        change.intent.target().is_some() && !change.intent.is_structural()
    }

    fn plan(&self, changes: &[Change], root: &Path, opts: &Options) -> WritePlan {
        let proj = Project::load(root);
        let mut plan = WritePlan::default();
        let mut accs: Vec<((PathBuf, usize), Acc)> = Vec::new();
        let mut files: HashMap<PathBuf, FileOps> = HashMap::new();
        let mut refuse = |plan: &mut WritePlan, id: u64, kind: RefusalKind, reason: String, at: Option<Place>, choices: Vec<Place>| plan.refusals.push(Refusal { change: id, kind, reason, at, choices });

        for c in changes {
            let Some(target) = c.intent.target() else { continue };
            let (file, mut ei) = match proj.locate(target) {
                Ok(x) => x,
                Err((k, r, at)) => {
                    refuse(&mut plan, c.id, k, r, at, vec![]);
                    continue;
                }
            };
            let mut file = file;
            let parsed = proj.file(&file).expect("located");
            let el = &parsed.els[ei];
            let here = proj.place(&file, el.open_start);
            let choice = opts.choices.get(&c.id);
            let is_class_kind = matches!(c.intent, EditIntent::SetStyle { .. } | EditIntent::SetClass { .. });
            let mut note_extra = None;

            // Elements made by a loop.
            if el.in_loop && !matches!(choice, Some(Choice::AllInstances)) {
                refuse(&mut plan, c.id, RefusalKind::Repeated, format!("This element is repeated: it is written once at {here} inside a loop (`.map(...)`), so the edit would change every item. Choose \"all items\" to write it anyway."), Some(here), vec![]);
                continue;
            }
            // Components used in several places.
            if let (Some(comp), false) = (&el.comp, el.in_loop && matches!(choice, Some(Choice::AllInstances))) {
                let uses = proj.usages(comp);
                let in_loop = uses.iter().any(|(f, i)| proj.file(f).is_some_and(|p| p.els[*i].in_loop));
                if uses.len() > 1 || in_loop {
                    let places: Vec<Place> = uses.iter().map(|(f, i)| proj.place(f, proj.file(f).expect("file").els[*i].open_start)).collect();
                    match choice {
                        None => {
                            refuse(&mut plan, c.id, RefusalKind::Shared, format!("This element belongs to <{comp}>, which is used in {} places{}. Edit all of them (changes the component at {here}) or only one place (adds to that usage's className).", uses.len().max(2), if in_loop { ", some in a loop" } else { "" }), Some(here), places);
                            continue;
                        }
                        Some(Choice::AllInstances) => {}
                        Some(Choice::Instance(at)) => {
                            if !is_class_kind {
                                refuse(&mut plan, c.id, RefusalKind::Unsupported, format!("Text and attributes of <{comp}> live in the component, so they cannot be changed for one place only; choose all places."), Some(here), places);
                                continue;
                            }
                            let forwards = el.is_root && (!el.spreads.is_empty() || el.attr("className").is_some_and(|a| src_of(parsed, a.start, a.end).contains("className")) && !matches!(&el.class, ClassSite::Segs(s) if s.len() == 1 && matches!(el.attr("className").map(|a| &a.val), Some(AttrVal::Str { .. }))));
                            if !forwards {
                                refuse(&mut plan, c.id, RefusalKind::Unsupported, format!("<{comp}> does not pass a className to this element, so a usage cannot style it; choose all places to change the component instead."), Some(here), places);
                                continue;
                            }
                            let Some((uf, ui)) = uses.iter().find(|(f, i)| {
                                let p = proj.file(f).expect("file");
                                rel(&proj.root, f) == at.file && line_col(&p.src, p.els[*i].open_start).0 == at.line
                            }) else {
                                refuse(&mut plan, c.id, RefusalKind::NotFound, format!("<{comp}> is not used at {at}."), Some(here), places);
                                continue;
                            };
                            file = (*uf).clone();
                            ei = *ui;
                            note_extra = Some(format!("written on the <{comp}> at {at}; it wins over the component's own classes only if the component merges className (tailwind-merge)"));
                        }
                    }
                }
            }

            let parsed = proj.file(&file).expect("file");
            let el = &parsed.els[ei];
            let at = proj.place(&file, el.open_start);
            let fo = files.entry(file.clone()).or_default();

            match &c.intent {
                EditIntent::SetText { text, .. } => {
                    if !el.intrinsic() {
                        refuse(&mut plan, c.id, RefusalKind::Unsupported, format!("<{}> is a component; its text is written inside it.", el.tag), Some(at), vec![]);
                        continue;
                    }
                    match text_edit(parsed, el, text) {
                        Ok(op) => {
                            fo.ops.push(op);
                            fo.intents.push(c.id);
                            plan.notes.push(Note { change: c.id, text: "replaces the text".into(), at: Some(at) });
                        }
                        Err((k, why)) => refuse(&mut plan, c.id, k, format!("{why} ({at})"), Some(at), vec![]),
                    }
                }
                EditIntent::SetAttribute { name, value, .. } => {
                    if matches!(name.as_str(), "class" | "className" | "style") {
                        refuse(&mut plan, c.id, RefusalKind::Unsupported, format!("`{name}` is written through the class and style editors, not as an attribute."), Some(at), vec![]);
                        continue;
                    }
                    if !el.spreads.is_empty() && el.attr(&jsx_attr_name(name)).is_none() {
                        refuse(&mut plan, c.id, RefusalKind::Spread, format!("The element takes props from a spread (`{{...props}}`) at {at}, so `{name}` may come from there."), Some(at), vec![]);
                        continue;
                    }
                    match attr_edit(parsed, el, name, value.as_deref()) {
                        Ok(op) => {
                            fo.ops.push(op);
                            fo.intents.push(c.id);
                            plan.notes.push(Note { change: c.id, text: format!("sets {name}"), at: Some(at) });
                        }
                        Err((k, why)) => refuse(&mut plan, c.id, k, format!("{why} ({at})"), Some(at), vec![]),
                    }
                }
                EditIntent::SetStyle { property, value, .. } => {
                    // An existing inline style object that has this property keeps it.
                    if let Some(sp) = el.style.as_ref().and_then(|s| s.iter().find(|p| p.key == camel(property))) {
                        let new = match (sp.quote, value.strip_suffix("px").and_then(|n| n.trim().parse::<f64>().ok())) {
                            (None, Some(n)) => format!("{}", if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() }),
                            (None, None) => format!("\"{}\"", value.replace('"', "\\\"")),
                            (Some(q), _) => format!("{}{}{}", q as char, value.replace(q as char, ""), q as char),
                        };
                        fo.ops.push((sp.start, sp.end, new));
                        fo.intents.push(c.id);
                        plan.notes.push(Note { change: c.id, text: format!("updates `{property}` in the element's style object"), at: Some(at) });
                        continue;
                    }
                    if value.trim().is_empty() {
                        let g = map_style(property, "0px", &proj.theme).first().map(|u| u.group.clone());
                        match g {
                            Some(g) => acc_of(&mut accs, &file, ei).drop_groups.push(g),
                            None => {
                                refuse(&mut plan, c.id, RefusalKind::Unsupported, format!("Removing `{property}` has no single class to remove."), Some(at), vec![]);
                                continue;
                            }
                        }
                        let a = acc_of(&mut accs, &file, ei);
                        a.class_changes.push(c.id);
                        a.notes.push((c.id, format!("removes the `{property}` utility")));
                        continue;
                    }
                    let us = map_style(property, value, &proj.theme);
                    if us.is_empty() {
                        refuse(&mut plan, c.id, RefusalKind::Unsupported, format!("`{property}: {value}` has no Tailwind utility."), Some(at), vec![]);
                        continue;
                    }
                    let a = acc_of(&mut accs, &file, ei);
                    a.class_changes.push(c.id);
                    let classes = us.iter().map(|u| u.class.clone()).collect::<Vec<_>>().join(" ");
                    a.notes.push((c.id, format!("`{property}: {value}` as `{classes}`{}", note_extra.as_ref().map_or(String::new(), |n| format!("; {n}")))));
                    for u in us {
                        a.add.push((u.class, Some(u.group)));
                    }
                }
                EditIntent::SetClass { add, remove, .. } => {
                    let a = acc_of(&mut accs, &file, ei);
                    a.class_changes.push(c.id);
                    for cl in add {
                        let (_, u) = split_variant(cl);
                        a.add.push((cl.clone(), group_of(u)));
                    }
                    a.remove.extend(remove.iter().cloned());
                    a.notes.push((c.id, format!("class list: {}{}", c.new, note_extra.as_ref().map_or(String::new(), |n| format!("; {n}")))));
                }
                _ => {}
            }
        }

        // One className edit per element, however many changes touch it.
        for ((file, ei), acc) in accs {
            let parsed = proj.file(&file).expect("file");
            let el = &parsed.els[ei];
            let at = proj.place(&file, el.open_start);
            let fo = files.entry(file.clone()).or_default();
            // Props spread over the element can overrule or supply the class.
            if let Some(last) = el.spreads.last() {
                let safe = el.class_attr_start.is_some_and(|c| c > *last) && matches!(el.class, ClassSite::Segs(_));
                if !safe {
                    for id in &acc.class_changes {
                        refuse(&mut plan, *id, RefusalKind::Spread, format!("The element takes props from a spread (`{{...props}}`) at {at}, which can set or override its className; the edit would not be reliable."), Some(at.clone()), vec![]);
                    }
                    continue;
                }
            }
            match class_ops(parsed, el, &acc) {
                Ok(ops) => {
                    fo.ops.extend(ops);
                    fo.intents.extend(acc.class_changes.iter().copied());
                    for (id, text) in acc.notes {
                        plan.notes.push(Note { change: id, text, at: Some(at.clone()) });
                    }
                }
                Err((k, why, pos)) => {
                    let place = proj.place(&file, pos);
                    for id in &acc.class_changes {
                        refuse(&mut plan, *id, k, format!("{why} ({place})"), Some(place.clone()), vec![]);
                    }
                }
            }
        }

        for (file, fo) in files {
            if fo.ops.is_empty() {
                continue;
            }
            let parsed = proj.file(&file).expect("file");
            let (hunks, rejected) = hunks_of(fo.ops);
            let mut intents = fo.intents;
            intents.sort_unstable();
            intents.dedup();
            for (s, _, _) in rejected {
                let at = proj.place(&file, s);
                for id in &intents {
                    plan.refusals.push(Refusal { change: *id, kind: RefusalKind::Unsupported, reason: format!("Two edits overlap at {at}; apply them one at a time."), at: Some(at.clone()), choices: vec![] });
                }
            }
            plan.edits.push(FileEdit { file, hunks, intents, base: parsed.src.clone() });
        }
        plan.edits.sort_by(|a, b| a.file.cmp(&b.file));
        plan
    }
}

fn acc_of<'a>(accs: &'a mut Vec<((PathBuf, usize), Acc)>, file: &Path, ei: usize) -> &'a mut Acc {
    let i = match accs.iter().position(|(k, _)| k.0 == file && k.1 == ei) {
        Some(i) => i,
        None => {
            accs.push(((file.to_path_buf(), ei), Acc::default()));
            accs.len() - 1
        }
    };
    &mut accs[i].1
}

fn src_of(p: &Parsed, s: usize, e: usize) -> &str {
    &p.src[s..e]
}

pub(crate) fn camel(prop: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in prop.chars() {
        if c == '-' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// HTML attribute names in JSX spelling.
pub(crate) fn jsx_attr_name(n: &str) -> String {
    match n {
        "for" => "htmlFor".into(),
        "tabindex" => "tabIndex".into(),
        "readonly" => "readOnly".into(),
        "maxlength" => "maxLength".into(),
        "autocomplete" => "autoComplete".into(),
        "colspan" => "colSpan".into(),
        "rowspan" => "rowSpan".into(),
        "contenteditable" => "contentEditable".into(),
        "crossorigin" => "crossOrigin".into(),
        "srcset" => "srcSet".into(),
        _ => n.to_string(),
    }
}

// ───────────────────────────── text and attributes ─────────────────────────────

pub(crate) fn needs_expression(text: &str) -> bool {
    text.contains(['{', '}', '<', '>', '&']) || text.contains('\n')
}

pub(crate) fn js_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn text_edit(p: &Parsed, e: &El, text: &str) -> Result<(usize, usize, String), (RefusalKind, String)> {
    let mut candidate: Option<(usize, usize, bool)> = None;
    for c in &e.children {
        match c {
            Child::Text { start, end } => {
                let raw = &p.src[*start..*end];
                if raw.trim().is_empty() {
                    continue;
                }
                if candidate.is_some() {
                    return Err((RefusalKind::Dynamic, "The element has several pieces of text and elements mixed; select the one element that holds the text.".into()));
                }
                let lead = raw.len() - raw.trim_start().len();
                candidate = Some((start + lead, start + lead + raw.trim().len(), false));
            }
            Child::Expr { lit: Some((s, en)), .. } => {
                if candidate.is_some() {
                    return Err((RefusalKind::Dynamic, "The element has several pieces of text mixed together.".into()));
                }
                candidate = Some((*s, *en, true));
            }
            Child::Expr { what, .. } => return Err((RefusalKind::Dynamic, format!("The text comes from {what}, not from the element; change it where that value is defined."))),
            Child::Element(_) => return Err((RefusalKind::Dynamic, "The element contains other elements; select the element that holds the text itself.".into())),
            Child::Other => {}
        }
    }
    let Some((s, en, in_expr)) = candidate else {
        // An empty element gets the text between its tags.
        return Err((RefusalKind::Unsupported, "The element has no text in the source to replace.".into()));
    };
    let new = if in_expr {
        js_string(text)
    } else if needs_expression(text) {
        format!("{{{}}}", js_string(text))
    } else {
        text.to_string()
    };
    Ok((s, en, new))
}

fn attr_edit(p: &Parsed, e: &El, name: &str, value: Option<&str>) -> Result<(usize, usize, String), (RefusalKind, String)> {
    let jsx = jsx_attr_name(name);
    let existing = e.attrs.iter().find(|a| a.name.eq_ignore_ascii_case(&jsx));
    let literal = |v: &str| -> String {
        if !v.contains('"') && !v.contains('\n') {
            format!("\"{v}\"")
        } else if !v.contains('\'') && !v.contains('\n') {
            format!("'{v}'")
        } else {
            format!("{{{}}}", js_string(v))
        }
    };
    match (existing, value) {
        (Some(a), Some(v)) => match &a.val {
            AttrVal::Str { start, end, .. } => Ok((*start, *end, literal(v))),
            AttrVal::Bool => Ok((a.end, a.end, format!("={}", literal(v)))),
            AttrVal::Expr { start, end } => Err((RefusalKind::Dynamic, format!("`{name}` is computed (`{}`), not a plain string.", short(&p.src[*start..*end])))),
        },
        (Some(a), None) => {
            let from = p.src[..a.start].trim_end_matches([' ', '\t']).len();
            let from = if p.src[..from].ends_with('\n') { a.start } else { from };
            Ok((from, a.end, String::new()))
        }
        (None, Some(v)) => Ok((e.name_end, e.name_end, format!(" {jsx}={}", literal(v)))),
        (None, None) => Err((RefusalKind::Unsupported, format!("`{name}` is not on the element in the source."))),
    }
}

// ───────────────────────────── classes ─────────────────────────────

struct Tok {
    start: usize,
    end: usize,
    text: String,
    opaque: bool,
    removed: bool,
    replace: Option<String>,
}

fn class_ops(p: &Parsed, e: &El, acc: &Acc) -> Result<Vec<(usize, usize, String)>, (RefusalKind, String, usize)> {
    let adds: Vec<(String, Option<String>)> = {
        // Later adds of the same group win; the same class is added once.
        let mut v: Vec<(String, Option<String>)> = Vec::new();
        for (c, g) in &acc.add {
            let (var, _) = split_variant(c);
            v.retain(|(c2, g2)| c2 != c && !(g.is_some() && g2.is_some() && split_variant(c2).0 == var && g == g2));
            v.push((c.clone(), g.clone()));
        }
        v
    };
    match &e.class {
        ClassSite::Refuse(k, why, at) => Err((*k, why.clone(), *at)),
        ClassSite::Absent => {
            let classes: Vec<&str> = adds.iter().map(|a| a.0.as_str()).collect();
            if classes.is_empty() {
                return Ok(vec![]);
            }
            Ok(vec![(e.name_end, e.name_end, format!(" className=\"{}\"", classes.join(" ")))])
        }
        ClassSite::CallInsert(at) => {
            let classes: Vec<&str> = adds.iter().map(|a| a.0.as_str()).collect();
            if classes.is_empty() {
                return Ok(vec![]);
            }
            let more = !p.src[*at..].starts_with(')');
            Ok(vec![(*at, *at, format!("\"{}\"{}", classes.join(" "), if more { ", " } else { "" }))])
        }
        ClassSite::Segs(segs) => {
            let mut per_seg: Vec<Vec<Tok>> = segs
                .iter()
                .map(|s| {
                    let content = &p.src[s.start..s.end];
                    let mut toks = Vec::new();
                    let mut i = 0;
                    while i < content.len() {
                        let ws = content[i..].len() - content[i..].trim_start().len();
                        i += ws;
                        if i >= content.len() {
                            break;
                        }
                        let len = content[i..].find(char::is_whitespace).unwrap_or(content.len() - i);
                        let (a, b) = (s.start + i, s.start + i + len);
                        toks.push(Tok { start: a, end: b, text: content[i..i + len].to_string(), opaque: (a == s.start && s.left_open) || (b == s.end && s.right_open), removed: false, replace: None });
                        i += len;
                    }
                    toks
                })
                .collect();
            let primary = segs.iter().position(|s| !s.right_open && !s.left_open);
            let mut appends: Vec<String> = Vec::new();
            for (class, group) in &adds {
                let (var, _) = split_variant(class);
                if per_seg.iter().flatten().any(|t| !t.removed && t.replace.as_deref().unwrap_or(&t.text) == class) {
                    continue;
                }
                let mut hit = false;
                if let Some(g) = group {
                    for t in per_seg.iter_mut().flatten() {
                        if t.opaque || t.removed {
                            continue;
                        }
                        let cur = t.replace.clone().unwrap_or_else(|| t.text.clone());
                        let (v, u) = split_variant(&cur);
                        if v == var && group_of(u).is_some_and(|h| conflicts(g, &h)) {
                            if hit {
                                t.removed = true;
                            } else {
                                t.replace = Some(class.clone());
                                hit = true;
                            }
                        }
                    }
                }
                if !hit {
                    appends.push(class.clone());
                }
            }
            for g in &acc.drop_groups {
                for t in per_seg.iter_mut().flatten() {
                    let (v, u) = split_variant(&t.text);
                    if !t.opaque && v.is_empty() && group_of(u).is_some_and(|h| conflicts(g, &h)) {
                        t.removed = true;
                    }
                }
            }
            for r in &acc.remove {
                for t in per_seg.iter_mut().flatten() {
                    if !t.opaque && t.text == *r {
                        t.removed = true;
                    }
                }
            }
            if !appends.is_empty() && primary.is_none() {
                return Err((RefusalKind::Conditional, "The class is built around variables (`${...}`), so a new class has no safe place to go.".into(), segs[0].start));
            }
            let mut ops = Vec::new();
            for (si, s) in segs.iter().enumerate() {
                let old = &p.src[s.start..s.end];
                let toks = &per_seg[si];
                let lead = &old[..old.len() - old.trim_start().len()];
                let trail = &old[old.trim_end().len()..];
                let mut out = String::new();
                let mut first = true;
                let mut prev_end = s.start + lead.len();
                for t in toks {
                    let ws = &p.src[prev_end..t.start];
                    prev_end = t.end;
                    if t.removed {
                        continue;
                    }
                    if first {
                        out += lead;
                    } else {
                        out += ws;
                    }
                    first = false;
                    out += t.replace.as_deref().unwrap_or(&t.text);
                }
                if Some(si) == primary && !appends.is_empty() {
                    if first {
                        out += lead;
                        out += &appends.join(" ");
                    } else {
                        out += " ";
                        out += &appends.join(" ");
                    }
                    first = false;
                }
                if first {
                    // Everything removed: keep the whitespace as it was only when it was all there was.
                    out += if toks.is_empty() { old } else { "" };
                    ops.push(narrow(s.start, old, &out));
                    continue;
                }
                out += trail;
                if out != old {
                    ops.push(narrow(s.start, old, &out));
                }
            }
            Ok(ops.into_iter().filter(|o| o.0 != o.1 || !o.2.is_empty()).collect())
        }
    }
}

/// The smallest replacement that turns `old` (at byte `at`) into `new`.
fn narrow(at: usize, old: &str, new: &str) -> (usize, usize, String) {
    let pre = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum::<usize>();
    let (o, n) = (&old[pre..], &new[pre..]);
    let suf = o.chars().rev().zip(n.chars().rev()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum::<usize>();
    (at + pre, at + old.len() - suf, n[..n.len() - suf].to_string())
}
