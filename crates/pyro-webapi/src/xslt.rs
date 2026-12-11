//! Minimal XSLT 1.0 processor backing `XSLTProcessor` in `xpath.rs`.
//!
//! Compiles an imported stylesheet document/element into an immutable AST and
//! executes it against a source DOM node using `pyro_dom::xpath` for pattern
//! matching and expression evaluation.

use std::collections::HashMap;
use std::rc::Rc;

use markup5ever::ns;
use pyro_dom::xpath::{number_to_string, XPathError, XPathExpression, XPathNode, XPathValue, XsltEnv};
use pyro_dom::{DocumentKind, Dom, NodeId, NodeKind};
use pyro_js::{JsResult, Scope, Value};

use crate::page::PageDom;
use crate::util::DomResultExt;

const XSLT_NS: &str = "http://www.w3.org/1999/XSL/Transform";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const MAX_CALL_DEPTH: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputMethod {
    Auto,
    Xml,
    Html,
    Text,
}

#[derive(Clone)]
struct CompiledExpr {
    expr: XPathExpression,
    #[allow(dead_code)]
    raw: String,
}

#[derive(Clone)]
enum AvtPart {
    Literal(String),
    Expr(CompiledExpr),
}

type Avt = Vec<AvtPart>;

#[derive(Clone)]
struct AttrSpec {
    name: String,
    ns: String,
    value: Avt,
}

#[derive(Clone)]
struct SortSpec {
    select: CompiledExpr,
    descending: Avt,
    numeric: Avt,
}

#[derive(Clone)]
struct WithParamSpec {
    name: String,
    select: Option<CompiledExpr>,
    body: Vec<Instr>,
}

#[derive(Clone)]
struct VarDecl {
    name: String,
    select: Option<CompiledExpr>,
    body: Vec<Instr>,
}

#[derive(Clone)]
enum Instr {
    Text(String),
    LiteralElement {
        qname: String,
        ns: String,
        attrs: Vec<AttrSpec>,
        body: Vec<Instr>,
    },
    ApplyTemplates {
        select: Option<CompiledExpr>,
        mode: Option<String>,
        sorts: Vec<SortSpec>,
        params: Vec<WithParamSpec>,
    },
    CallTemplate {
        name: String,
        params: Vec<WithParamSpec>,
    },
    ValueOf(CompiledExpr),
    CopyOf(CompiledExpr),
    Copy(Vec<Instr>),
    If {
        test: CompiledExpr,
        body: Vec<Instr>,
    },
    Choose {
        whens: Vec<(CompiledExpr, Vec<Instr>)>,
        otherwise: Vec<Instr>,
    },
    ForEach {
        select: CompiledExpr,
        sorts: Vec<SortSpec>,
        body: Vec<Instr>,
    },
    Element {
        name: Avt,
        ns: Option<Avt>,
        body: Vec<Instr>,
    },
    Attribute {
        name: Avt,
        ns: Option<Avt>,
        body: Vec<Instr>,
    },
    Comment(Vec<Instr>),
    ProcessingInstruction {
        name: Avt,
        body: Vec<Instr>,
    },
    Variable(VarDecl),
    Param(VarDecl),
}

#[derive(Clone)]
struct TemplateRule {
    pattern: Option<CompiledExpr>,
    name: Option<String>,
    mode: Option<String>,
    priority: f64,
    order: usize,
    params: Vec<VarDecl>,
    body: Vec<Instr>,
}

#[derive(Clone)]
pub(crate) struct CompiledStylesheet {
    output_method: OutputMethod,
    params: Vec<VarDecl>,
    variables: Vec<VarDecl>,
    templates: Vec<TemplateRule>,
    keys: HashMap<String, Vec<(CompiledExpr, CompiledExpr)>>,
}

type NsScope = Vec<(String, String)>;

fn compile_xpath(raw: &str, ns: &NsScope) -> Option<CompiledExpr> {
    let mut expr = XPathExpression::parse_xslt(raw).ok()?;
    let _ = expr.resolve_namespaces(|prefix| {
        ns.iter().rev().find(|(p, _)| p == prefix).map(|(_, uri)| uri.clone())
    });
    Some(CompiledExpr { expr, raw: raw.to_owned() })
}

fn parse_avt(raw: &str, ns: &NsScope) -> Option<Avt> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                lit.push('{');
                i += 2;
                continue;
            }
            if !lit.is_empty() {
                parts.push(AvtPart::Literal(std::mem::take(&mut lit)));
            }
            i += 1;
            let mut expr_s = String::new();
            let mut quote: Option<char> = None;
            while i < chars.len() {
                let ec = chars[i];
                if let Some(q) = quote {
                    if ec == q {
                        quote = None;
                    }
                    expr_s.push(ec);
                } else if ec == '\'' || ec == '"' {
                    quote = Some(ec);
                    expr_s.push(ec);
                } else if ec == '}' {
                    break;
                } else {
                    expr_s.push(ec);
                }
                i += 1;
            }
            if i >= chars.len() {
                return None;
            }
            parts.push(AvtPart::Expr(compile_xpath(&expr_s, ns)?));
            i += 1;
        } else if c == '}' {
            if i + 1 < chars.len() && chars[i + 1] == '}' {
                lit.push('}');
                i += 2;
            } else {
                return None;
            }
        } else {
            lit.push(c);
            i += 1;
        }
    }
    if !lit.is_empty() {
        parts.push(AvtPart::Literal(lit));
    }
    Some(parts)
}

fn push_element_ns(dom: &Dom, node: NodeId, scope: &mut NsScope) -> usize {
    let base = scope.len();
    if let Ok(el) = dom.element(node) {
        if let Some(prefix) = &el.name.prefix {
            if !prefix.is_empty() && !el.name.ns.is_empty() {
                scope.push((prefix.to_string(), el.name.ns.to_string()));
            }
        }
        for attr in &el.attrs {
            if attr.name.ns == ns!(xmlns) {
                let prefix = if &*attr.name.local == "xmlns" { "" } else { &*attr.name.local };
                scope.push((prefix.to_owned(), attr.value.to_string()));
            }
        }
    }
    base
}

fn attr_of(dom: &Dom, node: NodeId, local: &str) -> Option<String> {
    dom.get_attribute_ns(node, None, local).ok().flatten().map(str::to_owned)
}

