//! XPath 1.0 evaluator and core function library, ported from upstream
//! src/browser/xpath/Evaluator.zig, functions.zig and result.zig.
//!
//! Step results are produced per context node in axis order so positional
//! predicates on reverse axes count by proximity, then turned into document
//! order. Merging the results of several context nodes sorts and dedups
//! them; large sets use pre-order indexes built once per tree and
//! evaluation, so deep trees never pay per-comparison ancestor walks.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;

use markup5ever::{local_name, ns, LocalName};
use rustc_hash::{FxHashMap, FxHashSet};

use super::parser::{ArithOp, Axis, CmpOp, Expr, Func, NodeTest, PathStart, Step};
use super::tokenizer::is_xml_space;
use super::{XPathError, XPathNode, XPathValue, XsltEnv};
use crate::dom::Dom;
use crate::node::{Atom, DocumentKind, ElementData, NodeKind, NIL};
use crate::select_query::{next_in_walk, subtree_bits};

/// Internal node reference: slot index, or (owner element slot, attribute
/// index).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum XN {
    N(u32),
    A(u32, u32),
}

impl XN {
    fn owner(self) -> u32 {
        match self {
            XN::N(i) | XN::A(i, _) => i,
        }
    }
}

enum Val {
    Nodes(Vec<XN>),
    Num(f64),
    Str(String),
    Bool(bool),
}

#[derive(Copy, Clone)]
struct Ctx {
    node: XN,
    pos: usize,
    size: usize,
}

/// Sets larger than this are sorted with pre-order indexes.
const PAIRWISE_SORT_MAX: usize = 32;

struct Eval<'d> {
    dom: &'d Dom,
    source: &'d str,
    xslt: Option<&'d dyn XsltEnv>,
    /// Cached owner_doc of the context node and whether it is an HTML document.
    ctx_doc: u32,
    ctx_is_html: bool,
    /// slot -> (tree root, pre-order index), filled per tree on demand.
    order: RefCell<FxHashMap<u32, (u32, u32)>>,
    indexed_roots: RefCell<FxHashSet<u32>>,
}

pub(crate) fn to_internal(dom: &Dom, n: XPathNode) -> Result<XN, XPathError> {
    match n {
        XPathNode::Node(id) => dom.check(id).map(XN::N).map_err(|_| XPathError::StaleNode),
        XPathNode::Attr { element, index } => {
            let i = dom.check(element).map_err(|_| XPathError::StaleNode)?;
            let count = dom.n(i).element().map_or(0, |e| e.attrs.len());
            if index >= count {
                return Err(XPathError::StaleNode);
            }
            Ok(XN::A(i, index as u32))
        }
    }
}

fn to_public(dom: &Dom, n: XN) -> XPathNode {
    match n {
        XN::N(i) => XPathNode::Node(dom.id_of(i)),
        XN::A(e, k) => XPathNode::Attr { element: dom.id_of(e), index: k as usize },
    }
}

fn ctx_doc_info(dom: &Dom, node: XN) -> (u32, bool) {
    let ctx_doc = dom.n(node.owner()).owner_doc;
    let ctx_is_html = ctx_doc != NIL
        && matches!(&dom.n(ctx_doc).kind, NodeKind::Document(d) if d.kind == DocumentKind::Html);
    (ctx_doc, ctx_is_html)
}

fn val_to_public(dom: &Dom, v: Val) -> XPathValue {
    match v {
        Val::Nodes(v) => XPathValue::NodeSet(v.into_iter().map(|n| to_public(dom, n)).collect()),
        Val::Num(n) => XPathValue::Number(n),
        Val::Str(s) => XPathValue::String(s),
        Val::Bool(b) => XPathValue::Boolean(b),
    }
}

pub(crate) fn evaluate_limited(
    dom: &Dom,
    expr: &Expr,
    fast: Option<&FastPlan>,
    source: &str,
    context: XPathNode,
    limit: Option<usize>,
) -> Result<XPathValue, XPathError> {
    let node = to_internal(dom, context)?;
    if let (XN::N(ctx_slot), Some(plan)) = (node, fast) {
        return Ok(XPathValue::NodeSet(run_fast_plan(dom, plan, ctx_slot, limit)));
    }
    let (ctx_doc, ctx_is_html) = ctx_doc_info(dom, node);
    let ev = Eval {
        dom,
        source,
        xslt: None,
        ctx_doc,
        ctx_is_html,
        order: Default::default(),
        indexed_roots: Default::default(),
    };
    Ok(val_to_public(dom, ev.eval(expr, Ctx { node, pos: 1, size: 1 })?))
}

fn val_from_public(dom: &Dom, v: XPathValue) -> Result<Val, XPathError> {
    Ok(match v {
        XPathValue::NodeSet(v) => Val::Nodes(v.into_iter().filter_map(|n| to_internal(dom, n).ok()).collect()),
        XPathValue::Number(n) => Val::Num(n),
        XPathValue::String(s) => Val::Str(s),
        XPathValue::Boolean(b) => Val::Bool(b),
    })
}

#[allow(dead_code)]
pub(crate) fn evaluate(dom: &Dom, expr: &Expr, source: &str, context: XPathNode) -> Result<XPathValue, XPathError> {
    evaluate_limited(dom, expr, None, source, context, None)
}

pub(crate) fn evaluate_xslt(
    dom: &Dom,
    expr: &Expr,
    source: &str,
    context: XPathNode,
    pos: usize,
    size: usize,
    env: &dyn XsltEnv,
) -> Result<XPathValue, XPathError> {
    let node = to_internal(dom, context)?;
    let (ctx_doc, ctx_is_html) = ctx_doc_info(dom, node);
    let ev = Eval {
        dom,
        source,
        xslt: Some(env),
        ctx_doc,
        ctx_is_html,
        order: Default::default(),
        indexed_roots: Default::default(),
    };
    Ok(val_to_public(dom, ev.eval(expr, Ctx { node, pos, size })?))
}

pub(crate) fn matches_pattern(
    dom: &Dom,
    expr: &Expr,
    source: &str,
    candidate: XPathNode,
    env: Option<&dyn XsltEnv>,
) -> Result<bool, XPathError> {
    let node = to_internal(dom, candidate)?;
    let (ctx_doc, ctx_is_html) = ctx_doc_info(dom, node);
    let ev = Eval {
        dom,
        source,
        xslt: env,
        ctx_doc,
        ctx_is_html,
        order: Default::default(),
        indexed_roots: Default::default(),
    };
    ev.matches_pattern_expr(expr, node)
}
// ============================================================================
// Pre-compiled FastPlan for common XPath 1.0 locator patterns
// ============================================================================

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FastStart {
    Root,
    Context,
}

#[derive(Clone, Debug)]
pub(crate) struct TagMatcher {
    local_lower: LocalName,
    local_exact: LocalName,
    sum_name: u32,
    html_subtree_bit: u64,
}

impl TagMatcher {
    fn new(name: &str) -> Self {
        let local_exact = LocalName::from(name);
        let local_lower = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            LocalName::from(name.to_ascii_lowercase())
        } else {
            local_exact.clone()
        };
        let sum_name = crate::dom::name_hash(&local_lower);
        let html_subtree_bit = html_tag_subtree_bit(&local_lower);
        Self { local_lower, local_exact, sum_name, html_subtree_bit }
    }

    #[inline(always)]
    fn matches(&self, el: &ElementData, html_doc: bool) -> bool {
        if html_doc {
            el.is_html()
                && (el.name.local == self.local_lower
                    || el.name.local.as_bytes().eq_ignore_ascii_case(self.local_lower.as_bytes()))
        } else {
            el.name.ns.is_empty() && el.name.local == self.local_exact
        }
    }

    #[inline(always)]
    fn subtree_bit(&self, html_doc: bool) -> u64 {
        if html_doc {
            self.html_subtree_bit
        } else {
            0
        }
    }
}

