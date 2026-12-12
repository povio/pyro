//! Structure editing on the canvas: drop targets for drag and drop, and the step from a gesture
//! (paths of elements, an index) to [`EditIntent`]s.
//!
//! Drop targets: [`DragSession::begin`] reads the geometry of every container of the frame once,
//! in a single script (one layout, never per pointer move: a layout query before a paint forces
//! a full repaint). [`DragSession::at`] then answers any pointer position from that snapshot, in
//! Rust, in well under a millisecond: which container, at which child index, and where to draw
//! the indicator. The container's own layout decides how the index is found:
//! - flex: the main axis from `flex-direction` (row, column, and their reverses; `direction: rtl`
//!   flips a row), wrapped containers pick the line by the cross axis first, then the gap between
//!   the line's children nearest to the pointer along the main axis; reversed axes mirror the gaps;
//! - grid: the cell under the pointer from the computed tracks (`grid-template-*`, gaps; tracks
//!   are read from the children when the template is not in pixels), an occupied cell inserts
//!   before or after its content by the pointer's side, an empty cell is highlighted and the index
//!   is the first child in a later cell, in `grid-auto-flow` order;
//! - block flow: vertical gaps; inline flow: horizontal gaps per line box.
//!
//! Coordinates are page coordinates (viewport plus scroll) in CSS px. The index of a `Move` is
//! the position after the dragged element left its old place; `before` names the sibling that
//! follows (what write-back anchors on when the DOM children and the JSX children do not line up).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::edit::{EditIntent, NodeSpec, Target};
use crate::engine::FrameId;
use crate::host::FrameHost;
use crate::inspect::Source;

// ───────────────────────────── geometry snapshot ─────────────────────────────