fn xml_space_preserve(dom: &Dom, node: NodeId, inherited: bool) -> bool {
    if let Ok(el) = dom.element(node) {
        for a in &el.attrs {
            if (a.name.ns == ns!(xml) && &*a.name.local == "space")
                || (a.name.ns.is_empty() && &*a.name.local == "xml:space")
            {
                return a.value.trim() == "preserve";
            }
        }
    }
    inherited
}

fn split_pattern_union(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    for ch in raw.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            cur.push(ch);
        } else {
            match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    cur.push(ch);
                }
                '(' | '[' => {
                    depth += 1;
                    cur.push(ch);
                }
                ')' | ']' => {
                    depth = depth.saturating_sub(1);
                    cur.push(ch);
                }
                '|' if depth == 0 => {
                    let t = cur.trim().to_owned();
                    if !t.is_empty() {
                        out.push(t);
                    }
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        }
    }
    let t = cur.trim().to_owned();
    if !t.is_empty() {
        out.push(t);
    }
    out
}

fn default_priority(pattern: &str) -> f64 {
    let p = pattern.trim();
    if p == "*" || p == "@*" || p == "node()" || p == "text()" || p == "comment()" || p == "processing-instruction()" {
        return -0.5;
    }
    if p.ends_with(":*") && !p.contains('/') && !p.contains('[') {
        return -0.25;
    }
    if !p.contains('/') && !p.contains('[') && !p.starts_with("id(") && !p.starts_with("key(") {
        return 0.0;
    }
    0.5
}

fn children_of(dom: &Dom, parent: NodeId) -> Vec<NodeId> {
    dom.children(parent).ok().into_iter().flatten().collect()
}

fn compile_body(dom: &Dom, parent: NodeId, ns: &mut NsScope, preserve_ws: bool) -> Vec<Instr> {
    let mut out = Vec::new();
    for child in children_of(dom, parent) {
        let Ok(node) = dom.node(child) else { continue };
        match &node.kind {
            NodeKind::Text(t) | NodeKind::CData(t) => {
                if preserve_ws || !t.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
                    out.push(Instr::Text(t.to_string()));
                }
            }
            NodeKind::Element(el) => {
                let save = push_element_ns(dom, child, ns);
                let preserve = xml_space_preserve(dom, child, preserve_ws);
                if &*el.name.ns == XSLT_NS {
                    match &*el.name.local {
                        "text" => {
                            let mut s = String::new();
                            for c in children_of(dom, child) {
                                if let Ok(NodeKind::Text(t) | NodeKind::CData(t)) = dom.node(c).map(|n| &n.kind) {
                                    s.push_str(t);
                                }
                            }
                            out.push(Instr::Text(s));
                        }
                        "value-of" => {
                            if let Some(sel) = attr_of(dom, child, "select").and_then(|s| compile_xpath(&s, ns)) {
                                out.push(Instr::ValueOf(sel));
                            }
                        }
                        "copy-of" => {
                            if let Some(sel) = attr_of(dom, child, "select").and_then(|s| compile_xpath(&s, ns)) {
                                out.push(Instr::CopyOf(sel));
                            }
                        }
                        "copy" => {
                            out.push(Instr::Copy(compile_body(dom, child, ns, preserve)));
                        }
                        "if" => {
                            if let Some(test) = attr_of(dom, child, "test").and_then(|s| compile_xpath(&s, ns)) {
                                out.push(Instr::If { test, body: compile_body(dom, child, ns, preserve) });
                            }
                        }
                        "choose" => {
                            let mut whens = Vec::new();
                            let mut otherwise = Vec::new();
                            for sub in children_of(dom, child) {
                                if let Ok(sub_el) = dom.element(sub) {
                                    if &*sub_el.name.ns == XSLT_NS {
                                        let sub_save = push_element_ns(dom, sub, ns);
                                        let sub_pres = xml_space_preserve(dom, sub, preserve);
                                        match &*sub_el.name.local {
                                            "when" => {
                                                if let Some(test) = attr_of(dom, sub, "test").and_then(|s| compile_xpath(&s, ns)) {
                                                    whens.push((test, compile_body(dom, sub, ns, sub_pres)));
                                                }
                                            }
                                            "otherwise" => {
                                                otherwise = compile_body(dom, sub, ns, sub_pres);
                                            }
                                            _ => {}
                                        }
                                        ns.truncate(sub_save);
                                    }
                                }
                            }
                            out.push(Instr::Choose { whens, otherwise });
                        }
                        "for-each" => {
                            if let Some(sel) = attr_of(dom, child, "select").and_then(|s| compile_xpath(&s, ns)) {
                                let mut sorts = Vec::new();
                                for sub in children_of(dom, child) {
                                    if let Ok(sub_el) = dom.element(sub) {
                                        if &*sub_el.name.ns == XSLT_NS && &*sub_el.name.local == "sort" {
                                            if let Some(s) = compile_sort(dom, sub, ns) {
                                                sorts.push(s);
                                            }
                                        }
                                    }
                                }
                                out.push(Instr::ForEach {
                                    select: sel,
                                    sorts,
                                    body: compile_body(dom, child, ns, preserve),
                                });
                            }
                        }
                        "apply-templates" => {
                            let select = attr_of(dom, child, "select").and_then(|s| compile_xpath(&s, ns));
                            let mode = attr_of(dom, child, "mode");
                            let (sorts, params) = compile_sort_and_params(dom, child, ns, preserve);
                            out.push(Instr::ApplyTemplates { select, mode, sorts, params });
                        }
                        "call-template" => {
                            if let Some(name) = attr_of(dom, child, "name") {
                                let (_, params) = compile_sort_and_params(dom, child, ns, preserve);
                                out.push(Instr::CallTemplate { name, params });
                            }
                        }
                        "element" => {
                            if let Some(name) = attr_of(dom, child, "name").and_then(|s| parse_avt(&s, ns)) {
                                let elem_ns = attr_of(dom, child, "namespace").and_then(|s| parse_avt(&s, ns));
                                out.push(Instr::Element {
                                    name,
                                    ns: elem_ns,
                                    body: compile_body(dom, child, ns, preserve),
                                });
                            }
                        }
                        "attribute" => {
                            if let Some(name) = attr_of(dom, child, "name").and_then(|s| parse_avt(&s, ns)) {
                                let attr_ns = attr_of(dom, child, "namespace").and_then(|s| parse_avt(&s, ns));
                                out.push(Instr::Attribute {
                                    name,
                                    ns: attr_ns,
                                    body: compile_body(dom, child, ns, preserve),
                                });
                            }
                        }
                        "comment" => out.push(Instr::Comment(compile_body(dom, child, ns, preserve))),
                        "processing-instruction" => {
                            if let Some(name) = attr_of(dom, child, "name").and_then(|s| parse_avt(&s, ns)) {
                                out.push(Instr::ProcessingInstruction {
                                    name,
                                    body: compile_body(dom, child, ns, preserve),
                                });
                            }
                        }
                        "variable" => {
                            if let Some(v) = compile_var(dom, child, ns, preserve) {
                                out.push(Instr::Variable(v));
                            }
                        }
                        "param" => {
                            if let Some(v) = compile_var(dom, child, ns, preserve) {
                                out.push(Instr::Param(v));
                            }
                        }
                        "fallback" => out.extend(compile_body(dom, child, ns, preserve)),
                        _ => {}
                    }
                } else {
                    let qname = match &el.name.prefix {
                        Some(p) if !p.is_empty() => format!("{p}:{}", el.name.local),
                        _ => el.name.local.to_string(),
                    };
                    let elem_ns = if &*el.name.ns == XSLT_NS { String::new() } else { el.name.ns.to_string() };
                    let mut attrs = Vec::new();
                    for a in &el.attrs {
                        if a.name.ns == ns!(xmlns) || &*a.name.ns == XSLT_NS {
                            continue;
                        }
                        let aqname = match &a.name.prefix {
                            Some(p) if !p.is_empty() => format!("{p}:{}", a.name.local),
                            _ => a.name.local.to_string(),
                        };
                        if let Some(avt) = parse_avt(&a.value, ns) {
                            attrs.push(AttrSpec { name: aqname, ns: a.name.ns.to_string(), value: avt });
                        }
                    }
                    out.push(Instr::LiteralElement {
                        qname,
                        ns: elem_ns,
                        attrs,
                        body: compile_body(dom, child, ns, preserve),
                    });
                }
                ns.truncate(save);
            }
            _ => {}
        }
    }
    out
}

