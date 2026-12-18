//! The inspector's data: what an element is, where its boxes are, which rules style it and which
//! component and source line made it.
//!
//! How the data is obtained (the limits matter, so they are written down):
//! - Layers, box model, computed values and rectangles come from the page's own DOM and layout
//!   APIs, run as one read-only script on the browser thread per question (`Engine::query`, which
//!   paints pending changes first so the layout sync does not force a second full repaint).
//! - Matched rules are found by walking `document.styleSheets` and asking `element.matches` for
//!   each rule, not from Stylo's cascade: rules carry selector, declarations, stylesheet and rule
//!   index, but no specificity, and the user-agent sheet is not listed. A source file and line is
//!   known for a Vite dev stylesheet (`<style data-vite-dev-id="/abs/path.css">`) whose rule text
//!   is found in the file; generated CSS (Tailwind utilities, `@theme`) has a file but no line.
//! - Component source: React 19 dropped `_debugSource`; its fibers carry `_debugStack` (an `Error`
//!   made inside `jsxDEV`, whose frame is a line of the *transformed* module the dev server
//!   serves). Vite's transform leaves the original `{fileName, lineNumber, columnNumber}` as a
//!   literal argument of that call, so the module text is fetched from the dev server and the
//!   literal read back. Needs a React dev build served by Vite (or any server whose transform
//!   keeps that literal); nothing is added to the inspected app.
//!
//! Elements are named by a `path`: child-element indexes from the document element, which names
//! the same element in every frame of a route (as `engine::Hit::path`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::engine::FrameId;
use crate::host::FrameHost;