fn html_tag_subtree_bit(local_lower: &LocalName) -> u64 {
    match *local_lower {
        local_name!("button") => subtree_bits::HAS_BUTTON,
        local_name!("input") => subtree_bits::HAS_INPUT,
        local_name!("a")
        | local_name!("area")
        | local_name!("summary")
        | local_name!("details")
        | local_name!("option") => subtree_bits::HAS_INTERACTIVE,
        local_name!("select") | local_name!("textarea") => {
            subtree_bits::HAS_INTERACTIVE | subtree_bits::HAS_FORM_CONTROL
        }
        local_name!("fieldset")
        | local_name!("output")
        | local_name!("meter")
        | local_name!("progress") => subtree_bits::HAS_FORM_CONTROL,
        local_name!("label") => subtree_bits::HAS_LABEL,
        local_name!("h1")
        | local_name!("h2")
        | local_name!("h3")
        | local_name!("h4")
        | local_name!("h5")
        | local_name!("h6") => subtree_bits::HAS_HEADING,
        local_name!("img") => subtree_bits::HAS_IMG,
        local_name!("table")
        | local_name!("tr")
        | local_name!("td")
        | local_name!("th")
        | local_name!("thead")
        | local_name!("tbody")
        | local_name!("tfoot")
        | local_name!("caption") => subtree_bits::HAS_TABLE,
        local_name!("ul") | local_name!("ol") | local_name!("menu") | local_name!("li") => subtree_bits::HAS_LIST,
        _ => 0,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AttrMatcher {
    local_lower: LocalName,
    local_exact: LocalName,
    attr_bit: u32,
    /// `subtree_bits::*` guaranteed when the attribute is present (only when `local_exact == local_lower`).
    subtree_bit: u64,
    is_id: bool,
    is_testid: bool,
}

impl AttrMatcher {
    fn new(name: &str) -> Self {
        let local_exact = LocalName::from(name);
        let is_all_lower = !name.bytes().any(|b| b.is_ascii_uppercase());
        let local_lower = if is_all_lower {
            local_exact.clone()
        } else {
            LocalName::from(name.to_ascii_lowercase())
        };
        let attr_bit = crate::dom::attr_bit(&local_lower);
        let is_id = local_lower == local_name!("id");
        let is_testid = &*local_lower == "data-testid";
        // Only set subtree_bit when the XPath attribute name is already lowercase
        // (foreign/XML elements match case-sensitively, while compute_node_mask only
        // sets bits on lowercase attribute local names).
        let subtree_bit = if is_all_lower {
            match &*local_lower {
                "role" => subtree_bits::HAS_ROLE_ATTR,
                "data-testid" => subtree_bits::HAS_TESTID,
                "href" => subtree_bits::HAS_HREF,
                "placeholder" => subtree_bits::HAS_PLACEHOLDER,
                "alt" => subtree_bits::HAS_ALT,
                "title" => subtree_bits::HAS_TITLE,
                "tabindex" | "contenteditable" => subtree_bits::HAS_INTERACTIVE,
                "aria-label" | "aria-labelledby" => subtree_bits::HAS_LABEL | subtree_bits::HAS_ARIA_ATTR,
                s if s.starts_with("aria-") => subtree_bits::HAS_ARIA_ATTR,
                _ => 0,
            }
        } else {
            0
        };
        Self { local_lower, local_exact, attr_bit, subtree_bit, is_id, is_testid }
    }

    #[inline(always)]
    fn matches_name(&self, el: &ElementData, html_doc: bool, attr_local: &LocalName) -> bool {
        if html_doc && el.is_html() {
            *attr_local == self.local_lower
                || attr_local.as_bytes().eq_ignore_ascii_case(self.local_lower.as_bytes())
        } else {
            *attr_local == self.local_exact
        }
    }

    #[inline(always)]
    fn find_value<'a>(&self, el: &'a ElementData, html_doc: bool) -> Option<&'a str> {
        el.attrs
            .iter()
            .find(|a| a.name.ns.is_empty() && self.matches_name(el, html_doc, &a.name.local))
            .map(|a| &*a.value)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum FastPred {
    AttrExists(AttrMatcher),
    AttrEq {
        attr: AttrMatcher,
        val: String,
        id_atom: Option<Atom>,
    },
    AttrNeq {
        attr: AttrMatcher,
        val: String,
    },
    AttrContains {
        attr: AttrMatcher,
        val: String,
    },
    AttrStartsWith {
        attr: AttrMatcher,
        val: String,
    },
    TextEq(String),
    TextContains(String),
    TextStartsWith(String),
    NormalizeSpaceEq(String),
    NormalizeSpaceContains(String),
    ChildTextEq {
        child: TagMatcher,
        val: String,
    },
    ChildExists(TagMatcher),
    Not(Box<FastPred>),
    And(Vec<FastPred>),
    Or(Vec<FastPred>),
}

impl FastPred {
    fn required_attr_mask(&self) -> u32 {
        match self {
            FastPred::AttrExists(a) | FastPred::AttrEq { attr: a, .. } | FastPred::AttrNeq { attr: a, .. } => {
                a.attr_bit
            }
            FastPred::AttrContains { attr: a, val } | FastPred::AttrStartsWith { attr: a, val } => {
                if val.is_empty() { 0 } else { a.attr_bit }
            }
            FastPred::And(ps) => ps.iter().fold(0u32, |acc, p| acc | p.required_attr_mask()),
            FastPred::Or(ps) => {
                ps.iter().map(FastPred::required_attr_mask).reduce(|a, b| a & b).unwrap_or(0)
            }
            _ => 0,
        }
    }

    fn required_subtree_mask(&self, html_doc: bool) -> u64 {
        match self {
            FastPred::AttrExists(a) | FastPred::AttrNeq { attr: a, .. } => a.subtree_bit,
            FastPred::AttrEq { attr: a, val, .. } => {
                if a.is_id && !val.is_empty() && (html_doc || a.local_exact == local_name!("id")) {
                    subtree_bits::HAS_ID
                } else {
                    a.subtree_bit
                }
            }
            FastPred::AttrContains { attr: a, val } | FastPred::AttrStartsWith { attr: a, val } => {
                if val.is_empty() { 0 } else { a.subtree_bit }
            }
            FastPred::TextEq(v)
            | FastPred::TextContains(v)
            | FastPred::TextStartsWith(v)
            | FastPred::NormalizeSpaceEq(v)
            | FastPred::NormalizeSpaceContains(v) => {
                if v.is_empty() { 0 } else { subtree_bits::HAS_TEXT }
            }
            FastPred::ChildTextEq { child, val } => {
                child.subtree_bit(html_doc) | if val.is_empty() { 0 } else { subtree_bits::HAS_TEXT }
            }
            FastPred::ChildExists(child) => child.subtree_bit(html_doc),
            FastPred::And(ps) => ps.iter().fold(0u64, |acc, p| acc | p.required_subtree_mask(html_doc)),
            FastPred::Or(ps) => {
                ps.iter().map(|p| p.required_subtree_mask(html_doc)).reduce(|a, b| a & b).unwrap_or(0)
            }
            FastPred::Not(_) => 0,
        }
    }

    /// Finds an exact `@id='nonempty'` equality guaranteed by this predicate.
    fn guaranteed_id(&self, html_doc: bool) -> Option<&Atom> {
        match self {
            FastPred::AttrEq { attr, val, id_atom: Some(atom) }
                if !val.is_empty() && (html_doc || attr.local_exact == local_name!("id")) =>
            {
                Some(atom)
            }
            FastPred::And(ps) => ps.iter().find_map(|p| p.guaranteed_id(html_doc)),
            _ => None,
        }
    }

    /// Finds an exact `@data-testid='...'` equality guaranteed by this predicate.
    fn guaranteed_testid(&self, html_doc: bool) -> Option<&str> {
        match self {
            FastPred::AttrEq { attr, val, .. }
                if attr.is_testid && (html_doc || &*attr.local_exact == "data-testid") =>
            {
                Some(val.as_str())
            }
            FastPred::And(ps) => ps.iter().find_map(|p| p.guaranteed_testid(html_doc)),
            _ => None,
        }
    }

    #[inline]
    fn matches(
        &self,
        dom: &Dom,
        walk: &[crate::dom::Walk],
        slot: u32,
        w: crate::dom::Walk,
        el: &ElementData,
        html_doc: bool,
        scratch: &mut String,
    ) -> bool {
        match self {
            FastPred::AttrExists(attr) => attr.find_value(el, html_doc).is_some(),
            FastPred::AttrEq { attr, val, .. } => attr.find_value(el, html_doc) == Some(val.as_str()),
            FastPred::AttrNeq { attr, val } => attr.find_value(el, html_doc).is_some_and(|v| v != val.as_str()),
            FastPred::AttrContains { attr, val } => {
                if val.is_empty() {
                    true
                } else {
                    attr.find_value(el, html_doc).is_some_and(|v| v.contains(val.as_str()))
                }
            }
            FastPred::AttrStartsWith { attr, val } => {
                if val.is_empty() {
                    true
                } else {
                    attr.find_value(el, html_doc).is_some_and(|v| v.starts_with(val.as_str()))
                }
            }
            FastPred::TextEq(val) => element_text_eq(dom, walk, slot, val),
            FastPred::TextStartsWith(prefix) => element_text_starts_with(dom, walk, slot, prefix),
            FastPred::TextContains(needle) => element_text_contains(dom, walk, slot, needle, scratch),
            FastPred::NormalizeSpaceEq(target) => element_normalize_space_eq(dom, walk, slot, target, scratch),
            FastPred::NormalizeSpaceContains(needle) => {
                element_normalize_space_contains(dom, walk, slot, needle, scratch)
            }
            FastPred::ChildTextEq { child, val } => {
                match_child_text_eq(dom, walk, w.first_child, child, val, html_doc)
            }
            FastPred::ChildExists(child) => {
                let mut c = w.first_child;
                while c != NIL {
                    let cw = walk[c as usize];
                    if (cw.sum & crate::dom::SUM_NAME) == child.sum_name {
                        if let Some(cel) = dom.n(c).element() {
                            if child.matches(cel, html_doc) {
                                return true;
                            }
                        }
                    }
                    c = cw.next;
                }
                false
            }
            FastPred::Not(inner) => !inner.matches(dom, walk, slot, w, el, html_doc, scratch),
            FastPred::And(ps) => ps.iter().all(|p| p.matches(dom, walk, slot, w, el, html_doc, scratch)),
            FastPred::Or(ps) => ps.iter().any(|p| p.matches(dom, walk, slot, w, el, html_doc, scratch)),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DescStep {
    start: FastStart,
    tag: Option<TagMatcher>,
    pred: Option<FastPred>,
    sum_name: u32,
    attr_mask: u32,
    req_mask_html: u64,
    req_mask_xml: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ChainStep {
    is_child: bool,
    tag: Option<TagMatcher>,
    pred: Option<FastPred>,
    sum_name: u32,
    attr_mask: u32,
    req_mask_html: u64,
    req_mask_xml: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct AncestorPlan {
    include_self: bool,
    tag: Option<TagMatcher>,
    pred: Option<FastPred>,
    sum_name: u32,
    attr_mask: u32,
    /// Optional 1-based proximity position (`[1]` = nearest matching ancestor).
    pos: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct PerParentPosPlan {
    start: FastStart,
    tag: Option<TagMatcher>,
    pred: Option<FastPred>,
    sum_name: u32,
    attr_mask: u32,
    req_mask_html: u64,
    req_mask_xml: u64,
    /// 1-based child position per parent (`//tag[1]` -> 1).
    pos: usize,
}

#[derive(Clone, Debug)]
pub(crate) enum FastPlan {
    Descendant(DescStep),
    Chain {
        start: FastStart,
        steps: Vec<ChainStep>,
    },
    FilterPos {
        inner: Box<FastPlan>,
        pos: usize,
    },
    Union {
        start: FastStart,
        branches: Vec<DescStep>,
    },
    /// `//tag[1]`, `//tag[pred][1]`, `.//tag[1]` (unfused `descendant-or-self::node()/child::T[preds...][N]`).
    PerParentPos(PerParentPosPlan),
    /// `ancestor::tag[pred][1]` or `ancestor-or-self::tag[pred]`.
    Ancestor(AncestorPlan),
}

const MAX_FAST_UNION_BRANCHES: usize = 16;

pub(crate) fn compile_fast_plan(expr: &Expr) -> Option<FastPlan> {
    match expr {
        Expr::Path(start, steps) => compile_path_plan(start, steps),
        Expr::Filter(primary, preds) => {
            let [pred] = preds.as_slice() else { return None };
            let pos = match_exact_pos_pred(pred)?;
            let inner = compile_fast_plan(primary)?;
            Some(FastPlan::FilterPos { inner: Box::new(inner), pos })
        }
        Expr::Union(terms) if terms.len() <= MAX_FAST_UNION_BRANCHES => {
            let mut branches = Vec::with_capacity(terms.len());
            let mut common_start = None;
            for t in terms {
                let Expr::Path(start, steps) = t else { return None };
                let steps = strip_leading_self(start, steps);
                let [step] = steps else { return None };
                let desc = compile_desc_step(start, step)?;
                match common_start {
                    None => common_start = Some(desc.start),
                    Some(s) if s != desc.start => return None,
                    _ => {}
                }
                branches.push(desc);
            }
            Some(FastPlan::Union { start: common_start?, branches })
        }
        _ => None,
    }
}

fn match_exact_pos_pred(pred: &Expr) -> Option<usize> {
    match pred {
        Expr::Number(n) => {
            let k = *n as usize;
            if *n == k as f64 && k >= 1 { Some(k) } else { None }
        }
        Expr::Cmp(lhs, rest) => {
            let [(CmpOp::Eq, rhs)] = rest.as_slice() else { return None };
            match (&**lhs, rhs) {
                (Expr::Call(Func::Position, _), Expr::Number(n))
                | (Expr::Number(n), Expr::Call(Func::Position, _)) => {
                    let k = *n as usize;
                    if *n == k as f64 && k >= 1 { Some(k) } else { None }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn strip_leading_self<'a>(start: &PathStart, mut steps: &'a [Step]) -> &'a [Step] {
    if matches!(start, PathStart::Context) {
        while let Some(first) = steps.first() {
            if first.axis == Axis::SelfOnly && matches!(first.test, NodeTest::Node) && first.preds.is_empty() {
                steps = &steps[1..];
            } else {
                break;
            }
        }
    }
    steps
}

fn compile_path_plan(start: &PathStart, steps: &[Step]) -> Option<FastPlan> {
    let fast_start = match start {
        PathStart::Root => FastStart::Root,
        PathStart::Context => FastStart::Context,
        PathStart::Expr(_) => return None,
    };
    let steps = strip_leading_self(start, steps);
    if steps.len() == 1 {
        let s = &steps[0];
        if s.axis == Axis::Descendant {
            return compile_desc_step(start, s).map(FastPlan::Descendant);
        }
        if matches!(s.axis, Axis::Ancestor | Axis::AncestorOrSelf) && fast_start == FastStart::Context {
            return compile_ancestor_plan(s).map(FastPlan::Ancestor);
        }
        return None;
    }
    // Unfused `descendant-or-self::node()/child::T[preds...][N]` (`//tag[1]`, `//tag[pred][1]`).
    if steps.len() == 2
        && steps[0].axis == Axis::DescendantOrSelf
        && matches!(steps[0].test, NodeTest::Node)
        && steps[0].preds.is_empty()
        && steps[1].axis == Axis::Child
    {
        if let Some(plan) = compile_per_parent_pos(fast_start, &steps[1]) {
            return Some(FastPlan::PerParentPos(plan));
        }
    }
    if steps.len() < 2 || steps[0].axis != Axis::Descendant {
        return None;
    }
    let mut chain = Vec::with_capacity(steps.len());
    for s in steps {
        let is_child = match s.axis {
            Axis::Child => true,
            Axis::Descendant => false,
            _ => return None,
        };
        let tag = match &s.test {
            NodeTest::Name { prefix: None, local, .. } => local.as_deref().map(TagMatcher::new),
            _ => return None,
        };
        let pred = compile_preds(&s.preds)?;
        let sum_name = tag.as_ref().map_or(0, |t| t.sum_name);
        let attr_mask = pred.as_ref().map_or(0, FastPred::required_attr_mask);
        let req_mask_html = tag.as_ref().map_or(0, |t| t.subtree_bit(true))
            | pred.as_ref().map_or(0, |p| p.required_subtree_mask(true));
        let req_mask_xml = pred.as_ref().map_or(0, |p| p.required_subtree_mask(false));
        chain.push(ChainStep { is_child, tag, pred, sum_name, attr_mask, req_mask_html, req_mask_xml });
    }
    Some(FastPlan::Chain { start: fast_start, steps: chain })
}

fn compile_ancestor_plan(step: &Step) -> Option<AncestorPlan> {
    let include_self = step.axis == Axis::AncestorOrSelf;
    let tag = match &step.test {
        NodeTest::Name { prefix: None, local, .. } => local.as_deref().map(TagMatcher::new),
        _ => return None,
    };
    let (pred_slice, pos) = match step.preds.split_last() {
        Some((last, rest)) => match match_exact_pos_pred(last) {
            Some(p) => (rest, Some(p)),
            None => (step.preds.as_slice(), None),
        },
        None => (&[][..], None),
    };
    let pred = compile_preds(pred_slice)?;
    let sum_name = tag.as_ref().map_or(0, |t| t.sum_name);
    let attr_mask = pred.as_ref().map_or(0, FastPred::required_attr_mask);
    Some(AncestorPlan { include_self, tag, pred, sum_name, attr_mask, pos })
}

fn compile_per_parent_pos(start: FastStart, step: &Step) -> Option<PerParentPosPlan> {
    let (last, rest) = step.preds.split_last()?;
    let pos = match_exact_pos_pred(last)?;
    let tag = match &step.test {
        NodeTest::Name { prefix: None, local, .. } => local.as_deref().map(TagMatcher::new),
        _ => return None,
    };
    let pred = compile_preds(rest)?;
    let sum_name = tag.as_ref().map_or(0, |t| t.sum_name);
    let attr_mask = pred.as_ref().map_or(0, FastPred::required_attr_mask);
    let req_mask_html = tag.as_ref().map_or(0, |t| t.subtree_bit(true))
        | pred.as_ref().map_or(0, |p| p.required_subtree_mask(true));
    let req_mask_xml = pred.as_ref().map_or(0, |p| p.required_subtree_mask(false));
    Some(PerParentPosPlan { start, tag, pred, sum_name, attr_mask, req_mask_html, req_mask_xml, pos })
}

fn compile_desc_step(start: &PathStart, step: &Step) -> Option<DescStep> {
    let fast_start = match start {
        PathStart::Root => FastStart::Root,
        PathStart::Context => FastStart::Context,
        PathStart::Expr(_) => return None,
    };
    if step.axis != Axis::Descendant {
        return None;
    }
    let tag = match &step.test {
        NodeTest::Name { prefix: None, local, .. } => local.as_deref().map(TagMatcher::new),
        _ => return None,
    };
    let pred = compile_preds(&step.preds)?;
    let sum_name = tag.as_ref().map_or(0, |t| t.sum_name);
    let attr_mask = pred.as_ref().map_or(0, FastPred::required_attr_mask);
    let req_mask_html = tag.as_ref().map_or(0, |t| t.subtree_bit(true))
        | pred.as_ref().map_or(0, |p| p.required_subtree_mask(true));
    let req_mask_xml = pred.as_ref().map_or(0, |p| p.required_subtree_mask(false));
    Some(DescStep { start: fast_start, tag, pred, sum_name, attr_mask, req_mask_html, req_mask_xml })
}

fn compile_preds(preds: &[Expr]) -> Option<Option<FastPred>> {
    match preds {
        [] => Some(None),
        [p] => compile_fast_pred(p).map(Some),
        many => {
            let mut out = Vec::with_capacity(many.len());
            for p in many {
                out.push(compile_fast_pred(p)?);
            }
            Some(Some(FastPred::And(out)))
        }
    }
}

fn is_self_text_expr(e: &Expr) -> bool {
    match e {
        Expr::Path(PathStart::Context, steps) => match steps.as_slice() {
            [] => true,
            [step] => step.preds.is_empty() && step.axis == Axis::SelfOnly && matches!(step.test, NodeTest::Node),
            _ => false,
        },
        Expr::Call(Func::String, args) => args.is_empty() || (args.len() == 1 && is_self_text_expr(&args[0])),
        _ => false,
    }
}

fn is_normalize_space_self(e: &Expr) -> bool {
    match e {
        Expr::Call(Func::NormalizeSpace, args) => args.is_empty() || (args.len() == 1 && is_self_text_expr(&args[0])),
        _ => false,
    }
}

fn extract_attr_step(e: &Expr) -> Option<&str> {
    let Expr::Path(start @ PathStart::Context, steps) = e else { return None };
    let [step] = strip_leading_self(start, steps) else { return None };
    if !step.preds.is_empty() || step.axis != Axis::Attribute {
        return None;
    }
    let NodeTest::Name { prefix: None, local: Some(name), .. } = &step.test else {
        return None;
    };
    Some(name.as_str())
}

fn extract_child_step(e: &Expr) -> Option<&str> {
    let Expr::Path(start @ PathStart::Context, steps) = e else { return None };
    let [step] = strip_leading_self(start, steps) else { return None };
    if !step.preds.is_empty() || step.axis != Axis::Child {
        return None;
    }
    let NodeTest::Name { prefix: None, local: Some(name), .. } = &step.test else {
        return None;
    };
    Some(name.as_str())
}

fn compile_fast_pred(pred: &Expr) -> Option<FastPred> {
    match pred {
        Expr::And(terms) => {
            let mut out = Vec::with_capacity(terms.len());
            for t in terms {
                out.push(compile_fast_pred(t)?);
            }
            Some(FastPred::And(out))
        }
        Expr::Or(terms) => {
            let mut out = Vec::with_capacity(terms.len());
            for t in terms {
                out.push(compile_fast_pred(t)?);
            }
            Some(FastPred::Or(out))
        }
        Expr::Call(Func::Not, args) => {
            let [arg] = args.as_slice() else { return None };
            Some(FastPred::Not(Box::new(compile_fast_pred(arg)?)))
        }
        Expr::Path(..) => {
            if let Some(attr) = extract_attr_step(pred) {
                Some(FastPred::AttrExists(AttrMatcher::new(attr)))
            } else if let Some(child) = extract_child_step(pred) {
                Some(FastPred::ChildExists(TagMatcher::new(child)))
            } else {
                None
            }
        }
        Expr::Cmp(lhs, rest) => {
            let [(op, rhs)] = rest.as_slice() else { return None };
            if !matches!(op, CmpOp::Eq | CmpOp::Neq) {
                return None;
            }
            let (expr_side, val) = match (&**lhs, rhs) {
                (e, Expr::Literal(v)) | (Expr::Literal(v), e) => (e, v),
                _ => return None,
            };
            if let Some(attr) = extract_attr_step(expr_side) {
                let am = AttrMatcher::new(attr);
                return match op {
                    CmpOp::Eq => {
                        let id_atom = if am.is_id && !val.is_empty() { Some(Atom::from(val.as_str())) } else { None };
                        Some(FastPred::AttrEq { attr: am, val: val.clone(), id_atom })
                    }
                    CmpOp::Neq => Some(FastPred::AttrNeq { attr: am, val: val.clone() }),
                    _ => None,
                };
            }
            if *op != CmpOp::Eq {
                return None;
            }
            if is_self_text_expr(expr_side) {
                return Some(FastPred::TextEq(val.clone()));
            }
            if is_normalize_space_self(expr_side) {
                return Some(FastPred::NormalizeSpaceEq(val.clone()));
            }
            if let Some(child) = extract_child_step(expr_side) {
                return Some(FastPred::ChildTextEq { child: TagMatcher::new(child), val: val.clone() });
            }
            None
        }
        Expr::Call(Func::Contains, args) => {
            let [haystack, Expr::Literal(val)] = args.as_slice() else { return None };
            if let Some(attr) = extract_attr_step(haystack) {
                Some(FastPred::AttrContains { attr: AttrMatcher::new(attr), val: val.clone() })
            } else if is_self_text_expr(haystack) {
                Some(FastPred::TextContains(val.clone()))
            } else if is_normalize_space_self(haystack) {
                Some(FastPred::NormalizeSpaceContains(val.clone()))
            } else {
                None
            }
        }
        Expr::Call(Func::StartsWith, args) => {
            let [haystack, Expr::Literal(val)] = args.as_slice() else { return None };
            if let Some(attr) = extract_attr_step(haystack) {
                Some(FastPred::AttrStartsWith { attr: AttrMatcher::new(attr), val: val.clone() })
            } else if is_self_text_expr(haystack) {
                Some(FastPred::TextStartsWith(val.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[inline]
fn match_child_text_eq(
    dom: &Dom,
    walk: &[crate::dom::Walk],
    first_child: u32,
    child: &TagMatcher,
    val: &str,
    html_doc: bool,
) -> bool {
    let want_non_empty = !val.is_empty();
    let child_sum_name = child.sum_name;
    let mut c = first_child;
    while c != NIL {
        let cw = walk[c as usize];
        if (cw.sum & crate::dom::SUM_NAME) == child_sum_name && (!want_non_empty || cw.first_child != NIL) {
            if element_text_eq_fc(dom, walk, c, cw.first_child, val) {
                if let Some(cel) = dom.n(c).element() {
                    if child.matches(cel, html_doc) {
                        return true;
                    }
                }
            }
        }
        c = cw.next;
    }
    false
}

#[inline]
fn element_text_eq(dom: &Dom, walk: &[crate::dom::Walk], slot: u32, val: &str) -> bool {
    element_text_eq_fc(dom, walk, slot, walk[slot as usize].first_child, val)
}

#[inline]
fn element_text_eq_fc(dom: &Dom, walk: &[crate::dom::Walk], slot: u32, fc: u32, val: &str) -> bool {
    if fc == NIL {
        return val.is_empty();
    }
    if walk[fc as usize].next == NIL {
        match &dom.n(fc).kind {
            NodeKind::Text(s) | NodeKind::CData(s) => return s.as_str() == val,
            _ => {}
        }
    }
    let mut rem = val;
    let mut cur = fc;
    while cur != NIL {
        let w = walk[cur as usize];
        if w.sum == 0 {
            if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(cur).kind {
                if !s.is_empty() {
                    let Some(rest) = rem.strip_prefix(s.as_str()) else {
                        return false;
                    };
                    rem = rest;
                }
            }
        }
        cur = next_in_walk(walk, cur, w, slot);
    }
    rem.is_empty()
}

#[inline]
fn element_text_starts_with(dom: &Dom, walk: &[crate::dom::Walk], slot: u32, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    let fc = walk[slot as usize].first_child;
    if fc == NIL {
        return false;
    }
    if walk[fc as usize].next == NIL {
        if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(fc).kind {
            return s.starts_with(prefix);
        }
    }
    let mut rem = prefix;
    let mut cur = fc;
    while cur != NIL {
        let w = walk[cur as usize];
        if w.sum == 0 {
            if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(cur).kind {
                if !s.is_empty() {
                    if s.len() >= rem.len() {
                        return s.starts_with(rem);
                    }
                    let Some(rest) = rem.strip_prefix(s.as_str()) else {
                        return false;
                    };
                    rem = rest;
                }
            }
        }
        cur = next_in_walk(walk, cur, w, slot);
    }
    rem.is_empty()
}

#[inline]
fn element_text_contains(
    dom: &Dom,
    walk: &[crate::dom::Walk],
    slot: u32,
    needle: &str,
    scratch: &mut String,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    let fc = walk[slot as usize].first_child;
    if fc == NIL {
        return false;
    }
    if walk[fc as usize].next == NIL {
        if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(fc).kind {
            return s.contains(needle);
        }
    }
    scratch.clear();
    dom.collect_text(slot, scratch);
    scratch.contains(needle)
}

#[inline]
fn str_normalize_space_eq(s: &str, target: &str) -> bool {
    let mut rem = target;
    let mut first = true;
    for word in s.split(is_xml_space) {
        if word.is_empty() {
            continue;
        }
        if !first {
            let Some(after_sp) = rem.strip_prefix(' ') else {
                return false;
            };
            rem = after_sp;
        }
        first = false;
        let Some(rest) = rem.strip_prefix(word) else {
            return false;
        };
        rem = rest;
    }
    rem.is_empty()
}

fn normalize_space_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut first = true;
    for word in s.split(is_xml_space) {
        if word.is_empty() {
            continue;
        }
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(word);
    }
    out
}

#[inline]
fn element_normalize_space_eq(
    dom: &Dom,
    walk: &[crate::dom::Walk],
    slot: u32,
    target: &str,
    scratch: &mut String,
) -> bool {
    let fc = walk[slot as usize].first_child;
    if fc == NIL {
        return target.is_empty();
    }
    if walk[fc as usize].next == NIL {
        if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(fc).kind {
            return str_normalize_space_eq(s, target);
        }
    }
    scratch.clear();
    dom.collect_text(slot, scratch);
    str_normalize_space_eq(scratch, target)
}

#[inline]
fn element_normalize_space_contains(
    dom: &Dom,
    walk: &[crate::dom::Walk],
    slot: u32,
    needle: &str,
    scratch: &mut String,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    let fc = walk[slot as usize].first_child;
    if fc == NIL {
        return false;
    }
    if walk[fc as usize].next == NIL {
        if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(fc).kind {
            return normalize_space_str(s).contains(needle);
        }
    }
    scratch.clear();
    dom.collect_text(slot, scratch);
    normalize_space_str(scratch).contains(needle)
}

#[inline]
fn is_html_doc_for_slot(dom: &Dom, slot: u32) -> bool {
    let owner_doc = dom.n(slot).owner_doc;
    owner_doc != NIL && matches!(&dom.n(owner_doc).kind, NodeKind::Document(d) if d.kind == DocumentKind::Html)
}

fn run_fast_plan(dom: &Dom, plan: &FastPlan, ctx_slot: u32, limit: Option<usize>) -> Vec<XPathNode> {
    if limit == Some(0) {
        return Vec::new();
    }
    match plan {
        FastPlan::Descendant(step) => {
            let root_slot = match step.start {
                FastStart::Root => dom.root_idx(ctx_slot),
                FastStart::Context => ctx_slot,
            };
            run_desc_step(dom, step, root_slot, limit)
        }
        FastPlan::Chain { start, steps } => {
            let root_slot = match start {
                FastStart::Root => dom.root_idx(ctx_slot),
                FastStart::Context => ctx_slot,
            };
            run_chain(dom, steps, root_slot, limit)
        }
        FastPlan::FilterPos { inner, pos } => {
            let mut nodes = run_fast_plan(dom, inner, ctx_slot, Some(*pos));
            if nodes.len() >= *pos {
                vec![nodes.swap_remove(*pos - 1)]
            } else {
                Vec::new()
            }
        }
        FastPlan::Union { start, branches } => {
            let root_slot = match start {
                FastStart::Root => dom.root_idx(ctx_slot),
                FastStart::Context => ctx_slot,
            };
            run_union(dom, branches, root_slot, limit)
        }
        FastPlan::PerParentPos(plan) => {
            let root_slot = match plan.start {
                FastStart::Root => dom.root_idx(ctx_slot),
                FastStart::Context => ctx_slot,
            };
            run_per_parent_pos(dom, plan, root_slot, limit)
        }
        FastPlan::Ancestor(plan) => run_ancestor(dom, plan, ctx_slot, limit),
    }
}

fn run_desc_step(dom: &Dom, step: &DescStep, root_slot: u32, limit: Option<usize>) -> Vec<XPathNode> {
    let html_doc = is_html_doc_for_slot(dom, root_slot);
    let walk = dom.walk_slice();

    // 1. O(1) index fast paths: `@id='...'` and `@data-testid='...'`
    if let Some(pred) = &step.pred {
        if let Some(id_atom) = pred.guaranteed_id(html_doc) {
            let scope = dom.root_idx(root_slot);
            match dom.indexed_by_id_count(scope, id_atom) {
                Some((_, 0)) => return Vec::new(),
                Some((slot, 1)) => {
                    if slot != root_slot && dom.is_inclusive_ancestor(root_slot, slot) {
                        if let Some(el) = dom.n(slot).element() {
                            if step.tag.as_ref().is_none_or(|t| t.matches(el, html_doc)) {
                                let mut scratch = String::new();
                                if pred.matches(dom, walk, slot, walk[slot as usize], el, html_doc, &mut scratch) {
                                    return vec![XPathNode::Node(dom.id_of(slot))];
                                }
                            }
                        }
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }
        if let Some(testid) = pred.guaranteed_testid(html_doc) {
            if let Ok(mut nodes) = dom.nodes_with_testid(dom.id_of(root_slot), testid) {
                let mut out = Vec::with_capacity(nodes.len().min(limit.unwrap_or(nodes.len())));
                let mut scratch = String::new();
                for nid in nodes.drain(..) {
                    let slot = nid.idx;
                    if slot == root_slot {
                        continue;
                    }
                    if let Some(el) = dom.n(slot).element() {
                        if step.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                            && pred.matches(dom, walk, slot, walk[slot as usize], el, html_doc, &mut scratch)
                        {
                            out.push(XPathNode::Node(nid));
                            if limit.is_some_and(|lim| out.len() >= lim) {
                                break;
                            }
                        }
                    }
                }
                return out;
            }
        }
    }

    let req_mask = if html_doc { step.req_mask_html } else { step.req_mask_xml };
    let sum_name = step.sum_name;
    let attr_mask = step.attr_mask;

    // 2. Warm EulerWalk O(1) subtree-pruning pass (works for root OR any descendant root_slot!).
    if req_mask != 0 {
        let tv = dom.topology_version();
        let euler_guard = dom.euler_cache.borrow();
        if let Some(euler) = euler_guard.as_ref().filter(|e| e.topology_version == tv) {
            if let Some(root_entry) = euler.entry_by_idx(root_slot) {
                if (root_entry.subtree_mask & req_mask) != req_mask {
                    return Vec::new();
                }
                let pre = euler.pre_order_slots();
                let mut pos = root_entry.enter as usize + 1;
                let end = root_entry.exit as usize;
                let mut out = Vec::new();

                // Specialized tight loop for tag-only `//tag` (no predicate).
                if let (Some(tag), None) = (&step.tag, &step.pred) {
                    while pos < end {
                        let cur = pre[pos];
                        let entry = euler.entry_by_idx(cur).unwrap();
                        if (entry.subtree_mask & req_mask) != req_mask {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let w = walk[cur as usize];
                        if (w.sum & crate::dom::SUM_NAME) == sum_name {
                            if let Some(el) = dom.n(cur).element() {
                                if tag.matches(el, html_doc) {
                                    out.push(XPathNode::Node(dom.id_of(cur)));
                                    if limit.is_some_and(|lim| out.len() >= lim) {
                                        break;
                                    }
                                }
                            }
                        }
                        pos += 1;
                    }
                    return out;
                }

                // Specialized tight loop for `//tag[child='val']` (e.g. `//tr[td='R200']`):
                // checks child text before loading the parent's `ElementData`!
                if let (Some(tag), Some(FastPred::ChildTextEq { child, val })) = (&step.tag, &step.pred) {
                    while pos < end {
                        let cur = pre[pos];
                        let entry = euler.entry_by_idx(cur).unwrap();
                        if (entry.subtree_mask & req_mask) != req_mask {
                            pos = entry.exit as usize;
                            continue;
                        }
                        let w = walk[cur as usize];
                        if (w.sum & crate::dom::SUM_NAME) == sum_name
                            && w.first_child != NIL
                            && match_child_text_eq(dom, walk, w.first_child, child, val, html_doc)
                        {
                            if let Some(el) = dom.n(cur).element() {
                                if tag.matches(el, html_doc) {
                                    out.push(XPathNode::Node(dom.id_of(cur)));
                                    if limit.is_some_and(|lim| out.len() >= lim) {
                                        break;
                                    }
                                }
                            }
                        }
                        pos += 1;
                    }
                    return out;
                }

                let mut scratch = String::new();
                while pos < end {
                    let cur = pre[pos];
                    let entry = euler.entry_by_idx(cur).unwrap();
                    if (entry.subtree_mask & req_mask) != req_mask {
                        pos = entry.exit as usize;
                        continue;
                    }
                    let w = walk[cur as usize];
                    if w.sum != 0
                        && (sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == sum_name)
                        && (w.sum & attr_mask) == attr_mask
                    {
                        if let Some(el) = dom.n(cur).element() {
                            if step.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                                && step
                                    .pred
                                    .as_ref()
                                    .is_none_or(|p| p.matches(dom, walk, cur, w, el, html_doc, &mut scratch))
                            {
                                out.push(XPathNode::Node(dom.id_of(cur)));
                                if limit.is_some_and(|lim| out.len() >= lim) {
                                    break;
                                }
                            }
                        }
                    }
                    pos += 1;
                }
                return out;
            }
        }
    }

    // 3. Cold dense Walk scan (specialized for tag-only `//tag` vs predicated).
    let mut cur = walk[root_slot as usize].first_child;
    let mut out = Vec::new();
    if let (Some(tag), None) = (&step.tag, &step.pred) {
        while cur != NIL {
            let w = walk[cur as usize];
            if (w.sum & crate::dom::SUM_NAME) == sum_name {
                if let Some(el) = dom.n(cur).element() {
                    if tag.matches(el, html_doc) {
                        out.push(XPathNode::Node(dom.id_of(cur)));
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            break;
                        }
                    }
                }
            }
            cur = next_in_walk(walk, cur, w, root_slot);
        }
        return out;
    }

    // Specialized cold-Walk tight loop for `//tag[child='val']` (e.g. `//tr[td='R200']`).
    if let (Some(tag), Some(FastPred::ChildTextEq { child, val })) = (&step.tag, &step.pred) {
        while cur != NIL {
            let w = walk[cur as usize];
            if (w.sum & crate::dom::SUM_NAME) == sum_name
                && w.first_child != NIL
                && match_child_text_eq(dom, walk, w.first_child, child, val, html_doc)
            {
                if let Some(el) = dom.n(cur).element() {
                    if tag.matches(el, html_doc) {
                        out.push(XPathNode::Node(dom.id_of(cur)));
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            break;
                        }
                    }
                }
            }
            cur = next_in_walk(walk, cur, w, root_slot);
        }
        return out;
    }

    let mut scratch = String::new();
    while cur != NIL {
        let w = walk[cur as usize];
        if w.sum != 0
            && (sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == sum_name)
            && (w.sum & attr_mask) == attr_mask
        {
            if let Some(el) = dom.n(cur).element() {
                if step.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                    && step
                        .pred
                        .as_ref()
                        .is_none_or(|p| p.matches(dom, walk, cur, w, el, html_doc, &mut scratch))
                {
                    out.push(XPathNode::Node(dom.id_of(cur)));
                    if limit.is_some_and(|lim| out.len() >= lim) {
                        break;
                    }
                }
            }
        }
        cur = next_in_walk(walk, cur, w, root_slot);
    }
    out
}

fn run_per_parent_pos(dom: &Dom, plan: &PerParentPosPlan, root_slot: u32, limit: Option<usize>) -> Vec<XPathNode> {
    let html_doc = is_html_doc_for_slot(dom, root_slot);
    let walk = dom.walk_slice();
    let first = walk[root_slot as usize].first_child;
    if first == NIL {
        return Vec::new();
    }
    let req_mask = if html_doc { plan.req_mask_html } else { plan.req_mask_xml };
    let tv = dom.topology_version();
    let euler_guard = dom.euler_cache.borrow();
    let euler = if req_mask != 0 {
        euler_guard.as_ref().filter(|e| e.topology_version == tv && e.entry_by_idx(root_slot).is_some())
    } else {
        None
    };
    if let Some(e) = euler {
        if let Some(re) = e.entry_by_idx(root_slot) {
            if (re.subtree_mask & req_mask) != req_mask {
                return Vec::new();
            }
        }
    }

    let sum_name = plan.sum_name;
    let attr_mask = plan.attr_mask;
    let target_pos = plan.pos;
    let mut out = Vec::new();
    let mut scratch = String::new();
    let mut stack: Vec<(u32, usize)> = Vec::with_capacity(64);
    stack.push((first, 0));

    while let Some((next_sib, count)) = stack.last_mut() {
        let cur = *next_sib;
        if cur == NIL {
            stack.pop();
            continue;
        }
        let w = walk[cur as usize];
        *next_sib = w.next;

        if *count < target_pos
            && w.sum != 0
            && (sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == sum_name)
            && (w.sum & attr_mask) == attr_mask
        {
            if let Some(el) = dom.n(cur).element() {
                if plan.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                    && plan
                        .pred
                        .as_ref()
                        .is_none_or(|p| p.matches(dom, walk, cur, w, el, html_doc, &mut scratch))
                {
                    *count += 1;
                    if *count == target_pos {
                        out.push(XPathNode::Node(dom.id_of(cur)));
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            break;
                        }
                    }
                }
            }
        }

        if w.first_child != NIL {
            let descend = match euler {
                Some(e) => e.entry_by_idx(cur).is_none_or(|en| (en.subtree_mask & req_mask) == req_mask),
                None => true,
            };
            if descend {
                stack.push((w.first_child, 0));
            }
        }
    }
    out
}

fn run_ancestor(dom: &Dom, plan: &AncestorPlan, ctx_slot: u32, limit: Option<usize>) -> Vec<XPathNode> {
    let html_doc = is_html_doc_for_slot(dom, ctx_slot);
    let walk = dom.walk_slice();
    let mut cur = if plan.include_self { ctx_slot } else { walk[ctx_slot as usize].parent };
    let sum_name = plan.sum_name;
    let attr_mask = plan.attr_mask;
    let mut out = Vec::new();
    let mut scratch = String::new();
    let mut matched = 0usize;

    while cur != NIL {
        let w = walk[cur as usize];
        if w.sum != 0
            && (sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == sum_name)
            && (w.sum & attr_mask) == attr_mask
        {
            if let Some(el) = dom.n(cur).element() {
                if plan.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                    && plan
                        .pred
                        .as_ref()
                        .is_none_or(|p| p.matches(dom, walk, cur, w, el, html_doc, &mut scratch))
                {
                    matched += 1;
                    if let Some(pos) = plan.pos {
                        if matched == pos {
                            return vec![XPathNode::Node(dom.id_of(cur))];
                        }
                    } else {
                        out.push(XPathNode::Node(dom.id_of(cur)));
                    }
                }
            }
        }
        cur = w.parent;
    }
    if plan.pos.is_some() {
        return Vec::new();
    }
    out.reverse();
    if let Some(lim) = limit {
        out.truncate(lim);
    }
    out
}

#[inline]
fn chain_step_matches(
    dom: &Dom,
    walk: &[crate::dom::Walk],
    step: &ChainStep,
    slot: u32,
    html_doc: bool,
    scratch: &mut String,
) -> bool {
    let w = walk[slot as usize];
    if w.sum == 0
        || (step.sum_name != 0 && (w.sum & crate::dom::SUM_NAME) != step.sum_name)
        || (w.sum & step.attr_mask) != step.attr_mask
    {
        return false;
    }
    let Some(el) = dom.n(slot).element() else { return false };
    if let Some(tag) = &step.tag {
        if !tag.matches(el, html_doc) {
            return false;
        }
    }
    if let Some(pred) = &step.pred {
        if !pred.matches(dom, walk, slot, w, el, html_doc, scratch) {
            return false;
        }
    }
    true
}

/// Verifies that `slot` has ancestors strictly below `root_slot` matching `steps[..idx]`
/// given the combinator `steps[idx].is_child`.
fn verify_ancestors(
    dom: &Dom,
    walk: &[crate::dom::Walk],
    steps: &[ChainStep],
    idx: usize,
    slot: u32,
    root_slot: u32,
    html_doc: bool,
    scratch: &mut String,
) -> bool {
    if idx == 0 {
        return true;
    }
    let mut anc = walk[slot as usize].parent;
    if anc == NIL || anc == root_slot {
        return false;
    }
    if steps[idx].is_child {
        chain_step_matches(dom, walk, &steps[idx - 1], anc, html_doc, scratch)
            && verify_ancestors(dom, walk, steps, idx - 1, anc, root_slot, html_doc, scratch)
    } else {
        while anc != NIL && anc != root_slot {
            if chain_step_matches(dom, walk, &steps[idx - 1], anc, html_doc, scratch)
                && verify_ancestors(dom, walk, steps, idx - 1, anc, root_slot, html_doc, scratch)
            {
                return true;
            }
            anc = walk[anc as usize].parent;
        }
        false
    }
}

fn run_chain(dom: &Dom, steps: &[ChainStep], root_slot: u32, limit: Option<usize>) -> Vec<XPathNode> {
    let html_doc = is_html_doc_for_slot(dom, root_slot);
    let walk = dom.walk_slice();

    // Fast path: if step 0 is `//*[@id='x']` or `//div[@id='x']` with a single unique match
    // and step 1 is `Descendant`, re-root directly at that element!
    if let Some(pred0) = &steps[0].pred {
        if let Some(id_atom) = pred0.guaranteed_id(html_doc) {
            let scope = dom.root_idx(root_slot);
            match dom.indexed_by_id_count(scope, id_atom) {
                Some((_, 0)) => return Vec::new(),
                Some((slot, 1)) => {
                    if slot != root_slot && dom.is_inclusive_ancestor(root_slot, slot) {
                        let mut scratch = String::new();
                        if chain_step_matches(dom, walk, &steps[0], slot, html_doc, &mut scratch) {
                            if steps.len() == 2 && !steps[1].is_child {
                                let sub = DescStep {
                                    start: FastStart::Context,
                                    tag: steps[1].tag.clone(),
                                    pred: steps[1].pred.clone(),
                                    sum_name: steps[1].sum_name,
                                    attr_mask: steps[1].attr_mask,
                                    req_mask_html: steps[1].req_mask_html,
                                    req_mask_xml: steps[1].req_mask_xml,
                                };
                                return run_desc_step(dom, &sub, slot, limit);
                            }
                            if steps.len() == 2 && steps[1].is_child {
                                let mut out = Vec::new();
                                let mut c = walk[slot as usize].first_child;
                                while c != NIL {
                                    if chain_step_matches(dom, walk, &steps[1], c, html_doc, &mut scratch) {
                                        out.push(XPathNode::Node(dom.id_of(c)));
                                        if limit.is_some_and(|lim| out.len() >= lim) {
                                            break;
                                        }
                                    }
                                    c = walk[c as usize].next;
                                }
                                return out;
                            }
                        }
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }
    }

    // Bottom-up single-pass over descendants of `root_slot`, pruned by the subject (last step).
    let last_idx = steps.len() - 1;
    let subj = &steps[last_idx];
    let req_mask = if html_doc { subj.req_mask_html } else { subj.req_mask_xml };
    let mut out = Vec::new();
    let mut scratch = String::new();

    if req_mask != 0 {
        let tv = dom.topology_version();
        let euler_guard = dom.euler_cache.borrow();
        if let Some(euler) = euler_guard.as_ref().filter(|e| e.topology_version == tv) {
            if let Some(root_entry) = euler.entry_by_idx(root_slot) {
                if (root_entry.subtree_mask & req_mask) != req_mask {
                    return Vec::new();
                }
                let pre = euler.pre_order_slots();
                let mut pos = root_entry.enter as usize + 1;
                let end = root_entry.exit as usize;
                while pos < end {
                    let cur = pre[pos];
                    let entry = euler.entry_by_idx(cur).unwrap();
                    if (entry.subtree_mask & req_mask) != req_mask {
                        pos = entry.exit as usize;
                        continue;
                    }
                    if chain_step_matches(dom, walk, subj, cur, html_doc, &mut scratch)
                        && verify_ancestors(dom, walk, steps, last_idx, cur, root_slot, html_doc, &mut scratch)
                    {
                        out.push(XPathNode::Node(dom.id_of(cur)));
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            break;
                        }
                    }
                    pos += 1;
                }
                return out;
            }
        }
    }

    let mut cur = walk[root_slot as usize].first_child;
    while cur != NIL {
        let w = walk[cur as usize];
        if chain_step_matches(dom, walk, subj, cur, html_doc, &mut scratch)
            && verify_ancestors(dom, walk, steps, last_idx, cur, root_slot, html_doc, &mut scratch)
        {
            out.push(XPathNode::Node(dom.id_of(cur)));
            if limit.is_some_and(|lim| out.len() >= lim) {
                break;
            }
        }
        cur = next_in_walk(walk, cur, w, root_slot);
    }
    out
}

fn run_union(dom: &Dom, branches: &[DescStep], root_slot: u32, limit: Option<usize>) -> Vec<XPathNode> {
    let html_doc = is_html_doc_for_slot(dom, root_slot);
    let walk = dom.walk_slice();

    // If every branch has a non-zero required mask, we can skip subtrees where NO branch can match.
    let can_prune = branches
        .iter()
        .all(|b| (if html_doc { b.req_mask_html } else { b.req_mask_xml }) != 0);

    let mut out = Vec::new();
    let mut scratch = String::new();

    if can_prune {
        let tv = dom.topology_version();
        let euler_guard = dom.euler_cache.borrow();
        if let Some(euler) = euler_guard.as_ref().filter(|e| e.topology_version == tv) {
            if let Some(root_entry) = euler.entry_by_idx(root_slot) {
                let any_possible = |mask: u64| -> bool {
                    branches.iter().any(|b| {
                        let req = if html_doc { b.req_mask_html } else { b.req_mask_xml };
                        (mask & req) == req
                    })
                };
                if !any_possible(root_entry.subtree_mask) {
                    return Vec::new();
                }
                let pre = euler.pre_order_slots();
                let mut pos = root_entry.enter as usize + 1;
                let end = root_entry.exit as usize;
                while pos < end {
                    let cur = pre[pos];
                    let entry = euler.entry_by_idx(cur).unwrap();
                    if !any_possible(entry.subtree_mask) {
                        pos = entry.exit as usize;
                        continue;
                    }
                    let w = walk[cur as usize];
                    if w.sum != 0 {
                        let mut matched = false;
                        for b in branches {
                            if (b.sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == b.sum_name)
                                && (w.sum & b.attr_mask) == b.attr_mask
                            {
                                if let Some(el) = dom.n(cur).element() {
                                    if b.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                                        && b.pred
                                            .as_ref()
                                            .is_none_or(|p| p.matches(dom, walk, cur, w, el, html_doc, &mut scratch))
                                    {
                                        matched = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if matched {
                            out.push(XPathNode::Node(dom.id_of(cur)));
                            if limit.is_some_and(|lim| out.len() >= lim) {
                                break;
                            }
                        }
                    }
                    pos += 1;
                }
                return out;
            }
        }
    }

    let mut cur = walk[root_slot as usize].first_child;
    while cur != NIL {
        let w = walk[cur as usize];
        if w.sum != 0 {
            let mut matched = false;
            for b in branches {
                if (b.sum_name == 0 || (w.sum & crate::dom::SUM_NAME) == b.sum_name)
                    && (w.sum & b.attr_mask) == b.attr_mask
                {
                    if let Some(el) = dom.n(cur).element() {
                        if b.tag.as_ref().is_none_or(|t| t.matches(el, html_doc))
                            && b.pred
                                .as_ref()
                                .is_none_or(|p| p.matches(dom, walk, cur, w, el, html_doc, &mut scratch))
                        {
                            matched = true;
                            break;
                        }
                    }
                }
            }
            if matched {
                out.push(XPathNode::Node(dom.id_of(cur)));
                if limit.is_some_and(|lim| out.len() >= lim) {
                    break;
                }
            }
        }
        cur = next_in_walk(walk, cur, w, root_slot);
    }
    out
}

/// XPath §5 string-value.
pub(crate) fn string_value(dom: &Dom, n: XN) -> Cow<'_, str> {
    match n {
        XN::A(e, k) => Cow::Borrowed(dom.n(e).element().map_or("", |el| &el.attrs[k as usize].value)),
        XN::N(i) => match &dom.n(i).kind {
            NodeKind::Element(_) | NodeKind::Document(_) | NodeKind::Fragment(_) => {
                let fc = dom.n(i).first_child;
                if fc == NIL {
                    return Cow::Borrowed("");
                }
                if dom.n(fc).next == NIL {
                    if let NodeKind::Text(s) | NodeKind::CData(s) = &dom.n(fc).kind {
                        return Cow::Borrowed(s.as_str());
                    }
                }
                let mut out = String::new();
                dom.collect_text(i, &mut out);
                Cow::Owned(out)
            }
            NodeKind::Doctype(_) => Cow::Borrowed(""),
            NodeKind::Attr(a) => Cow::Borrowed(&a.value),
            k => Cow::Borrowed(k.char_data().unwrap_or("")),
        },
    }
}

/// XPath §4.4 `number()` of a string: optional whitespace, optional minus,
/// digits with an optional fraction; anything else is NaN.
pub fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_xml_space);
    let body = t.strip_prefix('-').unwrap_or(t);
    let mut parts = body.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    let valid = digits(int) && frac.is_none_or(digits) && !(int.is_empty() && frac.is_none_or(str::is_empty));
    if !valid {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

/// XPath §4.2 `string()` of a number: no exponent, integers without a
/// fraction, `NaN`/`Infinity`/`-Infinity`, both zeros as `0`.
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else if n == 0.0 {
        "0".into()
    } else {
        // Rust's shortest round-trip formatting never uses an exponent.
        format!("{n}")
    }
}

fn to_bool(v: &Val) -> bool {
    match v {
        Val::Nodes(n) => !n.is_empty(),
        Val::Num(n) => *n != 0.0 && !n.is_nan(),
        Val::Str(s) => !s.is_empty(),
        Val::Bool(b) => *b,
    }
}

/// Round half toward positive infinity, preserving -0 (XPath §4.4 `round`).
fn round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    if r == 0.0 && x.is_sign_negative() {
        -0.0
    } else {
        r
    }
}

impl<'d> Eval<'d> {
    fn type_error(&self, what: &str) -> XPathError {
        XPathError::Type(format!("Failed to evaluate '{}': {what}", self.source))
    }

    fn eval(&self, e: &Expr, ctx: Ctx) -> Result<Val, XPathError> {
        Ok(match e {
            Expr::Number(n) => Val::Num(*n),
            Expr::Literal(s) => Val::Str(s.clone()),
            Expr::Var(name) => {
                if let Some(env) = self.xslt {
                    if let Some(val) = env.variable(name) {
                        return val_from_public(self.dom, val);
                    }
                }
                Val::Str(String::new())
            }
            Expr::Neg(a, odd) => {
                let n = self.number(self.eval(a, ctx)?);
                Val::Num(if *odd { -n } else { n })
            }
            // Chains are evaluated left to right in a loop (short-circuit
            // for `or`/`and`), never by recursion per operator.
            Expr::Or(terms) => {
                for t in terms {
                    if to_bool(&self.eval(t, ctx)?) {
                        return Ok(Val::Bool(true));
                    }
                }
                Val::Bool(false)
            }
            Expr::And(terms) => {
                for t in terms {
                    if !to_bool(&self.eval(t, ctx)?) {
                        return Ok(Val::Bool(false));
                    }
                }
                Val::Bool(true)
            }
            Expr::Cmp(first, rest) => {
                let mut l = self.eval(first, ctx)?;
                for (op, e) in rest {
                    let r = self.eval(e, ctx)?;
                    l = Val::Bool(self.compare(*op, &l, &r));
                }
                l
            }
            Expr::Arith(first, rest) => {
                let mut acc = self.number(self.eval(first, ctx)?);
                for (op, e) in rest {
                    let r = self.number(self.eval(e, ctx)?);
                    acc = match op {
                        ArithOp::Add => acc + r,
                        ArithOp::Sub => acc - r,
                        ArithOp::Mul => acc * r,
                        ArithOp::Div => acc / r,
                        // Truncating remainder, like JS `%` (XPath §3.5).
                        ArithOp::Mod => acc % r,
                    };
                }
                Val::Num(acc)
            }
            Expr::Union(terms) => {
                let mut seen = FxHashSet::default();
                let mut out = Vec::new();
                for t in terms {
                    let nodes = self.nodes(self.eval(t, ctx)?, "the operands of '|' must be node-sets")?;
                    out.extend(nodes.into_iter().filter(|n| seen.insert(*n)));
                }
                self.sort_dedup(&mut out);
                Val::Nodes(out)
            }
            Expr::Filter(primary, preds) => {
                let mut nodes = self.nodes(self.eval(primary, ctx)?, "predicates apply only to node-sets")?;
                for p in preds {
                    nodes = self.filter(nodes, p)?;
                }
                Val::Nodes(nodes)
            }
            Expr::Path(start, steps) => {
                let mut nodes = match start {
                    PathStart::Context => vec![ctx.node],
                    PathStart::Root => vec![XN::N(self.dom.root_idx(ctx.node.owner()))],
                    PathStart::Expr(e) => self.nodes(self.eval(e, ctx)?, "a location step needs a node-set")?,
                };
                for step in steps {
                    nodes = self.step(&nodes, step)?;
                }
                Val::Nodes(nodes)
            }
            Expr::Call(f, args) => self.call(*f, args, ctx)?,
            Expr::ExtCall(name, args) => self.ext_call(name, args, ctx)?,
        })
    }

    fn ext_call(&self, name: &str, args: &[Expr], ctx: Ctx) -> Result<Val, XPathError> {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(val_to_public(self.dom, self.eval(a, ctx)?));
        }
        if let Some(env) = self.xslt {
            if let Some(res) = env.call_function(name, vals)? {
                return val_from_public(self.dom, res);
            }
        }
        Err(XPathError::Syntax(format!("Unknown XPath function '{name}' in '{}'", self.source)))
    }

    fn matches_pattern_expr(&self, expr: &Expr, cand: XN) -> Result<bool, XPathError> {
        match expr {
            Expr::Union(alts) => {
                for a in alts {
                    if self.matches_pattern_expr(a, cand)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Expr::Path(start, steps) => {
                if steps.is_empty() {
                    return Ok(matches!(start, PathStart::Root) && cand == XN::N(self.dom.root_idx(cand.owner())));
                }
                self.matches_steps(start, steps, cand)
            }
            _ => {
                let root = XN::N(self.dom.root_idx(cand.owner()));
                if let Val::Nodes(nodes) = self.eval(expr, Ctx { node: root, pos: 1, size: 1 })? {
                    Ok(nodes.contains(&cand))
                } else {
                    Ok(false)
                }
            }
        }
    }

    fn matches_steps(&self, start: &PathStart, steps: &[Step], cand: XN) -> Result<bool, XPathError> {
        let Some((last, rest)) = steps.split_last() else {
            return Ok(match start {
                PathStart::Context => true,
                PathStart::Root => cand == XN::N(self.dom.root_idx(cand.owner())),
                PathStart::Expr(_) => false,
            });
        };
        let step_match = match last.axis {
            Axis::Attribute => matches!(cand, XN::A(..)) && self.attr_matches(cand, &last.test),
            // Document/Fragment roots are not matched by child/descendant patterns.
            Axis::Child | Axis::Descendant | Axis::DescendantOrSelf | Axis::SelfOnly => {
                matches!(cand, XN::N(i) if self.dom.n(i).parent != NIL && self.matches(cand.owner(), &last.test))
            }
            _ => return Ok(false),
        };
        if !step_match {
            return Ok(false);
        }
        let parent = match cand {
            XN::A(e, _) => XN::N(e),
            XN::N(i) => {
                let p = self.dom.n(i).parent;
                if p == NIL {
                    return Ok(false);
                }
                XN::N(p)
            }
        };
        if !last.preds.is_empty() {
            let mut siblings = Vec::new();
            match last.axis {
                Axis::Attribute => {
                    if let Some(el) = self.dom.n(parent.owner()).element() {
                        for k in 0..el.attrs.len() {
                            let a = XN::A(parent.owner(), k as u32);
                            if self.attr_matches(a, &last.test) {
                                siblings.push(a);
                            }
                        }
                    }
                }
                _ => {
                    let mut c = self.dom.n(parent.owner()).first_child;
                    while c != NIL {
                        if self.matches(c, &last.test) {
                            siblings.push(XN::N(c));
                        }
                        c = self.dom.n(c).next;
                    }
                }
            }
            for p in &last.preds {
                siblings = self.filter(siblings, p)?;
            }
            if !siblings.contains(&cand) {
                return Ok(false);
            }
        }
        if rest.is_empty() {
            return Ok(match start {
                PathStart::Context => true,
                PathStart::Root => {
                    if matches!(last.axis, Axis::Descendant | Axis::DescendantOrSelf) {
                        true
                    } else {
                        parent == XN::N(self.dom.root_idx(cand.owner()))
                    }
                }
                PathStart::Expr(_) => false,
            });
        }
        if matches!(last.axis, Axis::Descendant | Axis::DescendantOrSelf) {
            let mut cur = parent;
            loop {
                if self.matches_steps(start, rest, cur)? {
                    return Ok(true);
                }
                let p = self.dom.n(cur.owner()).parent;
                if p == NIL {
                    return Ok(false);
                }
                cur = XN::N(p);
            }
        }
        self.matches_steps(start, rest, parent)
    }

    fn nodes(&self, v: Val, what: &str) -> Result<Vec<XN>, XPathError> {
        match v {
            Val::Nodes(n) => Ok(n),
            _ => Err(self.type_error(what)),
        }
    }

    // ----- steps and predicates ------------------------------------------------

    fn step(&self, input: &[XN], step: &Step) -> Result<Vec<XN>, XPathError> {
        let mut out = Vec::new();
        // Several context nodes: dedup as results arrive (overlapping axes
        // such as following-sibling over many rows would otherwise collect
        // O(n²) duplicates), then sort the unique nodes once.
        let mut seen = FxHashSet::default();
        let mut v = Vec::new();
        // Without predicates, earlier contexts' output bounds later walks.
        let prune = step.preds.is_empty() && input.len() > 1;
        // (tree root, end of pre-order range) of the last subtree the
        // descendant axes walked.
        let mut covered: Option<(u32, u32)> = None;
        for &c in input {
            if prune && matches!(step.axis, Axis::Descendant | Axis::DescendantOrSelf) {
                // Contexts come in document order: one inside the last walked
                // subtree has all its descendants (and itself) produced.
                if let XN::N(i) = c {
                    let (root, pre, _) = self.order_key(c);
                    if covered.is_some_and(|(r, end)| r == root && pre < end) {
                        continue;
                    }
                    covered = Some((root, self.subtree_end(i)));
                }
            }
            v.clear();
            self.axis(c, step.axis, &step.test, prune.then_some(&seen), &mut v);
            for p in &step.preds {
                v = self.filter(std::mem::take(&mut v), p)?;
            }
            if input.len() == 1 {
                if step.axis.is_reverse() {
                    v.reverse();
                }
                return Ok(v);
            }
            out.extend(v.iter().copied().filter(|n| seen.insert(*n)));
        }
        self.sort_dedup(&mut out);
        Ok(out)
    }

    /// Applies one predicate; positions follow the order of `nodes`.
    fn filter(&self, nodes: Vec<XN>, pred: &Expr) -> Result<Vec<XN>, XPathError> {
        let size = nodes.len();
        // `[n]` and `[last()]` select by index without evaluating per node.
        match pred {
            Expr::Number(k) => {
                let i = *k as usize;
                return Ok(if *k == i as f64 && i >= 1 && i <= size { vec![nodes[i - 1]] } else { Vec::new() });
            }
            Expr::Call(Func::Last, _) => return Ok(nodes.last().copied().into_iter().collect()),
            _ => {}
        }
        let mut out = Vec::new();
        for (i, n) in nodes.into_iter().enumerate() {
            let keep = match self.eval(pred, Ctx { node: n, pos: i + 1, size })? {
                Val::Num(x) => x == (i + 1) as f64,
                v => to_bool(&v),
            };
            if keep {
                out.push(n);
            }
        }
        Ok(out)
    }

    /// Pushes the nodes of `axis` from `c` that pass `test`, in axis order.
    fn axis(&self, c: XN, axis: Axis, test: &NodeTest, seen: Option<&FxHashSet<XN>>, out: &mut Vec<XN>) {
        let dom = self.dom;
        let mut push = |i: u32| {
            if i != NIL && self.matches(i, test) {
                out.push(XN::N(i));
            }
        };
        match (c, axis) {
            (_, Axis::Namespace) => {}
            (XN::A(..), Axis::SelfOnly | Axis::DescendantOrSelf | Axis::AncestorOrSelf) => {
                // Name tests on these axes look for elements, never attributes.
                if matches!(test, NodeTest::Node) {
                    out.push(c);
                }
                if axis == Axis::AncestorOrSelf {
                    self.ancestors(c.owner(), test, seen, out);
                }
            }
            (XN::A(e, _), Axis::Parent) => push(e),
            (XN::A(e, _), Axis::Ancestor) => self.ancestors(e, test, seen, out),
            (XN::A(e, _), Axis::Following) => {
                // Attributes precede their element's children.
                let mut cur = dom.n(e).first_child;
                while cur != NIL {
                    push(cur);
                    cur = dom.following_in(cur, e);
                }
                self.following(e, test, out);
            }
            (XN::A(e, _), Axis::Preceding) => self.preceding(e, test, out),
            (XN::A(..), _) => {}
            (XN::N(i), Axis::SelfOnly) => push(i),
            (XN::N(i), Axis::Child) => {
                let mut cur = dom.n(i).first_child;
                while cur != NIL {
                    push(cur);
                    cur = dom.n(cur).next;
                }
            }
            (XN::N(i), Axis::Descendant | Axis::DescendantOrSelf) => {
                if axis == Axis::DescendantOrSelf {
                    push(i);
                }
                let walk = dom.walk_slice();
                let mut cur = walk[i as usize].first_child;
                if let NodeTest::Name { local, .. } = test {
                    if let Some(local) = local.as_deref() {
                        let lower_owned;
                        let lower = if !local.bytes().any(|b| b.is_ascii_uppercase()) {
                            local
                        } else {
                            lower_owned = local.to_ascii_lowercase();
                            &lower_owned
                        };
                        if dom
                            .with_selector_index(i, |idx| {
                                for &cur in idx.by_tag_lower(lower) {
                                    if self.matches(cur, test) {
                                        out.push(XN::N(cur));
                                    }
                                }
                            })
                            .is_some()
                        {
                            return;
                        }
                        let target_hash = crate::dom::name_hash(&markup5ever::LocalName::from(lower));
                        while cur != NIL {
                            let w = walk[cur as usize];
                            if (w.sum & crate::dom::SUM_NAME) == target_hash && self.matches(cur, test) {
                                out.push(XN::N(cur));
                            }
                            cur = next_in_walk(walk, cur, w, i);
                        }
                    } else {
                        while cur != NIL {
                            let w = walk[cur as usize];
                            if w.sum != 0 && self.matches(cur, test) {
                                out.push(XN::N(cur));
                            }
                            cur = next_in_walk(walk, cur, w, i);
                        }
                    }
                } else {
                    while cur != NIL {
                        let w = walk[cur as usize];
                        if self.matches(cur, test) {
                            out.push(XN::N(cur));
                        }
                        cur = next_in_walk(walk, cur, w, i);
                    }
                }
            }
            (XN::N(i), Axis::Parent) => push(dom.n(i).parent),
            (XN::N(i), Axis::Ancestor) => self.ancestors(dom.n(i).parent, test, seen, out),
            (XN::N(i), Axis::AncestorOrSelf) => self.ancestors(i, test, seen, out),
            // With `seen` (no predicates, earlier contexts of the same step),
            // reaching a node another context already produced means the
            // rest of this walk was produced too.
            (XN::N(i), Axis::FollowingSibling) => {
                let mut cur = dom.n(i).next;
                while cur != NIL && !seen.is_some_and(|s| s.contains(&XN::N(cur))) {
                    push(cur);
                    cur = dom.n(cur).next;
                }
            }
            (XN::N(i), Axis::PrecedingSibling) => {
                let mut cur = dom.n(i).prev;
                while cur != NIL && !seen.is_some_and(|s| s.contains(&XN::N(cur))) {
                    push(cur);
                    cur = dom.n(cur).prev;
                }
            }
            (XN::N(i), Axis::Following) => self.following(i, test, out),
            (XN::N(i), Axis::Preceding) => self.preceding(i, test, out),
            (XN::N(i), Axis::Attribute) => {
                let Some(el) = dom.n(i).element() else { return };
                for k in 0..el.attrs.len() as u32 {
                    if self.attr_matches(XN::A(i, k), test) {
                        out.push(XN::A(i, k));
                    }
                }
            }
        }
    }

    /// `from` and its ancestors, nearest first (`from` may be NIL). Stops at
    /// a node in `seen` (its ancestors were produced with it).
    fn ancestors(&self, from: u32, test: &NodeTest, seen: Option<&FxHashSet<XN>>, out: &mut Vec<XN>) {
        let mut cur = from;
        while cur != NIL && !seen.is_some_and(|s| s.contains(&XN::N(cur))) {
            if self.matches(cur, test) {
                out.push(XN::N(cur));
            }
            cur = self.dom.n(cur).parent;
        }
    }

    /// Nodes after `i` in document order, excluding its descendants.
    fn following(&self, i: u32, test: &NodeTest, out: &mut Vec<XN>) {
        let dom = self.dom;
        let mut cur = i;
        while cur != NIL {
            let mut sib = dom.n(cur).next;
            while sib != NIL {
                let mut d = sib;
                while d != NIL {
                    if self.matches(d, test) {
                        out.push(XN::N(d));
                    }
                    d = dom.following_in(d, sib);
                }
                sib = dom.n(sib).next;
            }
            cur = dom.n(cur).parent;
        }
    }

    /// Nodes before `i` in reverse document order, excluding its ancestors.
    fn preceding(&self, i: u32, test: &NodeTest, out: &mut Vec<XN>) {
        let dom = self.dom;
        let mut cur = i;
        while cur != NIL {
            let mut sib = dom.n(cur).prev;
            while sib != NIL {
                // Reverse pre-order of the subtree: deepest last descendant
                // first, ending at `sib` itself.
                let mut d = deepest_last(dom, sib);
                loop {
                    if self.matches(d, test) {
                        out.push(XN::N(d));
                    }
                    if d == sib {
                        break;
                    }
                    let p = dom.n(d).prev;
                    d = if p != NIL { deepest_last(dom, p) } else { dom.n(d).parent };
                }
                sib = dom.n(sib).prev;
            }
            cur = dom.n(cur).parent;
        }
    }

    // ----- node tests ------------------------------------------------------------------

    /// Node test against a tree node (principal node type: element).
    fn matches(&self, i: u32, test: &NodeTest) -> bool {
        let node = self.dom.n(i);
        match test {
            // Includes the doctype, like upstream (XPath 1.0 has no doctype node).
            NodeTest::Node => true,
            NodeTest::Text => matches!(node.kind, NodeKind::Text(_) | NodeKind::CData(_)),
            NodeTest::Comment => matches!(node.kind, NodeKind::Comment(_)),
            NodeTest::Pi(target) => match &node.kind {
                NodeKind::ProcessingInstruction(pi) => target.as_deref().is_none_or(|t| *pi.target == *t),
                _ => false,
            },
            NodeTest::Name { prefix, ns, local } => {
                let Some(el) = node.element() else { return false };
                let html = el.is_html() && self.in_html_document(i);
                match (prefix, local) {
                    (None, None) => true,
                    (Some(_), None) => ns.as_deref() == Some(&*el.name.ns),
                    // Unprefixed names match HTML elements case-insensitively
                    // in HTML documents (HTML §"Interactions with XPath"); in
                    // XML documents they match null-namespace elements.
                    (None, Some(l)) => {
                        if html {
                            el.name.local.as_bytes().eq_ignore_ascii_case(l.as_bytes())
                        } else {
                            !self.in_html_document(i) && el.name.ns.is_empty() && *el.name.local == **l
                        }
                    }
                    (Some(_), Some(l)) => {
                        ns.as_deref() == Some(&*el.name.ns)
                            && if html {
                                el.name.local.as_bytes().eq_ignore_ascii_case(l.as_bytes())
                            } else {
                                *el.name.local == **l
                            }
                    }
                }
            }
        }
    }

    /// Node test against an attribute (principal node type: attribute).
    /// Namespace declarations (`xmlns`) are not attributes in XPath.
    fn attr_matches(&self, a: XN, test: &NodeTest) -> bool {
        let XN::A(e, k) = a else { return false };
        let Some(el) = self.dom.n(e).element() else { return false };
        let attr = &el.attrs[k as usize];
        if attr.name.ns == ns!(xmlns) {
            return false;
        }
        match test {
            NodeTest::Node => true,
            NodeTest::Text | NodeTest::Comment | NodeTest::Pi(_) => false,
            NodeTest::Name { prefix, ns, local } => match (prefix, local) {
                (None, None) => true,
                (Some(_), None) => ns.as_deref() == Some(&*attr.name.ns),
                (None, Some(l)) => {
                    attr.name.ns.is_empty()
                        && if el.is_html() && self.in_html_document(e) {
                            attr.name.local.as_bytes().eq_ignore_ascii_case(l.as_bytes())
                        } else {
                            *attr.name.local == **l
                        }
                }
                (Some(_), Some(l)) => ns.as_deref() == Some(&*attr.name.ns) && *attr.name.local == **l,
            },
        }
    }

    #[inline(always)]
    fn in_html_document(&self, i: u32) -> bool {
        let doc = self.dom.n(i).owner_doc;
        if doc == self.ctx_doc {
            return self.ctx_is_html;
        }
        doc != NIL && matches!(&self.dom.n(doc).kind, NodeKind::Document(d) if d.kind == DocumentKind::Html)
    }

    // ----- document order ------------------------------------------------------------

    fn sort_dedup(&self, v: &mut Vec<XN>) {
        if v.len() <= 1 {
            return;
        }
        if v.len() <= PAIRWISE_SORT_MAX {
            v.sort_by(|&a, &b| self.cmp_order(a, b));
        } else {
            v.sort_by_cached_key(|&n| self.order_key(n));
        }
        v.dedup();
    }

    fn sub_index(n: XN) -> u32 {
        match n {
            XN::N(_) => 0,
            XN::A(_, k) => k + 1,
        }
    }

    fn cmp_order(&self, a: XN, b: XN) -> Ordering {
        let (oa, ob) = (a.owner(), b.owner());
        if oa == ob {
            return Self::sub_index(a).cmp(&Self::sub_index(b));
        }
        let (ra, rb) = (self.dom.root_idx(oa), self.dom.root_idx(ob));
        if ra != rb {
            return ra.cmp(&rb);
        }
        if self.dom.tree_order_before(oa, ob) {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    }

    fn order_key(&self, n: XN) -> (u32, u32, u32) {
        let owner = n.owner();
        let tv = self.dom.topology_version();
        {
            let euler_guard = self.dom.euler_cache.borrow();
            if let Some(euler) = euler_guard.as_ref().filter(|e| e.topology_version == tv) {
                if let Some(entry) = euler.entry_by_idx(owner) {
                    return (euler.root, entry.enter, Self::sub_index(n));
                }
            }
        }
        if let Some(&(root, pre)) = self.order.borrow().get(&owner) {
            return (root, pre, Self::sub_index(n));
        }
        let root = self.dom.root_idx(owner);
        if self.indexed_roots.borrow_mut().insert(root) {
            let mut order = self.order.borrow_mut();
            let walk = self.dom.walk_slice();
            let mut cur = root;
            let mut k = 0;
            while cur != NIL {
                order.insert(cur, (root, k));
                k += 1;
                cur = next_in_walk(walk, cur, walk[cur as usize], root);
            }
        }
        let pre = self.order.borrow().get(&owner).map_or(0, |&(_, p)| p);
        (root, pre, Self::sub_index(n))
    }

    /// Pre-order index just past the subtree of `i`.
    fn subtree_end(&self, i: u32) -> u32 {
        let tv = self.dom.topology_version();
        {
            let euler_guard = self.dom.euler_cache.borrow();
            if let Some(euler) = euler_guard.as_ref().filter(|e| e.topology_version == tv) {
                if let Some(entry) = euler.entry_by_idx(i) {
                    return entry.exit;
                }
            }
        }
        let mut cur = i;
        while cur != NIL {
            let next = self.dom.n(cur).next;
            if next != NIL {
                return self.order_key(XN::N(next)).1;
            }
            cur = self.dom.n(cur).parent;
        }
        u32::MAX
    }

    // ----- values ----------------------------------------------------------------------

    fn string_value(&self, n: XN) -> Cow<'d, str> {
        string_value(self.dom, n)
    }

    fn string(&self, v: Val) -> String {
        match v {
            Val::Str(s) => s,
            Val::Num(n) => number_to_string(n),
            Val::Bool(b) => b.to_string(),
            Val::Nodes(n) => n.first().map(|&n| self.string_value(n).into_owned()).unwrap_or_default(),
        }
    }

    fn number(&self, v: Val) -> f64 {
        match v {
            Val::Num(n) => n,
            Val::Bool(b) => f64::from(u8::from(b)),
            Val::Str(s) => string_to_number(&s),
            Val::Nodes(n) => n.first().map_or(f64::NAN, |&n| string_to_number(&self.string_value(n))),
        }
    }

    /// XPath §3.4 comparisons.
    fn compare(&self, op: CmpOp, l: &Val, r: &Val) -> bool {
        let eq_op = matches!(op, CmpOp::Eq | CmpOp::Neq);
        match (l, r) {
            (Val::Nodes(a), Val::Nodes(b)) => {
                let right: Vec<Cow<'_, str>> = b.iter().map(|&n| self.string_value(n)).collect();
                a.iter().any(|&n| {
                    let lv = self.string_value(n);
                    right.iter().any(|rv| {
                        if eq_op {
                            cmp_str(op, &lv, rv)
                        } else {
                            cmp_num(op, string_to_number(&lv), string_to_number(rv))
                        }
                    })
                })
            }
            (Val::Nodes(set), other) | (other, Val::Nodes(set)) => {
                let set_left = matches!(l, Val::Nodes(_));
                if let Val::Bool(b) = other {
                    let s = !set.is_empty();
                    let (x, y) = if set_left { (s, *b) } else { (*b, s) };
                    return cmp_num(op, f64::from(u8::from(x)), f64::from(u8::from(y)));
                }
                set.iter().any(|&n| {
                    let sv = self.string_value(n);
                    match other {
                        Val::Str(s) if eq_op => {
                            if set_left {
                                cmp_str(op, &sv, s)
                            } else {
                                cmp_str(op, s, &sv)
                            }
                        }
                        _ => {
                            let a = string_to_number(&sv);
                            let b = match other {
                                Val::Num(x) => *x,
                                Val::Str(s) => string_to_number(s),
                                _ => f64::NAN,
                            };
                            if set_left {
                                cmp_num(op, a, b)
                            } else {
                                cmp_num(op, b, a)
                            }
                        }
                    }
                })
            }
            _ if eq_op => {
                if matches!(l, Val::Bool(_)) || matches!(r, Val::Bool(_)) {
                    cmp_num(op, f64::from(u8::from(to_bool(l))), f64::from(u8::from(to_bool(r))))
                } else if matches!(l, Val::Num(_)) || matches!(r, Val::Num(_)) {
                    cmp_num(op, self.scalar_number(l), self.scalar_number(r))
                } else {
                    cmp_str(op, &self.scalar_string(l), &self.scalar_string(r))
                }
            }
            _ => cmp_num(op, self.scalar_number(l), self.scalar_number(r)),
        }
    }

    fn scalar_number(&self, v: &Val) -> f64 {
        match v {
            Val::Num(n) => *n,
            Val::Bool(b) => f64::from(u8::from(*b)),
            Val::Str(s) => string_to_number(s),
            Val::Nodes(_) => f64::NAN,
        }
    }

    fn scalar_string(&self, v: &Val) -> String {
        match v {
            Val::Str(s) => s.clone(),
            Val::Num(n) => number_to_string(*n),
            Val::Bool(b) => b.to_string(),
            Val::Nodes(_) => String::new(),
        }
    }

    // ----- core function library (XPath §4) ----------------------------------------

    fn call(&self, f: Func, args: &[Expr], ctx: Ctx) -> Result<Val, XPathError> {
        let arg = |i: usize| self.eval(&args[i], ctx);
        let str_arg = |i: usize| -> Result<String, XPathError> { Ok(self.string(arg(i)?)) };
        // Optional argument defaulting to the context node's string-value.
        let str_or_ctx = || -> Result<String, XPathError> {
            if args.is_empty() {
                Ok(self.string_value(ctx.node).into_owned())
            } else {
                str_arg(0)
            }
        };
        let node_arg = |what: &str| -> Result<Option<XN>, XPathError> {
            if args.is_empty() {
                return Ok(Some(ctx.node));
            }
            Ok(self.nodes(arg(0)?, what)?.first().copied())
        };
        Ok(match f {
            Func::Last => Val::Num(ctx.size as f64),
            Func::Position => Val::Num(ctx.pos as f64),
            Func::Count => Val::Num(self.nodes(arg(0)?, "count() needs a node-set")?.len() as f64),
            Func::Sum => {
                let nodes = self.nodes(arg(0)?, "sum() needs a node-set")?;
                // fold from +0 (`Iterator::sum` of nothing is -0.0).
                Val::Num(nodes.iter().fold(0.0, |acc, &n| acc + string_to_number(&self.string_value(n))))
            }
            Func::Id => Val::Nodes(self.id(arg(0)?, ctx.node)),
            Func::LocalName => {
                Val::Str(node_arg("local-name() needs a node-set")?.map(|n| self.name_of(n, false)).unwrap_or_default())
            }
            Func::Name => {
                Val::Str(node_arg("name() needs a node-set")?.map(|n| self.name_of(n, true)).unwrap_or_default())
            }
            Func::NamespaceUri => {
                let n = node_arg("namespace-uri() needs a node-set")?;
                let dom = self.dom;
                Val::Str(match n {
                    Some(XN::N(i)) => dom.n(i).element().map(|e| e.name.ns.to_string()).unwrap_or_default(),
                    Some(XN::A(e, k)) => {
                        dom.n(e).element().map(|el| el.attrs[k as usize].name.ns.to_string()).unwrap_or_default()
                    }
                    None => String::new(),
                })
            }
            Func::String => Val::Str(str_or_ctx()?),
            Func::Concat => {
                let mut s = String::new();
                for i in 0..args.len() {
                    s.push_str(&str_arg(i)?);
                }
                Val::Str(s)
            }
            Func::StartsWith => Val::Bool(str_arg(0)?.starts_with(&str_arg(1)?)),
            Func::Contains => Val::Bool(str_arg(0)?.contains(&str_arg(1)?)),
            Func::SubstringBefore => {
                let (s, p) = (str_arg(0)?, str_arg(1)?);
                Val::Str(s.find(&p).map(|i| s[..i].to_owned()).unwrap_or_default())
            }
            Func::SubstringAfter => {
                let (s, p) = (str_arg(0)?, str_arg(1)?);
                Val::Str(s.find(&p).map(|i| s[i + p.len()..].to_owned()).unwrap_or_default())
            }
            Func::Substring => {
                let s = str_arg(0)?;
                let start = round(self.number(arg(1)?));
                let end = if args.len() > 2 { start + round(self.number(arg(2)?)) } else { f64::INFINITY };
                // Characters at 1-based position p with start <= p < end;
                // NaN bounds select nothing.
                let out = s
                    .chars()
                    .enumerate()
                    .filter(|&(i, _)| {
                        let p = (i + 1) as f64;
                        p >= start && p < end
                    })
                    .map(|(_, c)| c)
                    .collect();
                Val::Str(out)
            }
            Func::StringLength => Val::Num(str_or_ctx()?.chars().count() as f64),
            Func::NormalizeSpace => Val::Str(normalize_space_str(&str_or_ctx()?)),
            Func::Translate => {
                let (s, from, to) = (str_arg(0)?, str_arg(1)?, str_arg(2)?);
                let from: Vec<char> = from.chars().collect();
                let to: Vec<char> = to.chars().collect();
                Val::Str(
                    s.chars()
                        .filter_map(|c| match from.iter().position(|&f| f == c) {
                            Some(k) => to.get(k).copied(),
                            None => Some(c),
                        })
                        .collect(),
                )
            }
            Func::Boolean => Val::Bool(to_bool(&arg(0)?)),
            Func::Not => Val::Bool(!to_bool(&arg(0)?)),
            Func::True => Val::Bool(true),
            Func::False => Val::Bool(false),
            Func::Lang => Val::Bool(self.lang(&str_arg(0)?, ctx.node)),
            Func::Number => Val::Num(if args.is_empty() {
                string_to_number(&self.string_value(ctx.node))
            } else {
                self.number(arg(0)?)
            }),
            Func::Floor => Val::Num(self.number(arg(0)?).floor()),
            Func::Ceiling => Val::Num(self.number(arg(0)?).ceil()),
            Func::Round => Val::Num(round(self.number(arg(0)?))),
        })
    }

    /// `id()`: whitespace-separated IDs (from every node's string-value for
    /// a node-set), looked up in the context node's tree (root included)
    /// in one pre-order pass; the first element per ID wins, as in
    /// `getElementById`.
    fn id(&self, v: Val, ctx: XN) -> Vec<XN> {
        let ids: Vec<String> = match v {
            Val::Nodes(n) => n.iter().map(|&n| self.string_value(n).into_owned()).collect(),
            v => vec![self.string(v)],
        };
        let mut wanted: FxHashSet<&str> =
            ids.iter().flat_map(|s| s.split(is_xml_space)).filter(|t| !t.is_empty()).collect();
        let owner = ctx.owner();
        let doc = self.dom.n(owner).owner_doc;
        let root = if doc != NIL { doc } else { self.dom.root_idx(owner) };
        let mut out = Vec::new();
        let mut cur = root;
        while cur != NIL && !wanted.is_empty() {
            if let Some(id) = self.dom.n(cur).element().and_then(|e| e.id()) {
                if wanted.remove(id) {
                    out.push(XN::N(cur));
                }
            }
            cur = self.dom.following_in(cur, root);
        }
        out
    }

    /// `name()` (qualified) / `local-name()` of elements, attributes and
    /// processing instructions; empty for other nodes.
    fn name_of(&self, n: XN, qualified: bool) -> String {
        let q = |prefix: Option<&markup5ever::Prefix>, local: &str| match prefix {
            Some(p) if qualified && !p.is_empty() => format!("{p}:{local}"),
            _ => local.to_owned(),
        };
        match n {
            XN::A(e, k) => self.dom.n(e).element().map_or(String::new(), |el| {
                let a = &el.attrs[k as usize];
                q(a.name.prefix.as_ref(), &a.name.local)
            }),
            XN::N(i) => match &self.dom.n(i).kind {
                NodeKind::Element(el) => q(el.name.prefix.as_ref(), &el.name.local),
                NodeKind::Attr(a) => q(a.name.prefix.as_ref(), &a.name.local),
                NodeKind::ProcessingInstruction(pi) => pi.target.to_string(),
                _ => String::new(),
            },
        }
    }

    /// `lang()`: nearest `xml:lang` on the context node or an ancestor.
    fn lang(&self, want: &str, ctx: XN) -> bool {
        let mut cur = ctx.owner();
        while cur != NIL {
            if let Some(el) = self.dom.n(cur).element() {
                let found = el.attrs.iter().find(|a| {
                    (a.name.ns == ns!(xml) && &*a.name.local == "lang")
                        || (a.name.ns.is_empty() && &*a.name.local == "xml:lang")
                });
                if let Some(a) = found {
                    let lang = a.value.to_ascii_lowercase();
                    let want = want.to_ascii_lowercase();
                    return lang == want || lang.strip_prefix(&want).is_some_and(|r| r.starts_with('-'));
                }
            }
            cur = self.dom.n(cur).parent;
        }
        false
    }
}

fn deepest_last(dom: &Dom, mut i: u32) -> u32 {
    loop {
        let l = dom.n(i).last_child;
        if l == NIL {
            return i;
        }
        i = l;
    }
}

fn cmp_str(op: CmpOp, a: &str, b: &str) -> bool {
    match op {
        CmpOp::Eq => a == b,
        CmpOp::Neq => a != b,
        _ => cmp_num(op, string_to_number(a), string_to_number(b)),
    }
}

/// IEEE comparisons give XPath's NaN semantics (NaN equals nothing).
fn cmp_num(op: CmpOp, a: f64, b: f64) -> bool {
    match op {
        CmpOp::Eq => a == b,
        CmpOp::Neq => a != b,
        CmpOp::Lt => a < b,
        CmpOp::Lte => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Gte => a >= b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_conversions() {
        assert_eq!(string_to_number(" 42 "), 42.0);
        assert_eq!(string_to_number("-1.5"), -1.5);
        assert_eq!(string_to_number(".5"), 0.5);
        assert_eq!(string_to_number("5."), 5.0);
        for bad in ["", "  ", "abc", "+1", "1e3", "Infinity", "0x10", "-", ".", "1 2"] {
            assert!(string_to_number(bad).is_nan(), "{bad:?}");
        }
        assert_eq!(number_to_string(5.0), "5");
        assert_eq!(number_to_string(-0.0), "0");
        assert_eq!(number_to_string(0.5), "0.5");
        assert_eq!(number_to_string(1e21), "1000000000000000000000");
        assert_eq!(number_to_string(1e-7), "0.0000001");
        assert_eq!(number_to_string(f64::NAN), "NaN");
        assert_eq!(number_to_string(f64::NEG_INFINITY), "-Infinity");
    }

    #[test]
    fn rounding() {
        assert_eq!(round(0.5), 1.0);
        assert_eq!(round(-0.5), 0.0);
        assert!(round(-0.5).is_sign_negative());
        assert_eq!(round(1.5), 2.0);
        assert_eq!(round(-1.5), -1.0);
        assert_eq!(round(2.4), 2.0);
        assert!(round(f64::NAN).is_nan());
        assert_eq!(round(f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn fast_plan_matches_general_eval_cold_and_warm_euler() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let html = r#"<!doctype html><html><body>
            <div id="app" data-testid="root-app">
                <table><tbody>
                    <tr class="row"><td class="cell" data-k="1">R1</td><td><span>Val 1</span><a href="/a">Link A</a></td><td></td><td><button data-testid="pay-1">  Pay   Now </button></td></tr>
                    <tr class="row"><td class="cell" data-k="2">R2</td><td><span>Val 2</span><a href="/b">Link B</a></td><td></td><td><button disabled>Disabled</button><input type="text" placeholder="Search"></td></tr>
                    <tr class="row"><td class="cell" data-k="3"></td><td><span>Val 3</span></td><td></td><td><span id="">empty-id</span></td></tr>
                </tbody></table>
                <svg id="s1"><rect id="r1"></rect></svg>
            </div>
        </body></html>"#;
        let dom_ref: crate::parse::DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = crate::parse::parse_document(&dom_ref, "http://test/", html);
        let dom = Rc::try_unwrap(dom_ref).ok().unwrap().into_inner();
        let app = dom.get_element_by_id(doc, "app").unwrap().unwrap();
        let btn = dom.nodes_with_testid(doc, "pay-1").unwrap()[0];

        let queries = [
            "//button",
            "//BUTTON",
            "//tr[td='R2']",
            "//tr['R2'=td]",
            "//tr[td='']",
            "//tr[button]",
            "//tr[td]",
            "//td[@data-k='2']",
            "//td[@data-k!='2']",
            "//*[@id='app']",
            "//*[@id='']",
            "//*[@data-testid='pay-1']",
            "//*[@data-testid]",
            "//button[not(@disabled)]",
            "//button[@data-testid='pay-1' and not(@disabled)]",
            "//button[@disabled or @data-testid='pay-1']",
            "//a[starts-with(@href, '/b')]",
            "//a[starts-with(@href, '')]",
            "//td[contains(@class, 'cell')]",
            "//td[contains(@nonexistent, '')]",
            "//button[normalize-space(.)='Pay Now']",
            "//button[normalize-space()='Pay Now']",
            "//button[contains(normalize-space(.), 'Pay Now')]",
            "//td[contains(., 'Val 2Link B')]",
            "//td[starts-with(., 'Val 1')]",
            "//td[.='Val 2Link B']",
            "//table//tr/td[@data-k='1']",
            "//div[@id='app']//button",
            "//div[@id='app']/table",
            "//tr/td/a",
            "(//button)[1]",
            "(//button)[2]",
            "(//button)[position()=2]",
            "(//tr[td='R2'])[1]",
            "//a | //button",
            "//button | //input",
            "//svg",
            ".//button",
            "//td[1]",
            "//td[2]",
            "//td[@class='cell'][1]",
            "//tr[2]",
            ".//td[1]",
            "ancestor::div[1]",
            "ancestor::div[@id='app'][1]",
            "ancestor::*",
            "ancestor-or-self::*",
            "ancestor-or-self::div[1]",
        ];

        for pass in 0..2 {
            if pass == 1 {
                // Warm EulerWalk on doc and re-verify every query matches general eval.
                let _ = dom.euler_walk(doc).unwrap();
            }
            for q in queries {
                let xp = super::super::XPathExpression::parse(q).unwrap();
                assert!(xp.fast.is_some(), "expected FastPlan for {q}");
                for ctx in [doc, app, btn] {
                    let fast_res = xp.evaluate(&dom, XPathNode::Node(ctx)).unwrap();
                    let slow_res = evaluate_limited(&dom, &xp.expr, None, q, XPathNode::Node(ctx), None).unwrap();
                    assert_eq!(fast_res, slow_res, "mismatch on pass {pass} query={q:?} ctx={ctx:?}");
                }
            }
        }
    }

    #[test]
    fn id_on_disconnected_node_searches_owner_document() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let dom_ref: crate::parse::DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = crate::parse::parse_document(&dom_ref, "http://test/", "<!doctype html><div id='target'></div>");
        let mut dom = dom_ref.borrow_mut();
        let target = dom.get_element_by_id(doc, "target").unwrap().unwrap();
        let detached = dom.create_element(doc, "span").unwrap();
        let xp = super::super::XPathExpression::parse("id('target') | .").unwrap();
        let res = xp.evaluate(&dom, XPathNode::Node(detached)).unwrap();
        assert_eq!(res, XPathValue::NodeSet(vec![XPathNode::Node(target), XPathNode::Node(detached)]));
    }
}