fn compile_var(dom: &Dom, node: NodeId, ns: &NsScope, preserve_ws: bool) -> Option<VarDecl> {
    let name = attr_of(dom, node, "name")?;
    let select = attr_of(dom, node, "select").and_then(|s| compile_xpath(&s, ns));
    let mut ns_copy = ns.clone();
    let body = if select.is_none() { compile_body(dom, node, &mut ns_copy, preserve_ws) } else { Vec::new() };
    Some(VarDecl { name, select, body })
}

fn compile_sort(dom: &Dom, node: NodeId, ns: &NsScope) -> Option<SortSpec> {
    let sel_str = attr_of(dom, node, "select").unwrap_or_else(|| ".".to_owned());
    let select = compile_xpath(&sel_str, ns)?;
    let descending = parse_avt(&attr_of(dom, node, "order").unwrap_or_default(), ns)?;
    let numeric = parse_avt(&attr_of(dom, node, "data-type").unwrap_or_default(), ns)?;
    Some(SortSpec { select, descending, numeric })
}

fn compile_sort_and_params(
    dom: &Dom,
    node: NodeId,
    ns: &mut NsScope,
    preserve: bool,
) -> (Vec<SortSpec>, Vec<WithParamSpec>) {
    let mut sorts = Vec::new();
    let mut params = Vec::new();
    for sub in children_of(dom, node) {
        if let Ok(el) = dom.element(sub) {
            if &*el.name.ns != XSLT_NS {
                continue;
            }
            let save = push_element_ns(dom, sub, ns);
            match &*el.name.local {
                "sort" => {
                    if let Some(s) = compile_sort(dom, sub, ns) {
                        sorts.push(s);
                    }
                }
                "with-param" => {
                    if let Some(name) = attr_of(dom, sub, "name") {
                        let select = attr_of(dom, sub, "select").and_then(|s| compile_xpath(&s, ns));
                        let body = if select.is_none() {
                            compile_body(dom, sub, ns, xml_space_preserve(dom, sub, preserve))
                        } else {
                            Vec::new()
                        };
                        params.push(WithParamSpec { name, select, body });
                    }
                }
                _ => {}
            }
            ns.truncate(save);
        }
    }
    (sorts, params)
}

pub(crate) fn compile_stylesheet(dom: &Dom, style_node: NodeId) -> Option<CompiledStylesheet> {
    let root = match &dom.node(style_node).ok()?.kind {
        NodeKind::Document(_) => dom.document_element(style_node).ok().flatten()?,
        NodeKind::Element(_) => style_node,
        _ => return None,
    };
    let root_el = dom.element(root).ok()?;
    let mut ns = vec![("xml".to_owned(), XML_NS.to_owned())];
    push_element_ns(dom, root, &mut ns);
    let mut output_method = OutputMethod::Auto;
    let mut params = Vec::new();
    let mut variables = Vec::new();
    let mut templates = Vec::new();
    let mut keys: HashMap<String, Vec<(CompiledExpr, CompiledExpr)>> = HashMap::new();

    if &*root_el.name.ns == XSLT_NS && matches!(&*root_el.name.local, "stylesheet" | "transform") {
        let mut order = 0usize;
        for child in children_of(dom, root) {
            let Ok(el) = dom.element(child) else { continue };
            if &*el.name.ns != XSLT_NS {
                continue;
            }
            let save = push_element_ns(dom, child, &mut ns);
            let preserve = xml_space_preserve(dom, child, false);
            match &*el.name.local {
                "output" => {
                    if let Some(m) = attr_of(dom, child, "method") {
                        output_method = match m.as_str() {
                            "html" => OutputMethod::Html,
                            "xml" => OutputMethod::Xml,
                            "text" => OutputMethod::Text,
                            _ => OutputMethod::Auto,
                        };
                    }
                }
                "param" => {
                    if let Some(v) = compile_var(dom, child, &ns, preserve) {
                        params.push(v);
                    }
                }
                "variable" => {
                    if let Some(v) = compile_var(dom, child, &ns, preserve) {
                        variables.push(v);
                    }
                }
                "key" => {
                    if let (Some(name), Some(m), Some(u)) = (
                        attr_of(dom, child, "name"),
                        attr_of(dom, child, "match").and_then(|s| compile_xpath(&s, &ns)),
                        attr_of(dom, child, "use").and_then(|s| compile_xpath(&s, &ns)),
                    ) {
                        keys.entry(name).or_default().push((m, u));
                    }
                }
                "template" => {
                    let match_attr = attr_of(dom, child, "match");
                    let name = attr_of(dom, child, "name");
                    let mode = attr_of(dom, child, "mode");
                    let explicit_prio = attr_of(dom, child, "priority").and_then(|p| p.trim().parse::<f64>().ok());
                    let body_all = compile_body(dom, child, &mut ns, preserve);
                    let mut tpl_params = Vec::new();
                    let mut body = Vec::new();
                    for instr in body_all {
                        if body.is_empty() {
                            if let Instr::Param(p) = instr {
                                tpl_params.push(p);
                                continue;
                            }
                        }
                        body.push(instr);
                    }
                    if let Some(pat) = match_attr {
                        for alt in split_pattern_union(&pat) {
                            if let Some(compiled) = compile_xpath(&alt, &ns) {
                                templates.push(TemplateRule {
                                    pattern: Some(compiled),
                                    name: name.clone(),
                                    mode: mode.clone(),
                                    priority: explicit_prio.unwrap_or_else(|| default_priority(&alt)),
                                    order,
                                    params: tpl_params.clone(),
                                    body: body.clone(),
                                });
                                order += 1;
                            }
                        }
                    } else if name.is_some() {
                        templates.push(TemplateRule {
                            pattern: None,
                            name,
                            mode,
                            priority: explicit_prio.unwrap_or(0.0),
                            order,
                            params: tpl_params,
                            body,
                        });
                        order += 1;
                    }
                }
                _ => {}
            }
            ns.truncate(save);
        }
    } else if dom.get_attribute_ns(root, Some(XSLT_NS), "version").ok().flatten().is_some() {
        let mut fake_ns = ns.clone();
        if let Some(pattern) = compile_xpath("/", &ns) {
            let parent = dom.parent(root).ok().flatten();
            let body = if let Some(p) = parent {
                compile_body(dom, p, &mut fake_ns, false)
            } else {
                Vec::new()
            };
            templates.push(TemplateRule {
                pattern: Some(pattern),
                name: None,
                mode: None,
                priority: 0.0,
                order: 0,
                params: Vec::new(),
                body,
            });
        }
    } else {
        return None;
    }

    Some(CompiledStylesheet { output_method, params, variables, templates, keys })
}