/// CSS px of the frame's viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Layer {
    pub path: Vec<u32>,
    pub depth: u32,
    pub tag: String,
    pub id: String,
    pub classes: String,
    /// The element's own first text, shortened.
    pub text: String,
    /// Children that are shown in the tree.
    pub children: u32,
    /// The React component this element is the outermost element of (nearest first when several
    /// components render it), when the page is a React dev build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    /// Where the element's JSX is written, when its stack can be resolved (React dev build).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// The raw stack of the element's JSX (`_debugStack`), resolved into `source` and dropped.
    #[serde(default, skip_serializing)]
    pub stack: Vec<String>,
    /// The stack of the component's own use (`<PlanCard ...>`), for a component root whose own
    /// stack JavaScriptCore dropped (proper tail calls): its JSX is then inferred, as `inspect` does.
    #[serde(default, skip_serializing)]
    pub component_stack: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sides {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BoxModel {
    /// Each box's rectangle, viewport CSS px: the margin box is the outermost.
    pub margin_box: Rect,
    pub border_box: Rect,
    pub padding_box: Rect,
    pub content_box: Rect,
    pub margin: Sides,
    pub border: Sides,
    pub padding: Sides,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Computed {
    pub group: String,
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
    /// Another declaration of the same property wins the cascade for this element (set by
    /// [`inspect`]; the declaration is struck through in the style panel).
    #[serde(default)]
    pub overridden: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rule {
    /// The selector of the rule that matched (one of a list), or `element.style`.
    pub selector: String,
    pub declarations: Vec<Declaration>,
    /// `author` or `inline`. The user-agent sheet is not listed.
    pub origin: String,
    /// The stylesheet: its file when it has one, else its URL, else `<style>` plus its index.
    pub sheet: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    /// Wrapping at-rules, outermost first (`@media (min-width: 768px)`, `@layer utilities`).
    pub at: Vec<String>,
    pub index: u32,
    /// `(ids, classes, types)` of the matching selector; `(0,0,0)` for the style attribute.
    pub specificity: (u32, u32, u32),
    /// Position in the cascade: stylesheet order, then rule order; later wins a tie. The style
    /// attribute is `u32::MAX`.
    pub order: u32,
    /// The `@layer` the rule is in, when it is in one.
    pub layer: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Source {
    pub file: String,
    pub line: u32,
    pub column: u32,
    /// The position was guessed (the first `<tag>` in the component's definition), not read from a stack.
    #[serde(default)]
    pub inferred: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ComponentInfo {
    /// Nearest first: `Button`, `Toolbar`, `App`.
    pub chain: Vec<String>,
    /// Where the element's JSX is written.
    pub source: Option<Source>,
    /// `source` was inferred (the first `<tag>` in the component's definition), not read from a
    /// stack: JavaScriptCore drops the frame of a component that ends in `return jsxDEV(...)`
    /// (proper tail calls), so its own element has no stack of its own.
    pub inferred: bool,
    /// Where each component of `chain` is used (parallel to `chain`).
    pub used_at: Vec<Option<Source>>,
    /// Why `source` is empty, in plain words (plain HTML pages: the element is made by a script).
    pub source_note: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Inspection {
    pub tag: String,
    pub id: String,
    pub classes: String,
    pub boxes: BoxModel,
    pub computed: Vec<Computed>,
    pub rules: Vec<Rule>,
    pub component: ComponentInfo,
    /// Frame scroll, to turn viewport rectangles into page ones.
    pub scroll: (f64, f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Guide {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    /// The distance in CSS px, as the label shows it.
    pub px: f64,
}

fn q<T: for<'de> Deserialize<'de>>(engine: &dyn FrameHost, frame: FrameId, script: String) -> Result<T, String> {
    let json = engine.query(frame, script)?;
    serde_json::from_str(&json).map_err(|e| format!("unexpected inspector answer ({e}): {}", &json[..json.len().min(200)]))
}

fn js<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// Resolves `path` (`p`) to `el`, or answers `null`.
const RESOLVE: &str = "let el=document.documentElement;for(const i of p){el=el&&el.children[i];}if(!el)return null;";

/// The element tree of the page (without `<head>`, scripts and styles), in document order.
pub fn layers(engine: &dyn FrameHost, frame: FrameId) -> Result<Vec<Layer>, String> {
    #[derive(Deserialize)]
    struct Raw {
        origin: String,
        layers: Vec<Layer>,
    }
    let raw: Raw = q(engine, frame, LAYERS_JS.to_string())?;
    // Elements of one JSX line share a stack: resolve each distinct one once (module texts are cached too).
    let mut seen: HashMap<Vec<String>, Option<Source>> = HashMap::new();
    let mut inferred: HashMap<(Vec<String>, String, String), Option<Source>> = HashMap::new();
    let mut out = raw.layers;
    for l in &mut out {
        let stack = std::mem::take(&mut l.stack);
        let cstack = std::mem::take(&mut l.component_stack);
        if !stack.is_empty() {
            l.source = seen.entry(stack).or_insert_with_key(|st| resolve_stack(&raw.origin, st)).clone();
        }
        if l.source.is_none() && !cstack.is_empty() {
            if let Some(name) = l.component.clone() {
                let origin = &raw.origin;
                l.source = inferred
                    .entry((cstack, name, l.tag.clone()))
                    .or_insert_with_key(|(st, name, tag)| {
                        let parent = resolve_stack_in(origin, st).map(|(_, url)| url)?;
                        let mut src = infer_host_source(origin, &parent, name, tag)?;
                        src.inferred = true;
                        Some(src)
                    })
                    .clone();
            }
        }
    }
    Ok(out)
}

/// Changes when the DOM or the styles of the frame do: refetch `layers` then.
pub fn generation(engine: &dyn FrameHost, frame: FrameId) -> Option<u64> {
    engine.generation(frame)
}

/// Rectangles of many elements in one call (`None` for a path that names nothing here).
pub fn rects(engine: &dyn FrameHost, frame: FrameId, paths: &[Vec<u32>]) -> Result<Vec<Option<Rect>>, String> {
    let script = format!(
        "(function(ps){{return ps.map(p=>{{{RESOLVE}const r=el.getBoundingClientRect();return {{x:r.x,y:r.y,w:r.width,h:r.height}}}})}})({})",
        js(&paths)
    );
    q(engine, frame, script)
}

/// The deepest elements wholly inside `rect` (viewport CSS px), for a drag selection.
pub fn nodes_in_rect(engine: &dyn FrameHost, frame: FrameId, rect: Rect) -> Result<Vec<Vec<u32>>, String> {
    q(engine, frame, format!("({NODES_IN_RECT_JS})({})", js(&rect)))
}

/// The content box of the element `path` names (the area its children lay out in).
pub fn content_box(engine: &dyn FrameHost, frame: FrameId, path: &[u32]) -> Result<Option<Rect>, String> {
    let script = format!(
        "(function(p){{{RESOLVE}const cs=getComputedStyle(el),r=el.getBoundingClientRect(),n=k=>parseFloat(cs.getPropertyValue(k))||0;const l=n('border-left-width')+n('padding-left'),t=n('border-top-width')+n('padding-top');return {{x:r.x+l,y:r.y+t,w:r.width-l-n('border-right-width')-n('padding-right'),h:r.height-t-n('border-bottom-width')-n('padding-bottom')}}}})({})",
        js(&path)
    );
    q(engine, frame, script)
}

/// Box model, computed values, matched rules and component source of the element `path` names.
/// `root` (the workspace folder) only makes paths relative for display; absolute paths do not need it.
pub fn inspect(engine: &dyn FrameHost, frame: FrameId, path: &[u32]) -> Result<Inspection, String> {
    #[derive(Deserialize)]
    struct Raw {
        tag: String,
        id: String,
        classes: String,
        boxes: BoxModel,
        computed: Vec<Computed>,
        rules: Vec<RawRule>,
        scroll: (f64, f64),
        origin: String,
        chain: Vec<RawComponent>,
        host: Vec<String>,
        #[serde(default)]
        href: String,
        #[serde(default)]
        text: String,
    }
    #[derive(Deserialize)]
    struct RawRule {
        #[serde(flatten)]
        rule: RuleFields,
        text: String,
        sheet_id: Option<String>,
        #[serde(default)]
        order: u32,
    }
    #[derive(Deserialize)]
    struct RuleFields {
        selector: String,
        declarations: Vec<Declaration>,
        origin: String,
        sheet: String,
        at: Vec<String>,
        index: u32,
    }
    #[derive(Deserialize)]
    struct RawComponent {
        name: String,
        stack: Vec<String>,
    }
    let raw: Option<Raw> = q(engine, frame, format!("(function(p){{{RESOLVE}{INSPECT_JS}}})({})", js(&path)))?;
    let raw = raw.ok_or("the element is not in this frame")?;
    let mut rules = Vec::new();
    for r in raw.rules {
        let (file, line) = locate_rule(r.sheet_id.as_deref().or(Some(r.rule.sheet.as_str()).filter(|n| n.starts_with("http://")).filter(|_| r.sheet_id.is_none())), &r.rule.selector, &r.text);
        let inline = r.rule.origin == "inline";
        let spec = if inline { (0, 0, 0) } else { selector_specificity(&r.rule.selector) };
        let layer = r.rule.at.iter().rev().find_map(|a| a.strip_prefix("@layer ").map(str::to_string));
        rules.push(Rule { selector: r.rule.selector, declarations: r.rule.declarations, origin: r.rule.origin, sheet: r.rule.sheet, file, line, at: r.rule.at, index: r.rule.index, specificity: spec, order: if inline { u32::MAX } else { r.order }, layer });
    }
    mark_overridden(&mut rules);
    let resolve = |stack: &[String]| resolve_stack(&raw.origin, stack);
    let mut component = ComponentInfo {
        chain: raw.chain.iter().map(|c| c.name.clone()).collect(),
        source: resolve(&raw.host),
        inferred: false,
        used_at: raw.chain.iter().map(|c| resolve(&c.stack)).collect(),
        source_note: None,
    };
    if component.source.is_none() {
        if let Some(first) = raw.chain.first() {
            let parent = resolve_stack_in(&raw.origin, &first.stack).map(|(_, url)| url);
            component.source = parent.and_then(|u| infer_host_source(&raw.origin, &u, &first.name, &raw.tag));
            component.inferred = component.source.is_some();
            if let Some(s) = component.source.as_mut() {
                s.inferred = true;
            }
        }
    }
    if component.source.is_none() && raw.chain.is_empty() {
        match html_source(&raw.href, path, &raw.tag, &raw.id, &raw.classes, &raw.text) {
            Ok(src) => component.source = Some(src),
            Err(why) => component.source_note = Some(why),
        }
    }
    Ok(Inspection { tag: raw.tag, id: raw.id, classes: raw.classes, boxes: raw.boxes, computed: raw.computed, rules, component, scroll: raw.scroll })
}

/// Specificity of the selector a rule matched with (one of a list when it is a list: the most
/// specific of the parts, as the browser takes it for a given element it matched).
fn selector_specificity(selector: &str) -> (u32, u32, u32) {
    crate::writeback::css_src::split_list(selector).iter().map(|s| crate::writeback::css_src::specificity_of(s)).max().unwrap_or((0, 0, 0))
}

/// Marks, per property, every declaration but the cascade's winner as overridden: importance,
/// then layer (an unlayered rule beats a layered one, a later layer beats an earlier one; reversed
/// for `!important`), then the style attribute, specificity and order. Shorthands are compared
/// with themselves only (`padding` against `padding`, not against `padding-left`).
pub fn mark_overridden(rules: &mut [Rule]) {
    // Layers rank by the first rule that is in them.
    let mut layers: Vec<(String, u32)> = Vec::new();
    for r in rules.iter() {
        if let Some(l) = &r.layer {
            match layers.iter_mut().find(|x| x.0 == *l) {
                Some(x) => x.1 = x.1.min(r.order),
                None => layers.push((l.clone(), r.order)),
            }
        }
    }
    layers.sort_by_key(|x| x.1);
    let total = layers.len() as u32 + 1;
    let key = |r: &Rule, important: bool| -> (u8, u32, u8, (u32, u32, u32), u32) {
        let rank = r.layer.as_ref().and_then(|l| layers.iter().position(|x| x.0 == *l)).map(|i| i as u32);
        let layer = match (important, rank) {
            (false, None) => total,
            (false, Some(i)) => i,
            (true, None) => 0,
            (true, Some(i)) => total - i,
        };
        let inline = u8::from(r.origin == "inline");
        // For normal declarations the style attribute outranks every layer; for `!important` it also does.
        if inline == 1 {
            (u8::from(important), u32::MAX, 1, r.specificity, r.order)
        } else {
            (u8::from(important), layer, 0, r.specificity, r.order)
        }
    };
    let mut best: HashMap<String, (usize, usize, (u8, u32, u8, (u32, u32, u32), u32))> = HashMap::new();
    for (ri, r) in rules.iter().enumerate() {
        for (di, d) in r.declarations.iter().enumerate() {
            let k = key(r, d.important);
            let e = best.entry(d.name.clone()).or_insert((ri, di, k));
            if k > e.2 {
                *e = (ri, di, k);
            }
        }
    }
    for (ri, r) in rules.iter_mut().enumerate() {
        for (di, d) in r.declarations.iter_mut().enumerate() {
            d.overridden = best.get(&d.name).is_some_and(|b| (b.0, b.1) != (ri, di));
        }
    }
}

// MARK: Plain HTML source

/// The `.html` source position of the element `path` names, found by parsing the page's own
/// file (read from disk for `file:` pages, from the server otherwise) with a spans-preserving
/// parser and matching by DOM path, id, classes and text. A dev server's injected scripts are
/// taken out first so the positions are the file's. `Err` says why the element has no source.
pub fn html_source(href: &str, path: &[u32], tag: &str, id: &str, classes: &str, text: &str) -> Result<Source, String> {
    let (served, file) = if let Some(f) = href.strip_prefix("file://") {
        let f = f.split(['?', '#']).next().unwrap_or(f);
        (std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?, f.to_string())
    } else if let Some(rest) = href.strip_prefix("http://") {
        let url_path = rest.split_once('/').map_or("/", |(_, p)| p);
        let url_path = format!("/{}", url_path.split(['?', '#']).next().unwrap_or(""));
        let text = fetch_fresh(href.split(['#']).next().unwrap_or(href)).ok_or("the page's HTML could not be fetched from the server")?;
        let file = if url_path.ends_with('/') { format!("{}index.html", url_path.trim_start_matches('/')) } else { url_path.trim_start_matches('/').to_string() };
        (text, file)
    } else {
        return Err("this page is not served over http or from a file".into());
    };
    let clean = strip_injected(&served);
    let doc = crate::writeback::html_src::Doc::parse(&clean);
    let cls: Vec<String> = classes.split_whitespace().map(str::to_string).collect();
    match doc.locate(path, tag, id, &cls, text, None) {
        Ok(n) => {
            let (line, column) = doc.line_col(doc.nodes[n].open.0);
            Ok(Source { file, line, column, inferred: false })
        }
        Err(_) => Err(format!("this <{tag}> is not in the page's HTML file: a script creates it")),
    }
}

/// Removes what a dev server adds to the page it serves (`/@vite/client`, the React refresh
/// preamble), with the line it sits on when it is alone there.
pub fn strip_injected(html: &str) -> String {
    let mut out = html.to_string();
    let mut from = 0;
    while let Some(i) = out[from..].find("<script") {
        let start = from + i;
        let Some(end_rel) = out[start..].find("</script>") else { break };
        let end = start + end_rel + "</script>".len();
        let block = &out[start..end];
        let injected = block.contains("/@vite/client") || block.contains("/@react-refresh") || block.contains("__vite_plugin_react_preamble_installed__");
        if injected {
            let ls = out[..start].rfind('\n').map_or(0, |p| p + 1);
            let own_line = out[ls..start].trim().is_empty() && out[end..].split('\n').next().is_some_and(|r| r.trim().is_empty());
            let (s, mut e) = if own_line { (ls, (out[end..].find('\n').map_or(out.len(), |p| end + p + 1))) } else { (start, end) };
            // Vite leaves an empty line after the script it prepends to the head.
            if own_line && out[e..].starts_with('\n') {
                e += 1;
            }
            out.replace_range(s..e, "");
            from = s;
        } else {
            from = end;
        }
    }
    out
}

/// Spacing guides between the box of `selected` and the box of `other`; with no `other`, from
/// `selected` to its parent's content box. Pure geometry on rectangles of one frame.
pub fn spacing(selected: Rect, other: Option<Rect>, parent_content: Option<Rect>) -> Vec<Guide> {
    let mut out = Vec::new();
    let g = |x1, y1, x2, y2, px: f64| Guide { x1, y1, x2, y2, px };
    let Some(o) = other else {
        if let Some(p) = parent_content {
            insets(&mut out, selected, p);
        }
        return out;
    };
    let inside = |a: Rect, b: Rect| a.x >= b.x - 0.5 && a.y >= b.y - 0.5 && a.right() <= b.right() + 0.5 && a.bottom() <= b.bottom() + 0.5;
    if inside(selected, o) {
        insets(&mut out, selected, o);
        return out;
    }
    if inside(o, selected) {
        insets(&mut out, o, selected);
        return out;
    }
    // Horizontal: the gap between the facing vertical edges, drawn on the middle of the overlap
    // of the two vertical ranges (or of the gap between them when they do not overlap).
    let (y_lo, y_hi) = (selected.y.max(o.y), selected.bottom().min(o.bottom()));
    let ym = if y_hi > y_lo { (y_lo + y_hi) / 2.0 } else { (selected.y + selected.bottom() + o.y + o.bottom()) / 4.0 };
    if selected.right() <= o.x {
        out.push(g(selected.right(), ym, o.x, ym, o.x - selected.right()));
    } else if o.right() <= selected.x {
        out.push(g(o.right(), ym, selected.x, ym, selected.x - o.right()));
    }
    let (x_lo, x_hi) = (selected.x.max(o.x), selected.right().min(o.right()));
    let xm = if x_hi > x_lo { (x_lo + x_hi) / 2.0 } else { (selected.x + selected.right() + o.x + o.right()) / 4.0 };
    if selected.bottom() <= o.y {
        out.push(g(xm, selected.bottom(), xm, o.y, o.y - selected.bottom()));
    } else if o.bottom() <= selected.y {
        out.push(g(xm, o.bottom(), xm, selected.y, selected.y - o.bottom()));
    }
    // Boxes that overlap in both directions: the distances between their edges.
    if out.is_empty() {
        let (l, r) = (selected.x.min(o.x), selected.x.max(o.x));
        let (t, b) = (selected.y.min(o.y), selected.y.max(o.y));
        let ymid = (y_lo + y_hi) / 2.0;
        let xmid = (x_lo + x_hi) / 2.0;
        if r > l {
            out.push(g(l, ymid, r, ymid, r - l));
        }
        if b > t {
            out.push(g(xmid, t, xmid, b, b - t));
        }
        let (rr, ll) = (selected.right().max(o.right()), selected.right().min(o.right()));
        if rr > ll {
            out.push(g(ll, ymid, rr, ymid, rr - ll));
        }
        let (bb, tt) = (selected.bottom().max(o.bottom()), selected.bottom().min(o.bottom()));
        if bb > tt {
            out.push(g(xmid, tt, xmid, bb, bb - tt));
        }
    }
    out
}

/// The four distances from `inner` to the edges of `outer`.
fn insets(out: &mut Vec<Guide>, inner: Rect, outer: Rect) {
    let (xm, ym) = ((inner.x + inner.right()) / 2.0, (inner.y + inner.bottom()) / 2.0);
    let mut push = |x1, y1, x2, y2, px: f64| {
        if px > 0.0 {
            out.push(Guide { x1, y1, x2, y2, px });
        }
    };
    push(xm, outer.y, xm, inner.y, inner.y - outer.y);
    push(inner.right(), ym, outer.right(), ym, outer.right() - inner.right());
    push(xm, inner.bottom(), xm, outer.bottom(), outer.bottom() - inner.bottom());
    push(outer.x, ym, inner.x, ym, inner.x - outer.x);
}

// MARK: Source lookup

/// File and line of a rule of a Vite dev stylesheet: the line of the first place in the file
/// where the selector is written. `None` for generated CSS or an unreadable file.
fn locate_rule(sheet_file: Option<&str>, selector: &str, rule_text: &str) -> (Option<String>, Option<u32>) {
    // A stylesheet linked from a plain page: its URL is fetched and its path (relative to the
    // site) is the file the adapter resolves against the project.
    if let Some(url) = sheet_file.filter(|f| f.starts_with("http://")) {
        let rel = url.splitn(4, '/').nth(3).unwrap_or("").split(['?', '#']).next().unwrap_or("").to_string();
        let line = fetch_fresh(url).and_then(|t| line_of_rule(&t, selector, rule_text));
        return (Some(rel), line);
    }
    let Some(file) = sheet_file.filter(|f| f.starts_with('/')) else { return (sheet_file.map(str::to_owned), None) };
    let line = std::fs::read_to_string(file).ok().and_then(|text| line_of_rule(&text, selector, rule_text));
    (Some(file.to_owned()), line)
}

/// The 1-based line where `selector` opens a rule in `css` (a selector written as in the source,
/// or as the engine prints it: whitespace folded). Declarations narrow it down when the same
/// selector opens several rules.
pub fn line_of_rule(css: &str, selector: &str, rule_text: &str) -> Option<u32> {
    let want = fold(selector);
    if want.is_empty() {
        return None;
    }
    // Every `{` that follows `want` on a line start or after `,`, `}`, `{` or `;` is a candidate.
    let mut candidates = Vec::new();
    let mut from = 0;
    while let Some(i) = css[from..].find('{') {
        let open = from + i;
        let head_start = css[..open].rfind(['}', '{', ';']).map_or(0, |p| p + 1);
        let head = fold(&css[head_start..open]);
        let hit = head == want || head.split(',').any(|s| s.trim() == want) || head.ends_with(&format!(" {want}")) && !head.contains('@');
        if hit {
            let first_decl = rule_text.split('{').nth(1).and_then(|b| b.split(';').next()).map(|d| fold(d.trim_end_matches('}'))).unwrap_or_default();
            let close = css[open..].find('}').map_or(css.len(), |c| open + c);
            let body = fold(&css[open + 1..close]);
            let narrows = !first_decl.is_empty() && body.contains(&first_decl);
            let lead = css[head_start..open].len() - css[head_start..open].trim_start().len();
            let line = 1 + css[..head_start + lead].matches('\n').count() as u32;
            candidates.push((narrows, line));
        }
        from = open + 1;
    }
    candidates.iter().find(|c| c.0).or(candidates.first()).map(|c| c.1)
}

fn fold(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").replace(" ,", ",").replace(", ", ",")
}

/// The first stack frame that is not React's or a dependency's, mapped back to the line the JSX
/// was written on.
fn resolve_stack(origin: &str, stack: &[String]) -> Option<Source> {
    resolve_stack_in(origin, stack).map(|(s, _)| s)
}

/// As `resolve_stack`, with the URL of the module the frame is in.
fn resolve_stack_in(origin: &str, stack: &[String]) -> Option<(Source, String)> {
    for frame in stack {
        let Some((url, line, col)) = parse_frame(frame) else { continue };
        if url.contains("/node_modules/") || url.contains("/@react-refresh") || url.contains("/@vite/") {
            continue;
        }
        let full = if url.starts_with("http") { url.clone() } else { format!("{origin}{url}") };
        let text = fetch(&full)?;
        return strict_call_at(&text, line.saturating_sub(1).max(1), col)
            .or_else(|| strict_call_at(&text, line, col))
            .or_else(|| original_position(&text, line, col))
            .map(|s| (s, full));
    }
    None
}

/// The JSX of an element `<tag>` made by the component `name`, when no stack names it: find the
/// import of `name` in the module that renders it (`parent_url`), then the first `jsxDEV("tag"`
/// after the component's definition.
fn infer_host_source(origin: &str, parent_url: &str, name: &str, tag: &str) -> Option<Source> {
    let parent = fetch(parent_url)?;
    // A component defined in the module that uses it has no import: its definition is right there.
    let (_, text) = match import_of(&parent, name) {
        Some(from) => find_definition(origin, &join_url(origin, parent_url, &from)?, name, 0)?,
        None => find_definition(origin, parent_url, name, 0)?,
    };
    let def = [format!("function {name}("), format!("const {name} = "), format!("const {name}=")].iter().filter_map(|n| text.find(n.as_str())).min()?;
    let call = [format!("jsxDEV(\"{tag}\""), format!("jsx(\"{tag}\""), format!("jsxs(\"{tag}\"")].iter().filter_map(|n| text[def..].find(n.as_str())).min()? + def;
    let open = call + text[call..].find('(')?;
    source_of_call(&text, open)
}

/// The module that defines `name`, following `export … from` barrels.
fn find_definition(origin: &str, url: &str, name: &str, depth: u32) -> Option<(String, String)> {
    let text = fetch(url)?;
    if text.contains(&format!("function {name}(")) || text.contains(&format!("const {name} = ")) {
        return Some((url.to_owned(), text));
    }
    if depth >= 4 {
        return None;
    }
    let mut from = 0;
    while let Some(i) = text[from..].find("export ") {
        let start = from + i;
        let line_end = text[start..].find(['\n', ';']).map_or(text.len(), |e| start + e);
        let line = &text[start..line_end];
        if let Some(f) = line.find(" from \"") {
            let clause = &line[..f];
            let spec = line[f + 7..].trim_end_matches(['"', ';', ' ']);
            let names_it = clause.starts_with("export *") || clause.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|w| w == name);
            if names_it {
                if let Some(next) = join_url(origin, url, spec) {
                    if let Some(found) = find_definition(origin, &next, name, depth + 1) {
                        return Some(found);
                    }
                }
            }
        }
        from = start + 7;
    }
    None
}

/// `spec` as the dev server would serve it, relative to the module at `base`.
fn join_url(origin: &str, base: &str, spec: &str) -> Option<String> {
    if spec.starts_with("http") {
        return Some(spec.to_owned());
    }
    if spec.starts_with('/') {
        return Some(format!("{origin}{spec}"));
    }
    if !spec.starts_with('.') {
        return None;
    }
    let base_path = base.strip_prefix(origin)?.split('?').next()?;
    let mut parts: Vec<&str> = base_path.split('/').collect();
    parts.pop();
    for seg in spec.split('/') {
        match seg {
            "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    Some(format!("{origin}{}", parts.join("/")))
}

/// The module specifier `name` is imported from (`import { name } from "…"`, `import name from "…"`).
pub fn import_of(text: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = text[from..].find("import ") {
        let start = from + i;
        let Some(end) = text[start..].find(" from \"") else { break };
        let clause = &text[start + 7..start + end];
        let words: Vec<&str> = clause.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).collect();
        if clause.len() < 200 && words.contains(&name) {
            let q = start + end + " from \"".len();
            return text[q..].find('"').map(|e| text[q..q + e].to_owned());
        }
        from = start + 7;
    }
    None
}

/// `name@url:line:col`, `at name (url:line:col)` or `url:line:col`.
pub fn parse_frame(frame: &str) -> Option<(String, u32, u32)> {
    let f = frame.trim();
    let loc = if let Some(open) = f.rfind('(') { f[open + 1..].trim_end_matches(')') } else if let Some(at) = f.find('@') { &f[at + 1..] } else { f.strip_prefix("at ").unwrap_or(f) };
    let mut it = loc.rsplitn(3, ':');
    let col = it.next()?.parse().ok()?;
    let line = it.next()?.parse().ok()?;
    let url = it.next()?.to_owned();
    Some((url, line, col))
}

/// The 0-based byte offset of `line`:`col` (1-based, columns in characters) in `text`.
fn offset_of(text: &str, line: u32, col: u32) -> Option<usize> {
    let mut offset = 0;
    for (i, l) in text.split_inclusive('\n').enumerate() {
        if i + 1 == line as usize {
            return Some(offset + l.char_indices().nth(col.saturating_sub(1) as usize).map_or(l.len(), |(b, _)| b));
        }
        offset += l.len();
    }
    None
}

/// The call whose callee (`jsxDEV`, `_jsxDEV`, `jsx`, `jsxs`) ends exactly at `line`:`col`, which is
/// where JavaScriptCore puts a call's frame. JavaScriptCore as embedded here numbers the lines of a
/// served module one too high, so the caller also tries `line - 1`; an exact callee match keeps
/// that from picking the wrong element.
fn strict_call_at(text: &str, line: u32, col: u32) -> Option<Source> {
    let at = offset_of(text, line, col)?;
    // The frame names the callee's last character, or the open paren after it.
    for open in [at + 1, at] {
        let callee = text.get(..open)?;
        if text[open..].starts_with('(') && ["jsxDEV", "jsxs", "jsx"].iter().any(|n| callee.ends_with(n)) {
            let mut src = source_of_call(text, open)?;
            // The literal's line is the position in the file the JSX transform saw, which a
            // plugin that runs first (Vite 6 + plugin-react 4) has already moved. The module's own
            // source map says where the element really is.
            let callee_len = ["jsxDEV", "jsxs", "jsx"].iter().find(|n| callee.ends_with(*n)).map_or(0, |n| n.len());
            if let Some((l, c)) = mapped_position(text, open - callee_len) {
                src.line = l;
                src.column = c;
            }
            return Some(src);
        }
    }
    None
}

/// Where byte `offset` of a served module came from, by the module's inline source map
/// (`//# sourceMappingURL=data:...;base64,...`). 1-based line and column.
fn mapped_position(text: &str, offset: usize) -> Option<(u32, u32)> {
    let tag = "//# sourceMappingURL=data:application/json;base64,";
    let b64 = text[text.rfind(tag)? + tag.len()..].lines().next()?.trim();
    let json: serde_json::Value = serde_json::from_slice(&base64_decode(b64)?).ok()?;
    let mappings = json.get("mappings")?.as_str()?;
    let gen_line = text[..offset].matches('\n').count();
    let gen_col = text[..offset].rsplit('\n').next()?.chars().count() as i64;
    let (mut src_line, mut src_col) = (0i64, 0i64);
    let mut found = None;
    for (li, line) in mappings.split(';').enumerate() {
        let mut col = 0i64;
        for seg in line.split(',').filter(|s| !s.is_empty()) {
            let v = vlq(seg)?;
            col += *v.first()?;
            if v.len() >= 4 {
                src_line += v[2];
                src_col += v[3];
                if li == gen_line && col <= gen_col {
                    found = Some((src_line, src_col));
                }
            }
        }
        if li >= gen_line {
            break;
        }
    }
    found.map(|(l, c)| (l as u32 + 1, c as u32 + 1))
}

/// The numbers of one source-map segment (base64 variable-length quantities).
fn vlq(seg: &str) -> Option<Vec<i64>> {
    let (mut out, mut value, mut shift) = (Vec::new(), 0i64, 0u32);
    for ch in seg.bytes() {
        let d = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as i64;
        value |= (d & 31) << shift;
        if d & 32 != 0 {
            shift += 5;
        } else {
            out.push(if value & 1 == 1 { -(value >> 1) } else { value >> 1 });
            value = 0;
            shift = 0;
        }
    }
    Some(out)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for ch in s.bytes().take_while(|c| *c != b'=') {
        let d = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | d;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The `{fileName, lineNumber, columnNumber}` of the `jsxDEV(` call a frame of `text` points at.
/// The frame's own position is inside the call (JSC names the call's callee or its open paren);
/// the call's source object is its last argument, so nested elements are skipped by matching
/// parentheses.
pub fn original_position(text: &str, line: u32, col: u32) -> Option<Source> {
    let mut offset = 0;
    for (i, l) in text.split_inclusive('\n').enumerate() {
        if i + 1 == line as usize {
            offset += l.char_indices().nth(col.saturating_sub(1) as usize).map_or(l.len(), |(b, _)| b);
            break;
        }
        offset += l.len();
    }
    // The `jsxDEV(` call nearest to `offset` (the frame names the call's callee or its paren).
    let lo = text.floor_char_boundary(offset.saturating_sub(40));
    let hi = text.ceil_char_boundary((offset + 40).min(text.len()));
    let slice = &text[lo..hi];
    let mut best: Option<(usize, usize)> = None;
    for name in ["jsxDEV(", "jsxs(", "jsx("] {
        for (i, _) in slice.match_indices(name) {
            let open = lo + i + name.len() - 1;
            let d = open.abs_diff(offset).min((lo + i).abs_diff(offset));
            if best.is_none_or(|b| d < b.0) {
                best = Some((d, open));
            }
        }
    }
    source_of_call(text, best?.1)
}

/// The original position written into the `jsxDEV(` call whose `(` is at `open`.
fn source_of_call(text: &str, open: usize) -> Option<Source> {
    let bytes = text.as_bytes();
    let (mut depth, mut i, mut last): (usize, usize, Option<usize>) = (0, open, None);
    let (mut in_str, mut esc) = (None::<u8>, false);
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == q {
                in_str = None;
            }
        } else {
            match c {
                b'"' | b'\'' | b'`' => in_str = Some(c),
                b'(' | b'{' | b'[' => depth += 1,
                b')' | b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b'l' if depth == 2 && text[i..].starts_with("lineNumber:") => last = Some(i),
                _ => {}
            }
        }
        i += 1;
    }
    let at = last?;
    let tail = &text[at..];
    let num = |key: &str| -> Option<u32> {
        let i = tail.find(key)? + key.len();
        let digits: String = tail[i..].trim_start().chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let line = num("lineNumber:")?;
    let column = num("columnNumber:")?;
    // `fileName: _jsxFileName` names a variable the module sets once at its top; esbuild's
    // dev runtime writes `fileName: "/abs/App.tsx"` inline just before `lineNumber`.
    let inline = text[at.saturating_sub(400)..at].rfind("fileName: \"").map(|p| {
        let s = at.saturating_sub(400) + p + "fileName: \"".len();
        text[s..].find('"').map(|e| text[s..s + e].to_owned())
    });
    let file = match inline.flatten() {
        Some(f) => f,
        None => text.find("_jsxFileName = \"").and_then(|p| {
            let s = p + "_jsxFileName = \"".len();
            text[s..].find('"').map(|e| text[s..s + e].to_owned())
        })?,
    };
    Some(Source { file, line, column, inferred: false })
}

fn fetch(url: &str) -> Option<String> {
    static CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    if let Some(t) = CACHE.lock().ok()?.as_ref().and_then(|c| c.get(url)) {
        return Some(t.clone());
    }
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    let mut s = TcpStream::connect(&addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: {host}\r\nAccept: */*\r\nConnection: close\r\n\r\n").ok()?;
    let mut body = Vec::new();
    s.read_to_end(&mut body).ok()?;
    let at = body.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let text = String::from_utf8_lossy(&body[at..]).into_owned();
    // The dev server's text of a module only changes with its file: keep a few.
    let mut c = CACHE.lock().ok()?;
    let map = c.get_or_insert_with(HashMap::new);
    if map.len() > 64 {
        map.clear();
    }
    map.insert(url.to_owned(), text.clone());
    Some(text)
}

/// A fetch that never uses the cache (a page's HTML changes with every Save).
fn fetch_fresh(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    let mut s = TcpStream::connect(&addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: {host}\r\nAccept: text/html\r\nConnection: close\r\n\r\n").ok()?;
    let mut body = Vec::new();
    s.read_to_end(&mut body).ok()?;
    let at = body.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    Some(String::from_utf8_lossy(&body[at..]).into_owned())
}

/// Where the editor opens: `vscode://file/<abs path>:<line>:<column>`.
pub fn editor_url(file: &str, line: u32, column: u32) -> String {
    let encoded: String = file.bytes().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("vscode://file{encoded}:{line}:{column}")
}

const LAYERS_JS: &str = r#"(function(){
const skip={HEAD:1,SCRIPT:1,STYLE:1,LINK:1,META:1,TITLE:1,NOSCRIPT:1,TEMPLATE:1,BASE:1};
const out=[];
function text(el){for(const n of el.childNodes){if(n.nodeType===3){const t=n.data.replace(/\s+/g,' ').trim();if(t)return t.length>40?t.slice(0,40)+'…':t;}}return '';}
function shown(el){return [...el.children].filter(c=>!skip[c.tagName]);}
let fkey=null;
// React dev builds: the component an element is the outermost element of, and the stack of its JSX.
function react(el){
  try{
    if(!fkey||!el[fkey])return null;
    const f=el[fkey];
    const lines=x=>{const d=x&&x._debugStack;const u=d&&(d.stack||String(d));return u?String(u).split('\n').filter(Boolean).slice(0,12):[];};
    const stack=lines(f);
    let g=f.return,component=null,cstack=[],n=0;
    while(g&&n<40){n++;
      if(g.tag===5||g.tag===3||g.tag===26||g.tag===27)break;
      const ty=g.type;
      if(typeof ty==='function'||(ty&&typeof ty==='object'&&(ty.render||ty.type))){
        const fn=typeof ty==='function'?ty:(ty.render||ty.type);
        const name=ty.displayName||fn&&fn.displayName||fn&&fn.name||'';
        if(name){component=name;cstack=lines(g);break;}
      }
      g=g.return;
    }
    return {component,stack,cstack};
  }catch(e){return null;}
}
function walk(el,path,depth){
  if(out.length>=5000)return;
  const kids=shown(el);
  if(!fkey){const k=Object.keys(el).find(k=>k.startsWith('__reactFiber$'));if(k)fkey=k;}
  const r=fkey?react(el):null;
  out.push({path,depth,tag:el.tagName.toLowerCase(),id:el.id||'',classes:typeof el.className==='string'?el.className:(el.getAttribute('class')||''),text:text(el),children:kids.length,component:r&&r.component||null,stack:r?r.stack:[],component_stack:r?r.cstack:[]});
  const all=el.children;
  for(let i=0;i<all.length;i++){const c=all[i];if(skip[c.tagName])continue;walk(c,path.concat(i),depth+1);}
}
const root=document.documentElement;
for(let i=0;i<root.children.length;i++){const c=root.children[i];if(c.tagName==='BODY')walk(c,[i],0);}
return {origin:location.origin,layers:out};
})()"#;

const NODES_IN_RECT_JS: &str = r#"function(r){
const skip={HEAD:1,SCRIPT:1,STYLE:1,LINK:1,META:1,TITLE:1,NOSCRIPT:1,TEMPLATE:1,BASE:1};
const inside=[];const set=new Set();
function walk(el,path){
  const b=el.getBoundingClientRect();
  if(b.width>0&&b.height>0&&b.x>=r.x-0.5&&b.y>=r.y-0.5&&b.x+b.width<=r.x+r.w+0.5&&b.y+b.height<=r.y+r.h+0.5&&el.tagName!=='BODY'&&el.tagName!=='HTML'){inside.push([el,path]);set.add(el);}
  const all=el.children;
  for(let i=0;i<all.length&&inside.length<2000;i++){if(!skip[all[i].tagName])walk(all[i],path.concat(i));}
}
const root=document.documentElement;
for(let i=0;i<root.children.length;i++){if(root.children[i].tagName==='BODY')walk(root.children[i],[i]);}
// Deepest: drop an element that has another selected element below it.
const parents=new Set();
for(const [el] of inside){let a=el.parentElement;while(a){if(set.has(a))parents.add(a);a=a.parentElement;}}
return inside.filter(([el])=>!parents.has(el)).map(([,p])=>p).slice(0,500);
}"#;

const INSPECT_JS: &str = r#"
const cs=getComputedStyle(el);
const px=v=>{const n=parseFloat(v);return isNaN(n)?0:n;};
const side=(pre,post)=>({top:px(cs.getPropertyValue(pre+'-top'+post)),right:px(cs.getPropertyValue(pre+'-right'+post)),bottom:px(cs.getPropertyValue(pre+'-bottom'+post)),left:px(cs.getPropertyValue(pre+'-left'+post))});
const m=side('margin',''),b=side('border','-width'),pd=side('padding','');
const r=el.getBoundingClientRect();
const bb={x:r.x,y:r.y,w:r.width,h:r.height};
const pb={x:bb.x+b.left,y:bb.y+b.top,w:bb.w-b.left-b.right,h:bb.h-b.top-b.bottom};
const cb={x:pb.x+pd.left,y:pb.y+pd.top,w:pb.w-pd.left-pd.right,h:pb.h-pd.top-pd.bottom};
const mb={x:bb.x-m.left,y:bb.y-m.top,w:bb.w+m.left+m.right,h:bb.h+m.top+m.bottom};
const groups=[
 ['Layout',['display','position','top','right','bottom','left','z-index','float','overflow','flex-direction','flex-wrap','justify-content','align-items','align-self','gap','row-gap','column-gap','flex-grow','flex-shrink','flex-basis','grid-template-columns','grid-template-rows']],
 ['Size',['width','height','min-width','min-height','max-width','max-height','box-sizing']],
 ['Spacing',['margin-top','margin-right','margin-bottom','margin-left','padding-top','padding-right','padding-bottom','padding-left']],
 ['Typography',['font-family','font-size','font-weight','font-style','line-height','letter-spacing','text-align','text-transform','text-decoration-line','white-space']],
 ['Colour',['color','background-color','background-image','opacity']],
 ['Border',['border-top-width','border-top-style','border-top-color','border-top-left-radius','border-top-right-radius','border-bottom-left-radius','border-bottom-right-radius','outline-style']],
 ['Effects',['box-shadow','filter','backdrop-filter','transform','transition','cursor','visibility']],
];
const computed=[];
for(const [g,names] of groups)for(const n of names){const v=cs.getPropertyValue(n);if(v!==''&&v!==undefined)computed.push({group:g,name:n,value:v});}
// Matched rules.
const rules=[];
const sheets=[...document.styleSheets];
function sheetName(s,i){const o=s.ownerNode;const dev=o&&o.getAttribute&&o.getAttribute('data-vite-dev-id');if(dev)return dev;if(s.href)return s.href;return '<style> #'+i;}
function declsOf(st){const d=[];for(let k=0;k<st.length;k++){const n=st[k];d.push({name:n,value:st.getPropertyValue(n),important:st.getPropertyPriority(n)==='important'});}return d;}
function splitSel(t){const out=[];let d=0,cur='';for(const c of t){if(c==='('||c==='[')d++;else if(c===')'||c===']')d--;if(c===','&&d===0){out.push(cur);cur='';}else cur+=c;}out.push(cur);return out.map(s=>s.trim()).filter(Boolean);}
function matchSel(sel){try{if(el.matches(sel))return true;}catch(e){}return false;}
function walkRules(list,sheet,sname,sid,at,counter){
  for(const rule of list){
    counter.i++;
    if(rule.selectorText!==undefined&&rule.style){
      const sels=splitSel(rule.selectorText).filter(matchSel);
      if(sels.length)rules.push({selector:sels.join(', '),declarations:declsOf(rule.style),origin:'author',sheet:sname,sheet_id:sid,at:at.slice(),index:counter.i,order:counter.base+counter.i,text:rule.cssText||''});
    }
    if(rule.cssRules&&rule.cssRules.length){
      let label=null;
      if(rule.media){try{if(!matchMedia(rule.media.mediaText).matches){continue;}}catch(e){}label='@media '+rule.media.mediaText;}
      else if(rule.conditionText!==undefined&&rule.constructor&&/Supports/.test(rule.constructor.name)){label='@supports '+rule.conditionText;}
      else if(rule.name!==undefined&&/Layer/.test(rule.constructor&&rule.constructor.name||'')){label='@layer '+rule.name;}
      else if(rule.selectorText===undefined){label=(rule.cssText||'').split('{')[0].trim()||null;}
      if(label)at.push(label);
      walkRules(rule.cssRules,sheet,sname,sid,at,counter);
      if(label)at.pop();
    }
  }
}
sheets.forEach((s,i)=>{let list;try{list=s.cssRules;}catch(e){return;}if(!list)return;
  const o=s.ownerNode;const dev=o&&o.getAttribute&&o.getAttribute('data-vite-dev-id');
  walkRules(list,s,sheetName(s,i),dev||null,[],{i:0,base:i*100000});});
rules.reverse();
const inline=el.getAttribute('style');
if(inline&&el.style&&el.style.length)rules.unshift({selector:'element.style',declarations:declsOf(el.style),origin:'inline',sheet:'style attribute',sheet_id:null,at:[],index:0,text:''});
// Component chain from React's fibers.
let chain=[],host=[];
try{
  const key=Object.keys(el).find(k=>k.startsWith('__reactFiber$'));
  if(key){
    const stackOf=f=>{const s=f&&f._debugStack;const t=s&&(s.stack||String(s));return t?String(t).split('\n').filter(Boolean):[];};
    let f=el[key];
    host=stackOf(f);
    let g=f._debugOwner||f.return;
    const seen=new Set();
    while(g&&chain.length<12&&!seen.has(g)){
      seen.add(g);
      const t=g.type;
      if(typeof t==='function'||(t&&typeof t==='object'&&(t.render||t.type))){
        const fn=typeof t==='function'?t:(t.render||t.type);
        const name=(t.displayName||fn&&fn.displayName||fn&&fn.name||'')||'Anonymous';
        chain.push({name,stack:stackOf(g)});
      }
      g=g._debugOwner||g.return;
    }
  }
}catch(e){}
return {tag:el.tagName.toLowerCase(),id:el.id||'',classes:typeof el.className==='string'?el.className:(el.getAttribute('class')||''),
  boxes:{margin_box:mb,border_box:bb,padding_box:pb,content_box:cb,margin:m,border:b,padding:pd},
  computed,rules,scroll:[window.scrollX||0,window.scrollY||0],origin:location.origin,chain,host,href:location.href,text:[...el.childNodes].filter(n=>n.nodeType===3).map(n=>n.data).join('').replace(/\s+/g,' ').trim()};
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_server_injections_are_taken_out() {
        let served = "<head>\n  <script type=\"module\" src=\"/@vite/client\"></script>\n\n  <meta charset=\"utf-8\">\n</head>\n<body><script type=\"module\" src=\"/main.js\"></script></body>\n";
        assert_eq!(strip_injected(served), "<head>\n  <meta charset=\"utf-8\">\n</head>\n<body><script type=\"module\" src=\"/main.js\"></script></body>\n");
    }

    fn rule(selector: &str, decls: &[(&str, bool)], spec: (u32, u32, u32), order: u32, layer: Option<&str>, inline: bool) -> Rule {
        Rule { selector: selector.into(), declarations: decls.iter().map(|(n, i)| Declaration { name: (*n).into(), value: "1".into(), important: *i, overridden: false }).collect(), origin: if inline { "inline" } else { "author" }.into(), sheet: "s".into(), file: None, line: None, at: vec![], index: 0, specificity: spec, order: if inline { u32::MAX } else { order }, layer: layer.map(str::to_string) }
    }

    #[test]
    fn the_cascade_marks_what_loses() {
        // Specificity beats order; the style attribute beats both; `!important` beats the attribute;
        // an unlayered rule beats a layered one whatever its specificity.
        let mut rules = vec![
            rule("el", &[("color", false)], (0, 0, 0), 0, None, true),
            rule("#a", &[("color", false), ("margin", false)], (1, 0, 0), 5, None, false),
            rule(".a", &[("color", true), ("margin", false)], (0, 1, 0), 9, None, false),
            rule("#b", &[("margin", false), ("top", false)], (1, 0, 0), 12, Some("ui"), false),
            rule("p", &[("top", false)], (0, 0, 1), 3, None, false),
        ];
        mark_overridden(&mut rules);
        let o = |r: usize, d: usize| rules[r].declarations[d].overridden;
        assert!(o(0, 0) && o(1, 0) && !o(2, 0), "important wins colour");
        // margin: `#a` (1,0,0) beats `.a` (0,1,0), and the layered `#b` loses to both.
        assert!(!o(1, 1) && o(2, 1) && o(3, 0));
        // top: unlayered `p` beats layered `#b`.
        assert!(o(3, 1) && !o(4, 0));
    }

    #[test]
    fn frames_parse() {
        assert_eq!(parse_frame("jsxDEV@http://h:5301/src/a.tsx?t=1:12:34"), Some(("http://h:5301/src/a.tsx?t=1".into(), 12, 34)));
        assert_eq!(parse_frame("    at App (http://h/src/a.tsx:3:4)"), Some(("http://h/src/a.tsx".into(), 3, 4)));
    }

    #[test]
    fn rule_lines() {
        let css = "a { color: red }\n\n.btn:hover,\n.btn:focus {\n  color: blue;\n}\n.btn {\n  color: green;\n}\n@media (x) {\n  .btn { color: pink }\n}\n";
        assert_eq!(line_of_rule(css, ".btn", ".btn { color: green; }"), Some(7));
        assert_eq!(line_of_rule(css, ".btn", ".btn { color: pink; }"), Some(11));
        assert_eq!(line_of_rule(css, ".btn:focus", ""), Some(3));
        assert_eq!(line_of_rule(css, ".nope", ""), None);
    }

    #[test]
    fn spacing_guides() {
        let a = Rect { x: 10.0, y: 10.0, w: 50.0, h: 20.0 };
        let b = Rect { x: 100.0, y: 15.0, w: 30.0, h: 40.0 };
        let g = spacing(a, Some(b), None);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].px, 40.0);
        let parent = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let g = spacing(a, None, Some(parent));
        assert_eq!(g.iter().map(|g| g.px).collect::<Vec<_>>(), vec![10.0, 140.0, 70.0, 10.0]);
    }

    #[test]
    fn editor_links() {
        assert_eq!(editor_url("/Users/a b/x.tsx", 3, 9), "vscode://file/Users/a%20b/x.tsx:3:9");
    }

    #[test]
    fn jsx_position_from_transformed_module() {
        let text = "var _jsxFileName = \"/p/main.tsx\";\nx(_jsxDEV(App, {\n\tbar: _jsxDEV(TopBar, {}, void 0, false, {\n\t\tfileName: _jsxFileName,\n\t\tlineNumber: 10,\n\t\tcolumnNumber: 15\n\t}, this)\n}, void 0, false, {\n\tfileName: _jsxFileName,\n\tlineNumber: 9,\n\tcolumnNumber: 5\n}, this));\n";
        // The outer call (line 2, at `_jsxDEV(`) and the inner (line 3).
        assert_eq!(original_position(text, 2, 4), Some(Source { file: "/p/main.tsx".into(), line: 9, column: 5, inferred: false }));
        assert_eq!(original_position(text, 3, 9), Some(Source { file: "/p/main.tsx".into(), line: 10, column: 15, inferred: false }));
    }
}