#[derive(Clone, Debug, Deserialize)]
struct RawChild {
    i: u32,
    r: [f64; 4],
    d: String,
    /// Out of flow (absolute, fixed, or `display: none`).
    o: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct RawContainer {
    p: Vec<u32>,
    t: String,
    r: [f64; 4],
    d: String,
    fd: String,
    fw: String,
    gc: String,
    gr: String,
    gx: f64,
    gy: f64,
    gaf: String,
    /// Padding plus border, top right bottom left.
    pad: [f64; 4],
    rtl: bool,
    /// Has text of its own.
    #[serde(default)]
    tx: bool,
    /// What a locator needs of the container: id, classes, `data-pyro-src` of it or its nearest
    /// ancestor, its own text.
    #[serde(default)]
    id: String,
    #[serde(default)]
    cl: Vec<String>,
    #[serde(default)]
    ds: Option<String>,
    #[serde(default)]
    tt: String,
    c: Vec<RawChild>,
}

/// The script that reads the snapshot: `[containers]`, one entry per element that can hold
/// children.
pub const GEOMETRY_JS: &str = r#"(function(){
const out=[],sx=window.scrollX||0,sy=window.scrollY||0;
const leaf=new Set(['SCRIPT','STYLE','HEAD','META','LINK','TITLE','NOSCRIPT','TEMPLATE','IMG','INPUT','BR','HR','TEXTAREA','SELECT','VIDEO','AUDIO','CANVAS','IFRAME','OPTION','OBJECT','EMBED']);
const px=v=>{const n=parseFloat(v);return isNaN(n)?0:n;};
function rect(e){const r=e.getBoundingClientRect();return [r.left+sx,r.top+sy,r.width,r.height];}
function walk(e,path){
  if(out.length>6000)return;
  const cs=getComputedStyle(e);
  if(cs.display==='none')return;
  const ent={p:path,t:e.tagName.toLowerCase(),r:rect(e),d:cs.display,fd:cs.flexDirection,fw:cs.flexWrap,gc:cs.gridTemplateColumns,gr:cs.gridTemplateRows,
    gx:px(cs.columnGap),gy:px(cs.rowGap),gaf:cs.gridAutoFlow,
    pad:[px(cs.paddingTop)+px(cs.borderTopWidth),px(cs.paddingRight)+px(cs.borderRightWidth),px(cs.paddingBottom)+px(cs.borderBottomWidth),px(cs.paddingLeft)+px(cs.borderLeftWidth)],
    rtl:cs.direction==='rtl',tx:[...e.childNodes].some(n=>n.nodeType===3&&n.data.trim()!==''),id:e.id||'',cl:[...e.classList],ds:(function(){const s=e.closest('[data-pyro-preview]')?{getAttribute:()=>'pyro-preview'}:e.closest('[data-pyro-src]');return s?s.getAttribute('data-pyro-src'):null})(),tt:[...e.childNodes].filter(n=>n.nodeType===3).map(n=>n.data).join('').replace(/\s+/g,' ').trim(),c:[]};
  const kids=e.children;
  for(let i=0;i<kids.length;i++){
    const k=kids[i],kc=getComputedStyle(k);
    ent.c.push({i:i,r:rect(k),d:kc.display,o:kc.display==='none'||kc.position==='absolute'||kc.position==='fixed'});
  }
  out.push(ent);
  for(let i=0;i<kids.length;i++){
    const k=kids[i];
    if(leaf.has(k.tagName)||k.namespaceURI!=='http://www.w3.org/1999/xhtml')continue;
    walk(k,path.concat(i));
  }
}
const b=document.body;if(!b)return [];
const bi=[...document.documentElement.children].indexOf(b);
walk(b,[bi]);
return out;
})()"#;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn from(r: [f64; 4]) -> Rect {
        Rect { x: r[0], y: r[1], w: r[2], h: r[3] }
    }
    fn right(&self) -> f64 {
        self.x + self.w
    }
    fn bottom(&self) -> f64 {
        self.y + self.h
    }
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndicatorKind {
    /// A thin line between two siblings.
    Line,
    /// The whole empty container or empty grid cell.
    Highlight,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Indicator {
    pub kind: IndicatorKind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Where a drop would go.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DropTarget {
    /// The container's path (child indexes from `<html>`).
    pub parent: Vec<u32>,
    /// The index among the container's child elements (for a move: after the dragged element left).
    pub index: u32,
    /// The sibling that follows the dropped node, when there is one.
    pub before: Option<Vec<u32>>,
    pub indicator: Indicator,
    /// `flex-row`, `flex-column`, `flex-row-reverse`, `grid`, `block`, `inline`, `empty`.
    pub layout: String,
    /// Why write-back would refuse this place (the drop still previews); None when it can be written.
    pub preview_only: Option<String>,
}

#[derive(Clone, Debug)]
enum Layout {
    Flex { row: bool, reverse: bool, wrap: bool },
    Grid,
    Block,
    Inline { rtl: bool },
}

#[derive(Clone, Debug)]
struct Flow {
    dom: u32,
    r: Rect,
}

struct Container {
    path: Vec<u32>,
    /// The locator write-back's drop check names the container by (no source: see `DragSession::sources`).
    target: Target,
    tag: String,
    rect: Rect,
    content: Rect,
    layout: Layout,
    cols: Vec<f64>,
    rows: Vec<f64>,
    gap: (f64, f64),
    col_major: bool,
    kids: Vec<Flow>,
    /// DOM children including out-of-flow ones.
    total: u32,
    has_text: bool,
}

fn tracks(spec: &str) -> Option<Vec<f64>> {
    let v: Vec<f64> = spec.split_whitespace().map(|t| t.strip_suffix("px").and_then(|n| n.parse::<f64>().ok())).collect::<Option<Vec<_>>>()?;
    (!v.is_empty()).then_some(v)
}

fn distinct(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<f64> = vec![];
    for x in v {
        if out.last().is_none_or(|l| x - l > 1.0) {
            out.push(x);
        }
    }
    out
}

impl Container {
    fn from(raw: RawContainer) -> Container {
        let rect = Rect::from(raw.r);
        let content = Rect { x: rect.x + raw.pad[3], y: rect.y + raw.pad[0], w: (rect.w - raw.pad[1] - raw.pad[3]).max(0.0), h: (rect.h - raw.pad[0] - raw.pad[2]).max(0.0) };
        let kids: Vec<Flow> = raw.c.iter().filter(|c| !c.o).map(|c| Flow { dom: c.i, r: Rect::from(c.r) }).collect();
        let inline_level = |d: &str| d.starts_with("inline") || d == "contents" && false;
        let layout = if raw.d.contains("flex") {
            let row = raw.fd.starts_with("row") || raw.fd.is_empty();
            let rev = raw.fd.ends_with("reverse") ^ (raw.rtl && row);
            Layout::Flex { row, reverse: rev, wrap: raw.fw.starts_with("wrap") }
        } else if raw.d.contains("grid") {
            Layout::Grid
        } else if raw.d.starts_with("inline") || (!kids.is_empty() && raw.c.iter().filter(|c| !c.o).all(|c| inline_level(&c.d))) {
            Layout::Inline { rtl: raw.rtl }
        } else {
            Layout::Block
        };
        let mut cols = tracks(&raw.gc).unwrap_or_default();
        let mut rows = tracks(&raw.gr).unwrap_or_default();
        let mut col_starts = vec![];
        let mut row_starts = vec![];
        if matches!(layout, Layout::Grid) {
            if cols.is_empty() {
                let xs = distinct(kids.iter().map(|k| k.r.x).collect());
                col_starts = xs.clone();
                cols = xs.iter().enumerate().map(|(i, x)| xs.get(i + 1).map_or_else(|| kids.iter().filter(|k| (k.r.x - x).abs() < 1.0).map(|k| k.r.w).fold(0.0, f64::max), |n| n - x - raw.gx)).collect();
            }
            if rows.is_empty() {
                let ys = distinct(kids.iter().map(|k| k.r.y).collect());
                row_starts = ys.clone();
                rows = ys.iter().enumerate().map(|(i, y)| ys.get(i + 1).map_or_else(|| kids.iter().filter(|k| (k.r.y - y).abs() < 1.0).map(|k| k.r.h).fold(0.0, f64::max), |n| n - y - raw.gy)).collect();
            }
        }
        let _ = (col_starts, row_starts);
        Container { target: Target { path: raw.p.clone(), tag: raw.t.clone(), id: raw.id, classes: raw.cl, data_src: raw.ds, source: None, text: raw.tt }, path: raw.p, tag: raw.t, rect, content, layout, cols, rows, gap: (raw.gx, raw.gy), col_major: raw.gaf.starts_with("column"), kids, total: raw.c.len() as u32, has_text: raw.tx }
    }

    /// The container's own box as a fraction of what a pointer must be inside to pick it.
    fn is_text_leaf(&self) -> bool {
        self.total == 0 && (self.has_text || matches!(self.tag.as_str(), "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "button" | "label" | "a" | "li" | "td" | "th" | "dt" | "dd" | "legend"))
    }

    /// Track start offsets (page coordinates) along x and y.
    fn grid_lines(&self) -> (Vec<(f64, f64)>, Vec<(f64, f64)>) {
        let line = |sizes: &[f64], origin: f64, gap: f64| {
            let mut at = origin;
            sizes
                .iter()
                .map(|s| {
                    let t = (at, at + s);
                    at += s + gap;
                    t
                })
                .collect::<Vec<_>>()
        };
        // Tracks start where the first child starts when there are children (alignment can shift the grid).
        let ox = self.kids.iter().map(|k| k.r.x).fold(f64::INFINITY, f64::min);
        let oy = self.kids.iter().map(|k| k.r.y).fold(f64::INFINITY, f64::min);
        let ox = if ox.is_finite() { ox.min(self.content.x + self.content.w) } else { self.content.x };
        let oy = if oy.is_finite() { oy } else { self.content.y };
        (line(&self.cols, ox.max(self.content.x.min(ox)), self.gap.0), line(&self.rows, oy, self.gap.1))
    }
}

// ───────────────────────────── the drag ─────────────────────────────

/// The snapshot of one frame, taken at drag start.
pub struct DragSession {
    containers: Vec<Container>,
    /// The element being moved (None: a new node from the palette).
    dragged: Option<Vec<u32>>,
    verdicts: HashMap<Vec<u32>, Option<String>>,
    /// Component sources the inspector found, by element path: they ride along in the locators.
    sources: HashMap<Vec<u32>, Source>,
    /// Pick the nearest container write-back accepts instead of marking the refused one.
    pub skip_refused: bool,
}

impl DragSession {
    /// Reads the geometry (one script, one layout). `dragged`: the path of the element being moved.
    pub fn begin(engine: &dyn FrameHost, frame: FrameId, dragged: Option<Vec<u32>>) -> Result<DragSession, String> {
        let json = engine.query(frame, GEOMETRY_JS.to_string())?;
        DragSession::from_json(&json, dragged)
    }

    pub fn from_json(json: &str, dragged: Option<Vec<u32>>) -> Result<DragSession, String> {
        let raw: Vec<RawContainer> = serde_json::from_str(json).map_err(|e| format!("unexpected geometry ({e})"))?;
        Ok(DragSession { containers: raw.into_iter().map(Container::from).collect(), dragged, verdicts: HashMap::new(), sources: HashMap::new(), skip_refused: false })
    }

    /// What the inspector knows of where elements are written (an ancestor's source helps the
    /// drop check find the container). Earlier verdicts are dropped.
    pub fn set_sources(&mut self, sources: HashMap<Vec<u32>, Source>) {
        self.sources = sources;
        self.verdicts.clear();
    }

    pub fn containers(&self) -> usize {
        self.containers.len()
    }

    fn inside_dragged(&self, path: &[u32]) -> bool {
        self.dragged.as_ref().is_some_and(|d| path.starts_with(d))
    }

    /// The drop target under the pointer (page coordinates). `check` answers why write-back would
    /// refuse a container (None: fine); answers are kept per container for the whole drag.
    pub fn at(&mut self, x: f64, y: f64, check: &mut dyn FnMut(&[u32]) -> Option<String>) -> Option<DropTarget> {
        self.at_target(x, y, &mut |t| check(&t.path))
    }

    /// As [`DragSession::at`], the check gets the container's locator (tag, id, classes, source).
    pub fn at_target(&mut self, x: f64, y: f64, check: &mut dyn FnMut(&Target) -> Option<String>) -> Option<DropTarget> {
        // Candidates that contain the pointer, deepest first.
        let mut cands: Vec<usize> = (0..self.containers.len()).filter(|&i| {
            let c = &self.containers[i];
            c.rect.contains(x, y) && !self.inside_dragged(&c.path) && !c.is_text_leaf()
        }).collect();
        cands.sort_by_key(|&i| std::cmp::Reverse(self.containers[i].path.len()));
        let min_depth = cands.last().map(|&i| self.containers[i].path.len());
        for &i in &cands {
            let c = &self.containers[i];
            // Near the border of a nested container the pointer means "beside it", in its parent.
            let edge = (c.rect.w / 4.0).min(c.rect.h / 4.0).min(6.0);
            let nested = Some(c.path.len()) != min_depth;
            if nested && (x < c.rect.x + edge || x > c.rect.right() - edge || y < c.rect.y + edge || y > c.rect.bottom() - edge) {
                continue;
            }
            let verdict = match self.verdicts.get(&c.path) {
                Some(v) => v.clone(),
                None => {
                    let mut t = c.target.clone();
                    t.source = self.sources.get(&c.path).cloned();
                    let v = check(&t);
                    self.verdicts.insert(c.path.clone(), v.clone());
                    v
                }
            };
            if verdict.is_some() && self.skip_refused && nested {
                continue;
            }
            let mut t = self.resolve(c, x, y)?;
            t.preview_only = verdict;
            return Some(t);
        }
        None
    }

    fn resolve(&self, c: &Container, x: f64, y: f64) -> Option<DropTarget> {
        // The children the drop is placed among: in flow, and not the dragged element.
        let own = self.dragged.as_ref().filter(|d| d.len() == c.path.len() + 1 && d.starts_with(&c.path)).map(|d| d[c.path.len()]);
        let kids: Vec<&Flow> = c.kids.iter().filter(|k| Some(k.dom) != own).collect();
        let adjust = |dom_index: u32| -> u32 { own.map_or(dom_index, |o| if o < dom_index { dom_index - 1 } else { dom_index }) };
        let finish = |dom_index: Option<u32>, indicator: Indicator, layout: &str| -> DropTarget {
            let (index, before) = match dom_index {
                Some(j) => (adjust(j), Some({
                    let mut p = c.path.clone();
                    p.push(j);
                    p
                })),
                None => (c.total - own.map_or(0, |_| 1), None),
            };
            DropTarget { parent: c.path.clone(), index, before, indicator, layout: layout.into(), preview_only: None }
        };
        if kids.is_empty() {
            let r = c.content;
            return Some(finish(None, Indicator { kind: IndicatorKind::Highlight, x: r.x, y: r.y, w: r.w.max(8.0), h: r.h.max(8.0) }, "empty"));
        }
        match &c.layout {
            Layout::Flex { row, reverse, wrap } => {
                let name = format!("flex-{}{}", if *row { "row" } else { "column" }, if *reverse { "-reverse" } else { "" });
                let (idx, ind) = lines_gap(&kids, *row, *reverse, *wrap, x, y);
                Some(finish(idx, ind, &name))
            }
            Layout::Inline { rtl } => {
                let (idx, ind) = lines_gap(&kids, true, *rtl, true, x, y);
                Some(finish(idx, ind, "inline"))
            }
            Layout::Block => {
                let gaps = gaps_along(&kids, false, false);
                let (best, pos) = gaps.iter().enumerate().map(|(i, g)| (i, *g)).min_by(|a, b| (a.1 - y).abs().partial_cmp(&(b.1 - y).abs()).unwrap_or(std::cmp::Ordering::Equal))?;
                let ind = Indicator { kind: IndicatorKind::Line, x: c.content.x, y: pos - 1.0, w: c.content.w.max(1.0), h: 2.0 };
                Some(finish(kids.get(best).map(|k| k.dom), ind, "block"))
            }
            Layout::Grid => self.resolve_grid(c, &kids, x, y, &finish),
        }
    }

    fn resolve_grid(&self, c: &Container, kids: &[&Flow], x: f64, y: f64, finish: &dyn Fn(Option<u32>, Indicator, &str) -> DropTarget) -> Option<DropTarget> {
        let (cols, rows) = c.grid_lines();
        if cols.is_empty() || rows.is_empty() {
            return None;
        }
        let at = |lines: &[(f64, f64)], v: f64| -> usize {
            lines.iter().position(|(_, e)| v <= *e + 1e-6 || false).unwrap_or(lines.len() - 1)
        };
        // Between tracks the gap belongs to the track before it.
        let (pc, pr) = (at(&cols, x), at(&rows, y));
        let cell_of = |k: &Flow| (at(&rows, k.r.y + k.r.h / 2.0), at(&cols, k.r.x + k.r.w / 2.0));
        let n_cols = cols.len();
        let n_rows = rows.len();
        let ordinal = |r: usize, cc: usize| if c.col_major { cc * n_rows + r } else { r * n_cols + cc };
        let target = ordinal(pr, pc);
        let cell_rect = Rect { x: cols[pc].0, y: rows[pr].0, w: cols[pc].1 - cols[pc].0, h: rows[pr].1 - rows[pr].0 };
        let in_cell: Vec<&&Flow> = kids.iter().filter(|k| cell_of(k) == (pr, pc)).collect();
        if let (Some(first), Some(last)) = (in_cell.first(), in_cell.last()) {
            // Before or after the cell's content, by the side of the pointer along the flow.
            let (mid, before_side) = if c.col_major { (cell_rect.y + cell_rect.h / 2.0, y < cell_rect.y + cell_rect.h / 2.0) } else { (cell_rect.x + cell_rect.w / 2.0, x < cell_rect.x + cell_rect.w / 2.0) };
            let _ = mid;
            let (idx, pos) = if before_side { (Some(first.dom), if c.col_major { cell_rect.y } else { cell_rect.x }) } else { (kids.iter().find(|k| k.dom > last.dom).map(|k| k.dom), if c.col_major { cell_rect.bottom() } else { cell_rect.right() }) };
            let ind = if c.col_major { Indicator { kind: IndicatorKind::Line, x: cell_rect.x, y: pos - 1.0, w: cell_rect.w, h: 2.0 } } else { Indicator { kind: IndicatorKind::Line, x: pos - 1.0, y: cell_rect.y, w: 2.0, h: cell_rect.h } };
            return Some(finish(idx, ind, "grid"));
        }
        // An empty cell: the first child in a later cell.
        let next = kids.iter().find(|k| {
            let (r, cc) = cell_of(k);
            ordinal(r, cc) > target
        });
        Some(finish(next.map(|k| k.dom), Indicator { kind: IndicatorKind::Highlight, x: cell_rect.x, y: cell_rect.y, w: cell_rect.w, h: cell_rect.h }, "grid"))
    }
}

/// Positions of the `n + 1` gaps of `kids` (in DOM order) along one axis.
fn gaps_along(kids: &[&Flow], horizontal: bool, reverse: bool) -> Vec<f64> {
    let (start, end): (Box<dyn Fn(&Flow) -> f64>, Box<dyn Fn(&Flow) -> f64>) = if horizontal { (Box::new(|k: &Flow| k.r.x), Box::new(|k: &Flow| k.r.right())) } else { (Box::new(|k: &Flow| k.r.y), Box::new(|k: &Flow| k.r.bottom())) };
    let n = kids.len();
    (0..=n)
        .map(|i| {
            if !reverse {
                match i {
                    0 => start(kids[0]),
                    i if i == n => end(kids[n - 1]),
                    i => (end(kids[i - 1]) + start(kids[i])) / 2.0,
                }
            } else {
                match i {
                    0 => end(kids[0]),
                    i if i == n => start(kids[n - 1]),
                    i => (start(kids[i - 1]) + end(kids[i])) / 2.0,
                }
            }
        })
        .collect()
}

/// A flex or inline container: the line by the cross axis, then the nearest gap on the main axis.
fn lines_gap(kids: &[&Flow], row: bool, reverse: bool, wrap: bool, x: f64, y: f64) -> (Option<u32>, Indicator) {
    let (main, cross) = if row { (x, y) } else { (y, x) };
    let cross_range = |k: &Flow| if row { (k.r.y, k.r.bottom()) } else { (k.r.x, k.r.right()) };
    // Group into lines in DOM order: a child that starts after the line's cross extent opens a new one.
    let mut lines: Vec<Vec<&Flow>> = vec![];
    for k in kids {
        let (s, _) = cross_range(k);
        match lines.last_mut() {
            Some(l) if !wrap || s < l.iter().map(|k| cross_range(k).1).fold(f64::NEG_INFINITY, f64::max) - 1.0 && s >= l.iter().map(|k| cross_range(k).0).fold(f64::INFINITY, f64::min) - 1.0 || !wrap => l.push(k),
            _ => lines.push(vec![k]),
        }
    }
    // The line nearest to the pointer across.
    let extent = |l: &Vec<&Flow>| (l.iter().map(|k| cross_range(k).0).fold(f64::INFINITY, f64::min), l.iter().map(|k| cross_range(k).1).fold(f64::NEG_INFINITY, f64::max));
    let dist = |l: &Vec<&Flow>| {
        let (a, b) = extent(l);
        if cross < a { a - cross } else if cross > b { cross - b } else { 0.0 }
    };
    let li = (0..lines.len()).min_by(|&a, &b| dist(&lines[a]).partial_cmp(&dist(&lines[b])).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or(0);
    let line = &lines[li];
    let (c0, c1) = extent(line);
    let owned: Vec<&Flow> = line.to_vec();
    let gaps = gaps_along(&owned, row, reverse);
    let gi = (0..gaps.len()).min_by(|&a, &b| (gaps[a] - main).abs().partial_cmp(&(gaps[b] - main).abs()).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or(0);
    let pos = gaps[gi];
    let idx = if gi < line.len() {
        Some(line[gi].dom)
    } else {
        // After the line's last child: before whatever follows it in DOM order.
        kids.iter().find(|k| k.dom > line[line.len() - 1].dom).map(|k| k.dom)
    };
    // `before` of the last gap of a line is the next line's first child, or none at the very end.
    let ind = if row { Indicator { kind: IndicatorKind::Line, x: pos - 1.0, y: c0, w: 2.0, h: (c1 - c0).max(2.0) } } else { Indicator { kind: IndicatorKind::Line, x: c0, y: pos - 1.0, w: (c1 - c0).max(2.0), h: 2.0 } };
    (idx, ind)
}

// ───────────────────────────── from a gesture to intents ─────────────────────────────

/// A structure edit as the canvas expresses it: paths of elements in a frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PathOp {
    Insert { parent: Vec<u32>, index: u32, node: NodeSpec },
    /// `index` as the drop target gave it (after the element left).
    Move { path: Vec<u32>, new_parent: Vec<u32>, index: u32 },
    Wrap { paths: Vec<Vec<u32>>, wrapper: NodeSpec },
    Unwrap { path: Vec<u32> },
    Delete { path: Vec<u32> },
    Duplicate { path: Vec<u32> },
    ExtractComponent { paths: Vec<Vec<u32>>, name: String, file: Option<String> },
}

/// Turns `op` into the intent, naming elements as the session does (locator and, when the
/// inspector found one, source). `before` is read from the DOM: the child that sits at `index`
/// once the moved element has left.
pub fn intent_from_op(engine: &dyn FrameHost, frame: FrameId, op: &PathOp, sources: &HashMap<Vec<u32>, Source>) -> Result<EditIntent, String> {
    let t = |p: &Vec<u32>| Target::locate(engine, frame, p, sources.get(p).cloned());
    let before_of = |parent: &[u32], index: u32, skip: Option<&Vec<u32>>| -> Result<Option<Target>, String> {
        let script = format!(
            "(function(p,idx,skip){{let e=document.documentElement;for(const i of p){{e=e&&e.children[i]}}if(!e)return null;const kids=[...e.children];const sk=skip?(function(){{let s=document.documentElement;for(const i of skip){{s=s&&s.children[i]}}return s}})():null;const rest=sk?kids.filter(k=>k!==sk):kids;const k=rest[idx];if(!k)return null;return kids.indexOf(k)}})({},{},{})",
            serde_json::to_string(parent).unwrap_or_default(),
            index,
            serde_json::to_string(&skip).unwrap_or_default()
        );
        let v: Option<u32> = serde_json::from_str(&engine.query(frame, script)?).map_err(|e| e.to_string())?;
        v.map(|j| {
            let mut p = parent.to_vec();
            p.push(j);
            t(&p)
        })
        .transpose()
    };
    Ok(match op {
        PathOp::Insert { parent, index, node } => EditIntent::Insert { parent: t(parent)?, index: *index, node: node.clone(), before: before_of(parent, *index, None)? },
        PathOp::Move { path, new_parent, index } => {
            let before = before_of(new_parent, *index, Some(path))?;
            if path.len() == new_parent.len() + 1 && path.starts_with(new_parent) {
                EditIntent::Reorder { target: t(path)?, index: *index, before }
            } else {
                EditIntent::Move { target: t(path)?, new_parent: t(new_parent)?, index: *index, before }
            }
        }
        PathOp::Wrap { paths, wrapper } => EditIntent::Wrap { targets: paths.iter().map(t).collect::<Result<_, _>>()?, wrapper: wrapper.clone() },
        PathOp::Unwrap { path } => EditIntent::Unwrap { target: t(path)? },
        PathOp::Delete { path } => EditIntent::Delete { target: t(path)? },
        PathOp::Duplicate { path } => EditIntent::Duplicate { target: t(path)? },
        PathOp::ExtractComponent { paths, name, file } => EditIntent::ExtractComponent { targets: paths.iter().map(t).collect::<Result<_, _>>()?, name: name.clone(), file: file.clone() },
    })
}
