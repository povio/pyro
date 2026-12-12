//! The component palette: what the designer can insert. Exported React components of the project
//! (name, file, props read from the TypeScript props type or the destructuring, whether it takes
//! children), grouped by folder, plus HTML primitives (with Tailwind starter classes only in a
//! project that uses Tailwind).
//!
//! [`PaletteCache::scan`] parses a file only when its modification time changed since the last
//! scan, so calling it on every file-change event is cheap. Each entry makes the [`NodeSpec`] to
//! insert (`spec()`), with the required props filled with placeholders of the right type.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use serde::{Deserialize, Serialize};

use crate::edit::{NodeSpec, Prop};
use crate::writeback::project_files;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropInfo {
    pub name: String,
    /// The type as written (`string`, `"a" | "b"`, `() => void`); empty when unknown.
    pub ty: String,
    pub required: bool,
    /// The default as written in the destructuring (`"Click"`, `3`), when it has one.
    pub default: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentEntry {
    pub name: String,
    /// Relative to the project folder.
    pub file: String,
    pub default_export: bool,
    pub props: Vec<PropInfo>,
    /// Takes `children` (a `children` prop, `PropsWithChildren`, `ReactNode` children).
    pub children: bool,
    /// The folder, for grouping (`src/components/ui`).
    pub group: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Primitive {
    pub id: String,
    pub label: String,
    pub spec: NodeSpec,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Palette {
    pub components: Vec<ComponentEntry>,
    pub primitives: Vec<Primitive>,
}

impl Palette {
    /// Components by folder, folders sorted, components by name.
    pub fn groups(&self) -> Vec<(String, Vec<&ComponentEntry>)> {
        let mut m: std::collections::BTreeMap<String, Vec<&ComponentEntry>> = std::collections::BTreeMap::new();
        for c in &self.components {
            m.entry(c.group.clone()).or_default().push(c);
        }
        m.into_iter().collect()
    }
}

impl ComponentEntry {
    /// The node to insert: required props with a placeholder of their type, `children` text when
    /// the component takes children and has no required prop to show.
    pub fn spec(&self) -> NodeSpec {
        let props = self.props.iter().filter(|p| p.required && p.default.is_none() && p.name != "children").map(|p| placeholder(p)).collect();
        NodeSpec::Component { name: self.name.clone(), file: self.file.clone(), default_export: self.default_export, props, text: if self.children { self.name.clone() } else { String::new() }, children: vec![] }
    }
}

/// A value of the prop's type that renders something sensible.
fn placeholder(p: &PropInfo) -> Prop {
    let t = p.ty.trim();
    let lit = |s: &str| Prop { name: p.name.clone(), value: s.into(), expr: false };
    let expr = |s: &str| Prop { name: p.name.clone(), value: s.into(), expr: true };
    if t == "string" || t.is_empty() && false {
        return lit(&p.name);
    }
    if t == "number" {
        return expr("0");
    }
    if t == "boolean" {
        return expr("false");
    }
    if t.contains("=>") {
        return expr("() => {}");
    }
    if t.ends_with("[]") || t.starts_with("Array<") {
        return expr("[]");
    }
    if t.contains("ReactNode") || t.contains("ReactElement") || t.contains("JSX.Element") {
        return lit(&p.name);
    }
    // A union of string literals: the first.
    let first = t.split('|').next().unwrap_or("").trim();
    if (first.starts_with('"') && first.ends_with('"') || first.starts_with('\'') && first.ends_with('\'')) && first.len() >= 2 {
        return lit(&first[1..first.len() - 1]);
    }
    if t.is_empty() {
        return lit(&p.name);
    }
    expr("{} as any")
}

#[derive(Default)]
pub struct PaletteCache {
    files: HashMap<PathBuf, (SystemTime, Vec<ComponentEntry>)>,
    /// Files parsed by the last scan (for tests and logs).
    pub parsed_last: usize,
}

impl PaletteCache {
    pub fn new() -> PaletteCache {
        PaletteCache::default()
    }

    /// The palette of the project at `root`: files changed since the last call are parsed again.
    pub fn scan(&mut self, root: &Path) -> Palette {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let files = project_files(&root, &["tsx", "jsx"]);
        // Starter classes are Tailwind utilities: only a project that has Tailwind gets them.
        let tailwind = crate::writeback::detect::detect(&root).tailwind.is_some();
        self.parsed_last = 0;
        self.files.retain(|f, _| files.contains(f));
        let mut components = Vec::new();
        for f in files {
            let mtime = std::fs::metadata(&f).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            let fresh = matches!(self.files.get(&f), Some((t, _)) if *t == mtime);
            if !fresh {
                let Ok(text) = std::fs::read_to_string(&f) else { continue };
                self.parsed_last += 1;
                let rel = f.strip_prefix(&root).unwrap_or(&f).to_string_lossy().into_owned();
                self.files.insert(f.clone(), (mtime, scan_file(&text, &rel)));
            }
            components.extend(self.files[&f].1.iter().cloned());
        }
        components.sort_by(|a, b| (a.group.as_str(), a.name.as_str()).cmp(&(b.group.as_str(), b.name.as_str())));
        Palette { components, primitives: if tailwind { primitives() } else { primitives_plain() } }
    }
}

/// The HTML primitives without classes, for projects that do not use Tailwind (plain HTML/CSS,
/// CSS modules): the designer styles them afterwards, and the style edits go to the CSS.
pub fn primitives_plain() -> Vec<Primitive> {
    let el = |id: &str, label: &str, spec: NodeSpec| Primitive { id: id.into(), label: label.into(), spec };
    let attrs = |tag: &str, text: &str, a: &[(&str, &str)]| NodeSpec::Element { tag: tag.into(), classes: vec![], text: text.into(), attrs: a.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), children: vec![] };
    let li = |t: &str| NodeSpec::element("li", "", t);
    vec![
        el("div", "Box", NodeSpec::element("div", "", "")),
        el("section", "Section", NodeSpec::element("section", "", "")),
        el("button", "Button", NodeSpec::element("button", "", "Button")),
        el("input", "Input", attrs("input", "", &[("type", "text"), ("placeholder", "Text")])),
        el("img", "Image", attrs("img", "", &[("src", "https://placehold.co/160x160"), ("alt", "")])),
        el("heading", "Heading", NodeSpec::element("h2", "", "Heading")),
        el("text", "Text", NodeSpec::element("p", "", "Text")),
        el("link", "Link", attrs("a", "Link", &[("href", "#")])),
        el("list", "List", NodeSpec::Element { tag: "ul".into(), classes: vec![], text: String::new(), attrs: vec![], children: vec![li("Item one"), li("Item two")] }),
    ]
}

pub fn primitives() -> Vec<Primitive> {
    let el = |id: &str, label: &str, spec: NodeSpec| Primitive { id: id.into(), label: label.into(), spec };
    let li = |t: &str| NodeSpec::element("li", "", t);
    vec![
        el("div", "Box", NodeSpec::element("div", "flex flex-col gap-2 p-4", "")),
        el("section", "Section", NodeSpec::element("section", "flex flex-col gap-4 py-8", "")),
        el("button", "Button", NodeSpec::element("button", "inline-flex items-center rounded-md bg-neutral-900 px-3 py-1.5 text-sm font-medium text-white", "Button")),
        el("input", "Input", NodeSpec::Element { tag: "input".into(), classes: "w-full rounded-md border border-neutral-300 px-3 py-1.5 text-sm".split(' ').map(String::from).collect(), text: String::new(), attrs: vec![("type".into(), "text".into()), ("placeholder".into(), "Type here".into())], children: vec![] }),
        el("img", "Image", NodeSpec::Element { tag: "img".into(), classes: "h-32 w-32 rounded-md object-cover".split(' ').map(String::from).collect(), text: String::new(), attrs: vec![("src".into(), "https://placehold.co/128".into()), ("alt".into(), "".into())], children: vec![] }),
        el("heading", "Heading", NodeSpec::element("h2", "text-2xl font-semibold tracking-tight", "Heading")),
        el("text", "Text", NodeSpec::element("p", "text-base text-neutral-600", "Text")),
        el("link", "Link", NodeSpec::Element { tag: "a".into(), classes: "text-blue-600 underline underline-offset-2".split(' ').map(String::from).collect(), text: "Link".into(), attrs: vec![("href".into(), "#".into())], children: vec![] }),
        el("list", "List", NodeSpec::Element { tag: "ul".into(), classes: "list-disc space-y-1 pl-5".split(' ').map(String::from).collect(), text: String::new(), attrs: vec![], children: vec![li("Item one"), li("Item two"), li("Item three")] }),
    ]
}

// ───────────────────────────── reading a file ─────────────────────────────

fn capital(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

#[derive(Default)]
struct Types {
    /// Type name to members `(name, type text, optional)`.
    map: HashMap<String, Vec<(String, String, bool)>>,
}

fn members(sigs: &oxc_allocator::Vec<'_, TSSignature<'_>>, src: &str) -> Vec<(String, String, bool)> {
    sigs.iter()
        .filter_map(|s| match s {
            TSSignature::TSPropertySignature(p) => {
                let name = match &p.key {
                    PropertyKey::StaticIdentifier(i) => i.name.to_string(),
                    PropertyKey::StringLiteral(s) => s.value.to_string(),
                    _ => return None,
                };
                let ty = p.type_annotation.as_ref().map(|t| src[t.type_annotation.span().start as usize..t.type_annotation.span().end as usize].to_string()).unwrap_or_default();
                Some((name, ty, p.optional))
            }
            _ => None,
        })
        .collect()
}

fn type_members(t: &TSType, src: &str, types: &Types, children: &mut bool) -> Vec<(String, String, bool)> {
    match t {
        TSType::TSTypeLiteral(l) => members(&l.members, src),
        TSType::TSIntersectionType(i) => i.types.iter().flat_map(|t| type_members(t, src, types, children)).collect(),
        TSType::TSTypeReference(r) => {
            let name = src[r.type_name.span().start as usize..r.type_name.span().end as usize].to_string();
            if name.ends_with("PropsWithChildren") {
                *children = true;
                return r.type_arguments.as_ref().and_then(|a| a.params.first()).map(|t| type_members(t, src, types, children)).unwrap_or_default();
            }
            types.map.get(&name).cloned().unwrap_or_default()
        }
        _ => vec![],
    }
}

fn declare(types: &mut Types, d: &Declaration, src: &str) {
    match d {
        Declaration::TSInterfaceDeclaration(i) => {
            types.map.insert(i.id.name.to_string(), members(&i.body.body, src));
        }
        Declaration::TSTypeAliasDeclaration(a) => alias(types, a, src),
        _ => {}
    }
}

fn alias(types: &mut Types, a: &TSTypeAliasDeclaration, src: &str) {
    let m = type_members(&a.type_annotation, src, types, &mut false);
    if !m.is_empty() {
        types.map.insert(a.id.name.to_string(), m);
    }
}

fn read_types(body: &[Statement], src: &str) -> Types {
    let mut types = Types::default();
    for st in body {
        match st {
            Statement::TSInterfaceDeclaration(i) => {
                types.map.insert(i.id.name.to_string(), members(&i.body.body, src));
            }
            Statement::TSTypeAliasDeclaration(a) => alias(&mut types, a, src),
            Statement::ExportNamedDeclaration(e) => {
                if let Some(d) = &e.declaration {
                    declare(&mut types, d, src);
                }
            }
            _ => {}
        }
    }
    types
}

/// Props of a function's first parameter.
fn props_of(params: &FormalParameters, src: &str, types: &Types) -> (Vec<PropInfo>, bool) {
    let mut children = false;
    let Some(p) = params.items.first() else { return (vec![], false) };
    let annotated: Vec<(String, String, bool)> = p.pattern.type_annotation.as_ref().map(|t| type_members(&t.type_annotation, src, types, &mut children)).unwrap_or_default();
    let mut out: Vec<PropInfo> = Vec::new();
    let find = |name: &str| annotated.iter().find(|m| m.0 == name);
    match &p.pattern.kind {
        BindingPatternKind::ObjectPattern(o) => {
            for prop in &o.properties {
                let name = match &prop.key {
                    PropertyKey::StaticIdentifier(i) => i.name.to_string(),
                    PropertyKey::StringLiteral(s) => s.value.to_string(),
                    _ => continue,
                };
                let default = match &prop.value.kind {
                    BindingPatternKind::AssignmentPattern(a) => Some(src[a.right.span().start as usize..a.right.span().end as usize].to_string()),
                    _ => None,
                };
                let (ty, optional) = find(&name).map(|m| (m.1.clone(), m.2)).unwrap_or_default();
                out.push(PropInfo { required: !optional && default.is_none() && find(&name).is_some() || (find(&name).is_none() && annotated.is_empty() && false), name, ty, default });
            }
            // Members the destructuring does not mention (`...rest`) still exist.
            for m in &annotated {
                if !out.iter().any(|p| p.name == m.0) {
                    out.push(PropInfo { name: m.0.clone(), ty: m.1.clone(), required: !m.2, default: None });
                }
            }
        }
        _ => {
            for m in &annotated {
                out.push(PropInfo { name: m.0.clone(), ty: m.1.clone(), required: !m.2, default: None });
            }
        }
    }
    let kids = children || out.iter().any(|p| p.name == "children");
    (out, kids)
}

fn scan_file(text: &str, rel: &str) -> Vec<ComponentEntry> {
    let alloc = Allocator::default();
    let ret = Parser::new(&alloc, text, SourceType::tsx()).parse();
    let body = &ret.program.body;
    let types = read_types(body, text);
    let group = Path::new(rel).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out: Vec<ComponentEntry> = Vec::new();
    let mut local: HashMap<String, (Vec<PropInfo>, bool)> = HashMap::new();
    let mut exports: Vec<(String, bool)> = Vec::new();

    let fn_props = |f: &Function| props_of(&f.params, text, &types);
    let arrow_props = |f: &ArrowFunctionExpression| props_of(&f.params, text, &types);
    let mut note_var = |d: &VariableDeclaration, local: &mut HashMap<String, (Vec<PropInfo>, bool)>| -> Vec<String> {
        let mut names = vec![];
        for decl in &d.declarations {
            let BindingPatternKind::BindingIdentifier(id) = &decl.id.kind else { continue };
            if !capital(&id.name) {
                continue;
            }
            let found = match &decl.init {
                Some(Expression::ArrowFunctionExpression(a)) => Some(arrow_props(a)),
                Some(Expression::FunctionExpression(f)) => Some(fn_props(f)),
                // memo(forwardRef(...)) and friends: props unknown.
                Some(Expression::CallExpression(c)) => c.arguments.first().and_then(|a| match a {
                    Argument::ArrowFunctionExpression(f) => Some(arrow_props(f)),
                    Argument::FunctionExpression(f) => Some(fn_props(f)),
                    _ => None,
                }),
                _ => None,
            };
            if let Some(p) = found {
                local.insert(id.name.to_string(), p);
                names.push(id.name.to_string());
            }
        }
        names
    };
    for st in body {
        match st {
            Statement::FunctionDeclaration(f) => {
                if let Some(id) = f.id.as_ref().filter(|i| capital(&i.name)) {
                    local.insert(id.name.to_string(), fn_props(f));
                }
            }
            Statement::VariableDeclaration(d) => {
                note_var(d, &mut local);
            }
            Statement::ExportNamedDeclaration(e) => match &e.declaration {
                Some(Declaration::FunctionDeclaration(f)) => {
                    if let Some(id) = f.id.as_ref().filter(|i| capital(&i.name)) {
                        local.insert(id.name.to_string(), fn_props(f));
                        exports.push((id.name.to_string(), false));
                    }
                }
                Some(Declaration::VariableDeclaration(d)) => {
                    for n in note_var(d, &mut local) {
                        exports.push((n, false));
                    }
                }
                None => {
                    for s in &e.specifiers {
                        let exported = s.exported.name().to_string();
                        let l = s.local.name().to_string();
                        if capital(&exported) && local.contains_key(&l) {
                            exports.push((l, exported == "default"));
                        }
                    }
                }
                _ => {}
            },
            Statement::ExportDefaultDeclaration(e) => match &e.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                    let name = f.id.as_ref().map(|i| i.name.to_string()).unwrap_or_else(|| Path::new(rel).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                    if capital(&name) {
                        local.insert(name.clone(), fn_props(f));
                        exports.push((name, true));
                    }
                }
                ExportDefaultDeclarationKind::Identifier(i) => {
                    if local.contains_key(i.name.as_str()) {
                        exports.push((i.name.to_string(), true));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    for (name, default_export) in exports {
        if out.iter().any(|c| c.name == name) {
            continue;
        }
        let (props, children) = local.get(&name).cloned().unwrap_or_default();
        out.push(ComponentEntry { name, file: rel.to_string(), default_export, props, children, group: group.clone() });
    }
    out
}
