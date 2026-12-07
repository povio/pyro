//! XPath 1.0 engine over the `Dom` store (backs `document.evaluate`,
//! `XPathEvaluator` and `XPathExpression` in pyro-webapi).
//!
//! Ported from upstream src/browser/xpath/{Tokenizer,Parser,Evaluator,
//! functions,result}.zig. Upstream follows a lenient JS polyfill; this port
//! keeps its HTML pragmatics but follows the XPath 1.0 spec and browser
//! (Blink/WebKit) behavior where they disagree:
//!
//! - Lexical/grammar errors, unknown axes, unknown functions and wrong
//!   argument counts are syntax errors (upstream skips or defers them).
//! - Name tests: in HTML documents an unprefixed name matches HTML elements
//!   ASCII case-insensitively and never matches non-HTML elements (so
//!   `//svg` is empty, `//*[local-name()='svg']` is not), as in browsers;
//!   upstream lowercases and matches any element. Prefixed names
//!   (`p:name`, `p:*`) match by namespace URI after the prefixes are
//!   resolved with [`XPathExpression::resolve_namespaces`].
//! - `namespace-uri()` and `lang()` are implemented (upstream stubs them);
//!   `name()`/`local-name()` follow the qualified/local name, so text nodes
//!   give `""`.
//! - Strings are measured in Unicode scalar values (`string-length`,
//!   `substring`), numbers parse with the strict XPath `Number` grammar.
//!
//! Attributes are not `Dom` nodes; the attribute axis yields
//! [`XPathNode::Attr`] (owner element + index into its attribute list),
//! ordered after the element and before its children. The namespace axis is
//! always empty. Variable references evaluate to the empty string (the DOM
//! API cannot bind variables; same as upstream).

mod eval;
mod parser;
mod tokenizer;

use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::dom::Dom;
use crate::node::NodeId;

pub use eval::{number_to_string, string_to_number};

/// Environment callback supplied during XSLT expression evaluation.
pub trait XsltEnv {
    fn current_node(&self) -> XPathNode;
    fn variable(&self, _name: &str) -> Option<XPathValue> {
        None
    }
    fn call_function(&self, _name: &str, _args: Vec<XPathValue>) -> Result<Option<XPathValue>, XPathError> {
        Ok(None)
    }
}

/// A node in the XPath data model.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum XPathNode {
    Node(NodeId),
    /// Attribute `index` of `element` (index into `ElementData::attrs`).
    Attr {
        element: NodeId,
        index: usize,
    },
}

/// Result of evaluating an expression. Node-sets are in document order
/// without duplicates.
#[derive(Clone, Debug, PartialEq)]
pub enum XPathValue {
    NodeSet(Vec<XPathNode>),
    Number(f64),
    String(String),
    Boolean(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XPathError {
    /// Invalid expression (DOMException `SyntaxError`).
    Syntax(String),
    /// Unresolvable namespace prefix (DOMException `NamespaceError`).
    Namespace(String),
    /// A value of the wrong type where a node-set is required (TypeError).
    Type(String),
    /// The context node is no longer alive.
    StaleNode,
}

impl std::fmt::Display for XPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XPathError::Syntax(m) | XPathError::Namespace(m) | XPathError::Type(m) => f.write_str(m),
            XPathError::StaleNode => f.write_str("The node is no longer available."),
        }
    }
}

impl std::error::Error for XPathError {}

/// A parsed (and optionally namespace-resolved) expression; reusable across
/// evaluations and documents.
#[derive(Clone, Debug)]
pub struct XPathExpression {
    expr: parser::Expr,
    source: String,
    /// Some prefixed name test has no namespace URI yet.
    unresolved: bool,
    /// Pre-compiled fast-path plan for common locator queries.
    fast: Option<eval::FastPlan>,
}

impl XPathExpression {
    pub fn parse(source: &str) -> Result<XPathExpression, XPathError> {
        let (expr, unresolved) = parser::parse_with_meta(source)?;
        let fast = if unresolved { None } else { eval::compile_fast_plan(&expr) };
        Ok(XPathExpression { expr, source: source.to_owned(), unresolved, fast })
    }

    /// Parses an XPath expression in XSLT mode (allows XSLT functions like
    /// `document()`, `function-available()`, `current()`, etc.).
    pub fn parse_xslt(source: &str) -> Result<XPathExpression, XPathError> {
        let mut e = XPathExpression {
            expr: parser::parse_xslt(source)?,
            source: source.to_owned(),
            unresolved: false,
            fast: None,
        };
        e.unresolved = !e.prefixes().is_empty();
        Ok(e)
    }

    /// Distinct namespace prefixes used by name tests, in source order.
    pub fn prefixes(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        parser::visit(&self.expr, &mut |e| {
            if let parser::Expr::Path(_, steps) = e {
                for s in steps.iter() {
                    if let parser::NodeTest::Name { prefix: Some(p), .. } = &s.test {
                        if !out.contains(p) {
                            out.push(p.clone());
                        }
                    }
                }
            }
        });
        out
    }