struct ExecEnv<'a> {
    dom: &'a Dom,
    current: XPathNode,
    vars: &'a HashMap<String, XPathValue>,
    keys: &'a HashMap<String, Vec<(CompiledExpr, CompiledExpr)>>,
}

const XSLT1_FUNCTIONS: &[&str] = &[
    "boolean",
    "ceiling",
    "concat",
    "contains",
    "count",
    "current",
    "document",
    "element-available",
    "false",
    "floor",
    "format-number",
    "function-available",
    "generate-id",
    "id",
    "key",
    "lang",
    "last",
    "local-name",
    "name",
    "namespace-uri",
    "normalize-space",
    "not",
    "number",
    "position",
    "round",
    "starts-with",
    "string",
    "string-length",
    "substring",
    "substring-after",
    "substring-before",
    "sum",
    "system-property",
    "translate",
    "true",
    "unparsed-entity-uri",
];

impl XsltEnv for ExecEnv<'_> {
    fn current_node(&self) -> XPathNode {
        self.current
    }

    fn variable(&self, name: &str) -> Option<XPathValue> {
        self.vars.get(name).cloned()
    }

    fn call_function(&self, name: &str, args: Vec<XPathValue>) -> Result<Option<XPathValue>, XPathError> {
        let local = name.rsplit(':').next().unwrap_or(name);
        Ok(Some(match local {
            "function-available" => {
                let q = args.first().map(|v| v.to_string(self.dom)).unwrap_or_default();
                let fn_name = q.rsplit(':').next().unwrap_or(&q);
                XPathValue::Boolean(!q.contains(':') && XSLT1_FUNCTIONS.contains(&fn_name))
            }
            "element-available" => {
                let q = args.first().map(|v| v.to_string(self.dom)).unwrap_or_default();
                let el = q.rsplit(':').next().unwrap_or(&q);
                XPathValue::Boolean(matches!(
                    el,
                    "apply-imports"
                        | "apply-templates"
                        | "attribute"
                        | "call-template"
                        | "choose"
                        | "comment"
                        | "copy"
                        | "copy-of"
                        | "element"
                        | "fallback"
                        | "for-each"
                        | "if"
                        | "message"
                        | "number"
                        | "otherwise"
                        | "processing-instruction"
                        | "text"
                        | "value-of"
                        | "variable"
                        | "when"
                ))
            }
            "document" => {
                // Disabled per browser XSLT security policy (`xml/xslt/document-function.window.js`).
                XPathValue::NodeSet(Vec::new())
            }
            "current" => XPathValue::NodeSet(vec![self.current]),
            "generate-id" => {
                let target = match args.first() {
                    Some(XPathValue::NodeSet(ns)) => ns.first().copied(),
                    Some(_) | None => Some(self.current),
                };
                let s = match target {
                    Some(XPathNode::Node(id)) => format!("id-{:?}", id),
                    Some(XPathNode::Attr { element, index }) => format!("id-{:?}-a{}", element, index),
                    None => String::new(),
                };
                XPathValue::String(s)
            }
            "system-property" => {
                let q = args.first().map(|v| v.to_string(self.dom)).unwrap_or_default();
                let prop = q.rsplit(':').next().unwrap_or(&q);
                match prop {
                    "version" => XPathValue::Number(1.0),
                    "vendor" => XPathValue::String("LightningPanda".to_owned()),
                    "vendor-url" => XPathValue::String(String::new()),
                    _ => XPathValue::String(String::new()),
                }
            }
            "format-number" => {
                let n = args.first().map(|v| v.to_number(self.dom)).unwrap_or(f64::NAN);
                XPathValue::String(number_to_string(n))
            }
            "key" => {
                let _ = self.keys;
                XPathValue::NodeSet(Vec::new())
            }
            "unparsed-entity-uri" => XPathValue::String(String::new()),
            _ => return Ok(None),
        }))
    }
}

struct Processor<'a> {
    sheet: &'a CompiledStylesheet,
    src_dom: &'a Dom,
    out_dom: &'a mut Dom,
    out_doc: NodeId,
    default_html_ns: bool,
    disable_scripts: bool,
    depth: usize,
}