    /// Binds every prefix through `lookup`, called once per distinct prefix
    /// (`None` or an empty URI means unresolvable: a `Namespace` error).
    pub fn resolve_namespaces(&mut self, mut lookup: impl FnMut(&str) -> Option<String>) -> Result<(), XPathError> {
        let mut err = None;
        // Each distinct prefix is looked up once.
        let mut seen: Vec<(String, Option<String>)> = Vec::new();
        let source = &self.source;
        parser::visit_mut(&mut self.expr, &mut |e| {
            if let parser::Expr::Path(_, steps) = e {
                for s in steps.iter_mut() {
                    if let parser::NodeTest::Name { prefix: Some(p), ns, .. } = &mut s.test {
                        let uri = match seen.iter().find(|(k, _)| k == p) {
                            Some((_, v)) => v.clone(),
                            None => {
                                let v = lookup(p).filter(|u| !u.is_empty());
                                seen.push((p.clone(), v.clone()));
                                v
                            }
                        };
                        match uri {
                            Some(uri) => *ns = Some(uri),
                            None => {
                                err.get_or_insert_with(|| unresolved(source));
                            }
                        }
                    }
                }
            }
        });
        self.unresolved = err.is_some();
        err.map_or(Ok(()), Err)
    }

    /// Evaluates against `context` (XPath §1 context: position 1, size 1).
    pub fn evaluate(&self, dom: &Dom, context: XPathNode) -> Result<XPathValue, XPathError> {
        self.evaluate_limited(dom, context, None)
    }

    /// Evaluates against `context`, stopping early once `limit` nodes are collected
    /// when a node-set fast path applies.
    pub fn evaluate_limited(
        &self,
        dom: &Dom,
        context: XPathNode,
        limit: Option<usize>,
    ) -> Result<XPathValue, XPathError> {
        if self.unresolved {
            return Err(unresolved(&self.source));
        }
        eval::evaluate_limited(dom, &self.expr, self.fast.as_ref(), &self.source, context, limit)
    }

    /// Evaluates an XSLT expression with explicit context position, size, and environment.
    pub fn evaluate_xslt(
        &self,
        dom: &Dom,
        context: XPathNode,
        pos: usize,
        size: usize,
        env: &dyn XsltEnv,
    ) -> Result<XPathValue, XPathError> {
        if self.unresolved {
            return Err(unresolved(&self.source));
        }
        eval::evaluate_xslt(dom, &self.expr, &self.source, context, pos, size, env)
    }

    /// Checks whether `candidate` matches this compiled XSLT pattern.
    pub fn matches_pattern(&self, dom: &Dom, candidate: XPathNode, env: Option<&dyn XsltEnv>) -> Result<bool, XPathError> {
        if self.unresolved {
            return Err(unresolved(&self.source));
        }
        eval::matches_pattern(dom, &self.expr, &self.source, candidate, env)
    }

    pub fn source(&self) -> &str {
        &self.source
    }
}

/// 2-generation parse cache for XPath expressions.
#[derive(Default)]
pub struct XPathCache {
    map: FxHashMap<Box<str>, Arc<XPathExpression>>,
    prev_map: FxHashMap<Box<str>, Arc<XPathExpression>>,
}

const XPATH_CACHE_CAP: usize = 256;

impl XPathCache {
    pub fn get(&mut self, source: &str) -> Result<Arc<XPathExpression>, XPathError> {
        if let Some(e) = self.map.get(source) {
            return Ok(e.clone());
        }
        if let Some((k, e)) = self.prev_map.remove_entry(source) {
            if self.map.len() >= XPATH_CACHE_CAP {
                self.prev_map = std::mem::take(&mut self.map);
            }
            self.map.insert(k, e.clone());
            return Ok(e);
        }
        let parsed = Arc::new(XPathExpression::parse(source)?);
        if self.map.len() >= XPATH_CACHE_CAP {
            self.prev_map = std::mem::take(&mut self.map);
        }
        self.map.insert(source.into(), parsed.clone());
        Ok(parsed)
    }
}

fn unresolved(source: &str) -> XPathError {
    XPathError::Namespace(format!("The string '{source}' contains unresolvable namespaces."))
}

/// Parses and evaluates `source` without a namespace resolver.
pub fn evaluate(dom: &Dom, source: &str, context: XPathNode) -> Result<XPathValue, XPathError> {
    let (expr, unresolved_ns) = parser::parse_with_meta(source)?;
    if unresolved_ns {
        return Err(unresolved(source));
    }
    let fast = eval::compile_fast_plan(&expr);
    eval::evaluate_limited(dom, &expr, fast.as_ref(), source, context, None)
}

impl XPathValue {
    pub fn to_boolean(&self) -> bool {
        match self {
            XPathValue::NodeSet(v) => !v.is_empty(),
            XPathValue::Number(n) => *n != 0.0 && !n.is_nan(),
            XPathValue::String(s) => !s.is_empty(),
            XPathValue::Boolean(b) => *b,
        }
    }

    /// XPath `string()` conversion (node-set: string-value of the first node).
    pub fn to_string(&self, dom: &Dom) -> String {
        match self {
            XPathValue::NodeSet(v) => v.first().map(|&n| dom.xpath_string_value(n)).unwrap_or_default(),
            XPathValue::Number(n) => number_to_string(*n),
            XPathValue::String(s) => s.clone(),
            XPathValue::Boolean(b) => b.to_string(),
        }
    }

    /// XPath `number()` conversion.
    pub fn to_number(&self, dom: &Dom) -> f64 {
        match self {
            XPathValue::Number(n) => *n,
            XPathValue::Boolean(b) => f64::from(u8::from(*b)),
            _ => string_to_number(&self.to_string(dom)),
        }
    }
}

impl Dom {
    /// XPath string-value of a node (XPath §5): concatenated descendant text
    /// for elements/documents/fragments, the value for attributes, the data
    /// for character data. Stale nodes give the empty string.
    pub fn xpath_string_value(&self, node: XPathNode) -> String {
        match eval::to_internal(self, node) {
            Ok(n) => eval::string_value(self, n).into_owned(),
            Err(_) => String::new(),
        }
    }
}