impl Processor<'_> {
    fn eval(
        &self,
        ce: &CompiledExpr,
        node: XPathNode,
        pos: usize,
        size: usize,
        current: XPathNode,
        vars: &HashMap<String, XPathValue>,
    ) -> XPathValue {
        let env = ExecEnv { dom: self.src_dom, current, vars, keys: &self.sheet.keys };
        ce.expr.evaluate_xslt(self.src_dom, node, pos, size, &env).unwrap_or(XPathValue::String(String::new()))
    }

    fn eval_avt(
        &self,
        avt: &[AvtPart],
        node: XPathNode,
        pos: usize,
        size: usize,
        current: XPathNode,
        vars: &HashMap<String, XPathValue>,
    ) -> String {
        let mut out = String::new();
        for p in avt {
            match p {
                AvtPart::Literal(s) => out.push_str(s),
                AvtPart::Expr(ce) => out.push_str(&self.eval(ce, node, pos, size, current, vars).to_string(self.src_dom)),
            }
        }
        out
    }

    fn append_text(&mut self, parent: NodeId, s: &str) {
        if s.is_empty() {
            return;
        }
        if let Ok(Some(last)) = self.out_dom.last_child(parent) {
            if let Ok(NodeKind::Text(existing)) = self.out_dom.node(last).map(|n| &n.kind) {
                let len = existing.len() as u32;
                let _ = self.out_dom.replace_data(last, len, 0, s);
                return;
            }
        }
        if let Ok(t) = self.out_dom.create_text(self.out_doc, s) {
            let _ = self.out_dom.append_child(parent, t);
        }
    }

    fn create_output_element(&mut self, ns: Option<&str>, qname: &str) -> Option<NodeId> {
        let id = self.out_dom.create_element_ns(self.out_doc, ns, qname).ok()?;
        if self.disable_scripts && qname.rsplit(':').next() == Some("script") {
            let _ = self.out_dom.mark_script_started(id);
        }
        Some(id)
    }

    fn copy_source_node(&mut self, parent: NodeId, xnode: XPathNode) {
        match xnode {
            XPathNode::Attr { element, index } => {
                if let Ok(el) = self.src_dom.element(element) {
                    if let Some(a) = el.attrs.get(index) {
                        if matches!(self.out_dom.node(parent).map(|n| &n.kind), Ok(NodeKind::Element(_))) {
                            let qn = match &a.name.prefix {
                                Some(p) if !p.is_empty() => format!("{p}:{}", a.name.local),
                                _ => a.name.local.to_string(),
                            };
                            let ns_opt = if a.name.ns.is_empty() { None } else { Some(&*a.name.ns) };
                            let _ = self.out_dom.set_attribute_ns(parent, ns_opt, &qn, &a.value);
                        }
                    }
                }
            }
            XPathNode::Node(src) => {
                let Ok(node) = self.src_dom.node(src) else { return };
                match &node.kind {
                    NodeKind::Document(_) | NodeKind::Fragment(_) => {
                        for c in children_of(self.src_dom, src) {
                            self.copy_source_node(parent, XPathNode::Node(c));
                        }
                    }
                    NodeKind::Element(el) => {
                        let qn = match &el.name.prefix {
                            Some(p) if !p.is_empty() => format!("{p}:{}", el.name.local),
                            _ => el.name.local.to_string(),
                        };
                        let ns_opt = if el.name.ns.is_empty() { None } else { Some(&*el.name.ns) };
                        let attrs: Vec<(Option<String>, String, String)> = el
                            .attrs
                            .iter()
                            .filter(|a| a.name.ns != ns!(xmlns))
                            .map(|a| {
                                let aqn = match &a.name.prefix {
                                    Some(p) if !p.is_empty() => format!("{p}:{}", a.name.local),
                                    _ => a.name.local.to_string(),
                                };
                                let ans = if a.name.ns.is_empty() { None } else { Some(a.name.ns.to_string()) };
                                (ans, aqn, a.value.to_string())
                            })
                            .collect();
                        let children = children_of(self.src_dom, src);
                        let Some(created) = self.create_output_element(ns_opt, &qn) else { return };
                        for (ans, aqn, val) in attrs {
                            let _ = self.out_dom.set_attribute_ns(created, ans.as_deref(), &aqn, &val);
                        }
                        let _ = self.out_dom.append_child(parent, created);
                        for c in children {
                            self.copy_source_node(created, XPathNode::Node(c));
                        }
                    }
                    NodeKind::Text(t) | NodeKind::CData(t) => {
                        self.append_text(parent, t);
                    }
                    NodeKind::Comment(c) => {
                        if let Ok(n) = self.out_dom.create_comment(self.out_doc, c) {
                            let _ = self.out_dom.append_child(parent, n);
                        }
                    }
                    NodeKind::ProcessingInstruction(pi) => {
                        if let Ok(n) = self.out_dom.create_processing_instruction(self.out_doc, &pi.target, &pi.data) {
                            let _ = self.out_dom.append_child(parent, n);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn find_template(&self, node: XPathNode, mode: Option<&str>, vars: &HashMap<String, XPathValue>) -> Option<&TemplateRule> {
        let env = ExecEnv { dom: self.src_dom, current: node, vars, keys: &self.sheet.keys };
        let mut best: Option<&TemplateRule> = None;
        for tpl in &self.sheet.templates {
            if tpl.mode.as_deref() != mode {
                continue;
            }
            let Some(pat) = &tpl.pattern else { continue };
            if pat.expr.matches_pattern(self.src_dom, node, Some(&env)).unwrap_or(false) {
                let replace = match best {
                    None => true,
                    Some(prev) => tpl.priority > prev.priority || (tpl.priority == prev.priority && tpl.order > prev.order),
                };
                if replace {
                    best = Some(tpl);
                }
            }
        }
        best
    }

    fn sort_nodes(
        &self,
        mut nodes: Vec<XPathNode>,
        sorts: &[SortSpec],
        current: XPathNode,
        vars: &HashMap<String, XPathValue>,
    ) -> Vec<XPathNode> {
        if sorts.is_empty() || nodes.len() <= 1 {
            return nodes;
        }
        let size = nodes.len();
        let mut keyed: Vec<(XPathNode, Vec<(String, f64, bool, bool)>)> = nodes
            .drain(..)
            .enumerate()
            .map(|(idx, n)| {
                let keys = sorts
                    .iter()
                    .map(|s| {
                        let order = self.eval_avt(&s.descending, n, idx + 1, size, current, vars);
                        let dt = self.eval_avt(&s.numeric, n, idx + 1, size, current, vars);
                        let desc = order.trim() == "descending";
                        let num = dt.trim() == "number";
                        let val = self.eval(&s.select, n, idx + 1, size, current, vars);
                        let str_v = val.to_string(self.src_dom);
                        let num_v = if num { val.to_number(self.src_dom) } else { 0.0 };
                        (str_v, num_v, desc, num)
                    })
                    .collect();
                (n, keys)
            })
            .collect();
        keyed.sort_by(|a, b| {
            for ((sa, na, desc, is_num), (sb, nb, _, _)) in a.1.iter().zip(b.1.iter()) {
                let ord = if *is_num {
                    na.partial_cmp(nb).unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    sa.cmp(sb)
                };
                if ord != std::cmp::Ordering::Equal {
                    return if *desc { ord.reverse() } else { ord };
                }
            }
            std::cmp::Ordering::Equal
        });
        keyed.into_iter().map(|(n, _)| n).collect()
    }

    fn apply_node(
        &mut self,
        parent: NodeId,
        node: XPathNode,
        pos: usize,
        size: usize,
        mode: Option<&str>,
        with_params: Vec<(String, XPathValue)>,
        globals: &HashMap<String, XPathValue>,
    ) {
        if self.depth >= MAX_CALL_DEPTH {
            return;
        }
        self.depth += 1;
        if let Some(tpl) = self.find_template(node, mode, globals).cloned() {
            let mut scope = globals.clone();
            for p in &tpl.params {
                if let Some((_, val)) = with_params.iter().find(|(n, _)| *n == p.name) {
                    scope.insert(p.name.clone(), val.clone());
                } else {
                    let val = self.eval_var(p, node, pos, size, node, &scope);
                    scope.insert(p.name.clone(), val);
                }
            }
            self.exec_body(parent, &tpl.body, node, pos, size, node, &mut scope);
        } else {
            // Built-in XSLT 1.0 template rule.
            if let XPathNode::Node(id) = node {
                match self.src_dom.node(id).map(|n| &n.kind) {
                    Ok(NodeKind::Document(_) | NodeKind::Fragment(_) | NodeKind::Element(_)) => {
                        let children: Vec<XPathNode> = children_of(self.src_dom, id).into_iter().map(XPathNode::Node).collect();
                        let csize = children.len();
                        for (i, c) in children.into_iter().enumerate() {
                            self.apply_node(parent, c, i + 1, csize, mode, Vec::new(), globals);
                        }
                    }
                    Ok(NodeKind::Text(_) | NodeKind::CData(_)) => {
                        let s = self.src_dom.xpath_string_value(node);
                        self.append_text(parent, &s);
                    }
                    _ => {}
                }
            } else {
                let s = self.src_dom.xpath_string_value(node);
                self.append_text(parent, &s);
            }
        }
        self.depth -= 1;
    }

    fn eval_var(
        &mut self,
        decl: &VarDecl,
        node: XPathNode,
        pos: usize,
        size: usize,
        current: XPathNode,
        vars: &HashMap<String, XPathValue>,
    ) -> XPathValue {
        if let Some(sel) = &decl.select {
            return self.eval(sel, node, pos, size, current, vars);
        }
        let s = self.exec_to_string(&decl.body, node, pos, size, current, vars);
        XPathValue::String(s)
    }

    fn exec_to_string(
        &mut self,
        body: &[Instr],
        node: XPathNode,
        pos: usize,
        size: usize,
        current: XPathNode,
        vars: &HashMap<String, XPathValue>,
    ) -> String {
        let Ok(frag) = self.out_dom.create_fragment(self.out_doc) else {
            return String::new();
        };
        let mut local = vars.clone();
        self.exec_body(frag, body, node, pos, size, current, &mut local);
        self.out_dom.xpath_string_value(XPathNode::Node(frag))
    }

    fn eval_with_params(
        &mut self,
        params: &[WithParamSpec],
        node: XPathNode,
        pos: usize,
        size: usize,
        current: XPathNode,
        vars: &HashMap<String, XPathValue>,
    ) -> Vec<(String, XPathValue)> {
        params
            .iter()
            .map(|wp| {
                let val = if let Some(sel) = &wp.select {
                    self.eval(sel, node, pos, size, current, vars)
                } else {
                    XPathValue::String(self.exec_to_string(&wp.body, node, pos, size, current, vars))
                };
                (wp.name.clone(), val)
            })
            .collect()
    }

    fn exec_body(
        &mut self,
        parent: NodeId,
        body: &[Instr],
        node: XPathNode,
        pos: usize,
        size: usize,
        current: XPathNode,
        vars: &mut HashMap<String, XPathValue>,
    ) {
        for instr in body {
            match instr {
                Instr::Text(s) => self.append_text(parent, s),
                Instr::LiteralElement { qname, ns, attrs, body } => {
                    let ns_opt = if !ns.is_empty() {
                        Some(ns.as_str())
                    } else if self.default_html_ns {
                        Some(HTML_NS)
                    } else {
                        None
                    };
                    let Some(el) = self.create_output_element(ns_opt, qname) else { continue };
                    for a in attrs {
                        let val = self.eval_avt(&a.value, node, pos, size, current, vars);
                        let ans = if a.ns.is_empty() { None } else { Some(a.ns.as_str()) };
                        let _ = self.out_dom.set_attribute_ns(el, ans, &a.name, &val);
                    }
                    let _ = self.out_dom.append_child(parent, el);
                    let mut child_vars = vars.clone();
                    self.exec_body(el, body, node, pos, size, current, &mut child_vars);
                }
                Instr::Element { name, ns, body } => {
                    let qname = self.eval_avt(name, node, pos, size, current, vars);
                    let ns_str = ns.as_ref().map(|a| self.eval_avt(a, node, pos, size, current, vars));
                    let ns_opt = match ns_str.as_deref() {
                        Some("") | None if self.default_html_ns => Some(HTML_NS),
                        Some("") | None => None,
                        Some(u) => Some(u),
                    };
                    if let Some(el) = self.create_output_element(ns_opt, &qname) {
                        let _ = self.out_dom.append_child(parent, el);
                        let mut child_vars = vars.clone();
                        self.exec_body(el, body, node, pos, size, current, &mut child_vars);
                    }
                }
                Instr::Attribute { name, ns, body } => {
                    if matches!(self.out_dom.node(parent).map(|n| &n.kind), Ok(NodeKind::Element(_))) {
                        let qname = self.eval_avt(name, node, pos, size, current, vars);
                        let ns_str = ns.as_ref().map(|a| self.eval_avt(a, node, pos, size, current, vars));
                        let ns_opt = ns_str.as_deref().filter(|s| !s.is_empty());
                        let val = self.exec_to_string(body, node, pos, size, current, vars);
                        let _ = self.out_dom.set_attribute_ns(parent, ns_opt, &qname, &val);
                    }
                }
                Instr::Comment(body) => {
                    let s = self.exec_to_string(body, node, pos, size, current, vars);
                    if let Ok(n) = self.out_dom.create_comment(self.out_doc, &s) {
                        let _ = self.out_dom.append_child(parent, n);
                    }
                }
                Instr::ProcessingInstruction { name, body } => {
                    let target = self.eval_avt(name, node, pos, size, current, vars);
                    let data = self.exec_to_string(body, node, pos, size, current, vars);
                    if let Ok(n) = self.out_dom.create_processing_instruction(self.out_doc, &target, &data) {
                        let _ = self.out_dom.append_child(parent, n);
                    }
                }
                Instr::ValueOf(sel) => {
                    let s = self.eval(sel, node, pos, size, current, vars).to_string(self.src_dom);
                    self.append_text(parent, &s);
                }
                Instr::CopyOf(sel) => {
                    match self.eval(sel, node, pos, size, current, vars) {
                        XPathValue::NodeSet(nodes) => {
                            for n in nodes {
                                self.copy_source_node(parent, n);
                            }
                        }
                        other => {
                            let s = other.to_string(self.src_dom);
                            self.append_text(parent, &s);
                        }
                    }
                }
                Instr::Copy(body) => match node {
                    XPathNode::Attr { .. } => self.copy_source_node(parent, node),
                    XPathNode::Node(id) => match self.src_dom.node(id).map(|n| &n.kind) {
                        Ok(NodeKind::Document(_) | NodeKind::Fragment(_)) => {
                            let mut child_vars = vars.clone();
                            self.exec_body(parent, body, node, pos, size, current, &mut child_vars);
                        }
                        Ok(NodeKind::Element(el)) => {
                            let qn = match &el.name.prefix {
                                Some(p) if !p.is_empty() => format!("{p}:{}", el.name.local),
                                _ => el.name.local.to_string(),
                            };
                            let ns_opt = if el.name.ns.is_empty() { None } else { Some(&*el.name.ns) };
                            if let Some(el_id) = self.create_output_element(ns_opt, &qn) {
                                let _ = self.out_dom.append_child(parent, el_id);
                                let mut child_vars = vars.clone();
                                self.exec_body(el_id, body, node, pos, size, current, &mut child_vars);
                            }
                        }
                        _ => self.copy_source_node(parent, node),
                    },
                },
                Instr::If { test, body } => {
                    if self.eval(test, node, pos, size, current, vars).to_boolean() {
                        self.exec_body(parent, body, node, pos, size, current, vars);
                    }
                }
                Instr::Choose { whens, otherwise } => {
                    let mut matched = false;
                    for (test, body) in whens {
                        if self.eval(test, node, pos, size, current, vars).to_boolean() {
                            self.exec_body(parent, body, node, pos, size, current, vars);
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        self.exec_body(parent, otherwise, node, pos, size, current, vars);
                    }
                }
                Instr::ForEach { select, sorts, body } => {
                    if let XPathValue::NodeSet(nodes) = self.eval(select, node, pos, size, current, vars) {
                        let sorted = self.sort_nodes(nodes, sorts, current, vars);
                        let sz = sorted.len();
                        for (i, n) in sorted.into_iter().enumerate() {
                            let mut local = vars.clone();
                            self.exec_body(parent, body, n, i + 1, sz, n, &mut local);
                        }
                    }
                }
                Instr::ApplyTemplates { select, mode, sorts, params } => {
                    let nodes = if let Some(sel) = select {
                        match self.eval(sel, node, pos, size, current, vars) {
                            XPathValue::NodeSet(ns) => ns,
                            _ => Vec::new(),
                        }
                    } else if let XPathNode::Node(id) = node {
                        children_of(self.src_dom, id).into_iter().map(XPathNode::Node).collect()
                    } else {
                        Vec::new()
                    };
                    let sorted = self.sort_nodes(nodes, sorts, current, vars);
                    let wparams = self.eval_with_params(params, node, pos, size, current, vars);
                    let sz = sorted.len();
                    for (i, n) in sorted.into_iter().enumerate() {
                        self.apply_node(parent, n, i + 1, sz, mode.as_deref(), wparams.clone(), vars);
                    }
                }
                Instr::CallTemplate { name, params } => {
                    if self.depth < MAX_CALL_DEPTH {
                        if let Some(tpl) = self.sheet.templates.iter().find(|t| t.name.as_deref() == Some(name.as_str())).cloned() {
                            self.depth += 1;
                            let wparams = self.eval_with_params(params, node, pos, size, current, vars);
                            let mut scope = vars.clone();
                            for p in &tpl.params {
                                if let Some((_, val)) = wparams.iter().find(|(n, _)| *n == p.name) {
                                    scope.insert(p.name.clone(), val.clone());
                                } else {
                                    let val = self.eval_var(p, node, pos, size, current, &scope);
                                    scope.insert(p.name.clone(), val);
                                }
                            }
                            self.exec_body(parent, &tpl.body, node, pos, size, current, &mut scope);
                            self.depth -= 1;
                        }
                    }
                }
                Instr::Variable(decl) => {
                    let val = self.eval_var(decl, node, pos, size, current, vars);
                    vars.insert(decl.name.clone(), val);
                }
                Instr::Param(_) => {}
            }
        }
    }
}

fn snapshot_source_dom(src: &Dom, target: NodeId) -> (Dom, NodeId) {
    let mut dst = Dom::new();
    let root = src.root_node(target, false).unwrap_or(target);
    let kind = src
        .node(root)
        .ok()
        .and_then(|n| match &n.kind {
            NodeKind::Document(d) => Some(d.kind),
            _ => None,
        })
        .unwrap_or(DocumentKind::Xml);
    let dst_doc = dst.create_document(kind, "");
    let mut mapped_target = None;
    if matches!(src.node(root).map(|n| &n.kind), Ok(NodeKind::Document(_))) {
        if root == target {
            mapped_target = Some(dst_doc);
        }
        for c in children_of(src, root) {
            copy_into_snapshot(src, c, &mut dst, dst_doc, dst_doc, target, &mut mapped_target);
        }
    } else {
        copy_into_snapshot(src, root, &mut dst, dst_doc, dst_doc, target, &mut mapped_target);
    }
    (dst, mapped_target.unwrap_or(dst_doc))
}

fn copy_into_snapshot(
    src: &Dom,
    node: NodeId,
    dst: &mut Dom,
    dst_doc: NodeId,
    dst_parent: NodeId,
    target: NodeId,
    mapped_target: &mut Option<NodeId>,
) {
    let Ok(n) = src.node(node) else { return };
    let created = match &n.kind {
        NodeKind::Element(el) => {
            let qn = match &el.name.prefix {
                Some(p) if !p.is_empty() => format!("{p}:{}", el.name.local),
                _ => el.name.local.to_string(),
            };
            let ns_opt = if el.name.ns.is_empty() { None } else { Some(&*el.name.ns) };
            let Ok(id) = dst.create_element_ns(dst_doc, ns_opt, &qn) else { return };
            for a in &el.attrs {
                let aqn = match &a.name.prefix {
                    Some(p) if !p.is_empty() => format!("{p}:{}", a.name.local),
                    _ => a.name.local.to_string(),
                };
                let ans = if a.name.ns.is_empty() { None } else { Some(&*a.name.ns) };
                let _ = dst.set_attribute_ns(id, ans, &aqn, &a.value);
            }
            id
        }
        NodeKind::Text(t) | NodeKind::CData(t) => {
            let Ok(id) = dst.create_text(dst_doc, t) else { return };
            id
        }
        NodeKind::Comment(c) => {
            let Ok(id) = dst.create_comment(dst_doc, c) else { return };
            id
        }
        NodeKind::ProcessingInstruction(pi) => {
            let Ok(id) = dst.create_processing_instruction(dst_doc, &pi.target, &pi.data) else { return };
            id
        }
        _ => return,
    };
    let _ = dst.append_child(dst_parent, created);
    if node == target {
        *mapped_target = Some(created);
    }
    for c in children_of(src, node) {
        copy_into_snapshot(src, c, dst, dst_doc, created, target, mapped_target);
    }
}

fn params_to_xpath<'s>(
    s: &Scope<'s>,
    params: &HashMap<(String, String), pyro_js::Persistent>,
) -> HashMap<String, XPathValue> {
    let mut out = HashMap::new();
    for ((_ns, local), p) in params {
        let v: Value<'s> = p.get(s);
        let xv = if v.is_boolean() {
            XPathValue::Boolean(v.to_bool())
        } else if v.is_number() {
            XPathValue::Number(v.to_number().unwrap_or(f64::NAN))
        } else if let Ok(str_v) = v.to_string() {
            XPathValue::String(str_v)
        } else {
            XPathValue::String(String::new())
        };
        out.insert(local.clone(), xv);
    }
    out
}

pub(crate) fn transform_to_fragment<'s>(
    s: &Scope<'s>,
    sheet: &CompiledStylesheet,
    params: &HashMap<(String, String), pyro_js::Persistent>,
    src_page: &Rc<PageDom>,
    src_id: NodeId,
    out_page: &Rc<PageDom>,
    out_doc_id: NodeId,
) -> JsResult<NodeId> {
    let user_params = params_to_xpath(s, params);
    let default_html_ns = sheet.output_method == OutputMethod::Html
        || (sheet.output_method == OutputMethod::Auto
            && out_page.dom.borrow().document_data(out_doc_id).is_ok_and(|d| d.kind == DocumentKind::Html));

    if Rc::ptr_eq(&src_page.dom, &out_page.dom) {
        let (src_snap, snap_id) = snapshot_source_dom(&src_page.dom.borrow(), src_id);
        let mut out_dom = out_page.dom.borrow_mut();
        let out_frag = out_dom.create_fragment(out_doc_id).js()?;
        run_transform(sheet, &user_params, &src_snap, snap_id, &mut out_dom, out_doc_id, out_frag, default_html_ns, false);
        Ok(out_frag)
    } else {
        let src_dom = src_page.dom.borrow();
        let mut out_dom = out_page.dom.borrow_mut();
        let out_frag = out_dom.create_fragment(out_doc_id).js()?;
        run_transform(sheet, &user_params, &src_dom, src_id, &mut out_dom, out_doc_id, out_frag, default_html_ns, false);
        Ok(out_frag)
    }
}

pub(crate) fn transform_to_document<'s>(
    s: &Scope<'s>,
    sheet: &CompiledStylesheet,
    params: &HashMap<(String, String), pyro_js::Persistent>,
    src_page: &Rc<PageDom>,
    src_id: NodeId,
) -> JsResult<NodeId> {
    let user_params = params_to_xpath(s, params);
    let kind = match sheet.output_method {
        OutputMethod::Html => DocumentKind::Html,
        _ => DocumentKind::Xml,
    };
    let default_html_ns = kind == DocumentKind::Html;
    let (src_snap, snap_id) = snapshot_source_dom(&src_page.dom.borrow(), src_id);
    let mut out_dom = src_page.dom.borrow_mut();
    let out_doc = out_dom.create_document(kind, "");
    run_transform(sheet, &user_params, &src_snap, snap_id, &mut out_dom, out_doc, out_doc, default_html_ns, true);
    Ok(out_doc)
}

#[allow(clippy::too_many_arguments)]
fn run_transform(
    sheet: &CompiledStylesheet,
    user_params: &HashMap<String, XPathValue>,
    src_dom: &Dom,
    src_id: NodeId,
    out_dom: &mut Dom,
    out_doc: NodeId,
    out_parent: NodeId,
    default_html_ns: bool,
    disable_scripts: bool,
) {
    let start = XPathNode::Node(src_id);
    let mut proc = Processor {
        sheet,
        src_dom,
        out_dom,
        out_doc,
        default_html_ns,
        disable_scripts,
        depth: 0,
    };
    let mut globals = HashMap::new();
    for p in &sheet.params {
        if let Some(v) = user_params.get(&p.name) {
            globals.insert(p.name.clone(), v.clone());
        } else {
            let v = proc.eval_var(p, start, 1, 1, start, &globals);
            globals.insert(p.name.clone(), v);
        }
    }
    for v in &sheet.variables {
        let val = proc.eval_var(v, start, 1, 1, start, &globals);
        globals.insert(v.name.clone(), val);
    }
    proc.apply_node(out_parent, start, 1, 1, None, Vec::new(), &globals);
}
