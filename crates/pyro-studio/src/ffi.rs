//! What the Swift shell sees (UniFFI). Thin: every call goes to `engine`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::engine::{self, Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use crate::inspect;
use crate::surface::Surface;

#[derive(Debug, uniffi::Error)]
pub enum StudioError {
    Engine { message: String },
}

impl std::fmt::Display for StudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StudioError::Engine { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for StudioError {}

#[derive(uniffi::Record)]
pub struct FrameInfo {
    pub frame: u32,
    pub seq: u64,
    /// Device px.
    pub width: u32,
    pub height: u32,
    /// An `IOSurfaceRef` with the frame's pixels (RGBA). The core keeps it alive until a few
    /// frames later; retain it to keep it longer.
    pub surface: u64,
    pub damage_x: u32,
    pub damage_y: u32,
    pub damage_width: u32,
    pub damage_height: u32,
    pub full: bool,
    pub paint_ms: f64,
    pub raster_ms: f64,
    pub copy_ms: f64,
    /// From the edit or input that caused this frame to its pixels in the surface.
    pub since_cause_ms: Option<f64>,
}

#[derive(uniffi::Record)]
pub struct HitInfo {
    pub tag: String,
    pub id: String,
    pub classes: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub path: Vec<u32>,
    pub source: Option<String>,
}

#[derive(uniffi::Record)]
pub struct RectInfo {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(uniffi::Record)]
pub struct LayerInfo {
    pub path: Vec<u32>,
    pub depth: u32,
    pub tag: String,
    pub id: String,
    pub classes: String,
    pub text: String,
    pub children: u32,
}

#[derive(uniffi::Record, Clone)]
pub struct SidesInfo {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

#[derive(uniffi::Record)]
pub struct ComputedInfo {
    pub group: String,
    pub name: String,
    pub value: String,
}

#[derive(uniffi::Record)]
pub struct DeclarationInfo {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(uniffi::Record)]
pub struct RuleInfo {
    pub selector: String,
    pub declarations: Vec<DeclarationInfo>,
    /// `author` or `inline`.
    pub origin: String,
    pub sheet: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub at: Vec<String>,
}

#[derive(uniffi::Record, Clone)]
pub struct SourceInfo {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

#[derive(uniffi::Record)]
pub struct InspectInfo {
    pub tag: String,
    pub id: String,
    pub classes: String,
    pub margin_box: RectInfo,
    pub border_box: RectInfo,
    pub padding_box: RectInfo,
    pub content_box: RectInfo,
    pub margin: SidesInfo,
    pub border: SidesInfo,
    pub padding: SidesInfo,
    pub computed: Vec<ComputedInfo>,
    pub rules: Vec<RuleInfo>,
    /// React components, nearest first.
    pub components: Vec<String>,
    /// Where the element's JSX is written, when the dev build lets it be found.
    pub source: Option<SourceInfo>,
    /// `source` is the first such element in the component, not read from a stack.
    pub source_inferred: bool,
    /// Where each of `components` is used.
    pub used_at: Vec<Option<SourceInfo>>,
    pub scroll_x: f64,
    pub scroll_y: f64,
}

#[derive(uniffi::Record)]
pub struct GuideInfo {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub px: f64,
}

fn ir(r: inspect::Rect) -> RectInfo {
    RectInfo { x: r.x, y: r.y, width: r.w, height: r.h }
}
fn ri(r: &RectInfo) -> inspect::Rect {
    inspect::Rect { x: r.x, y: r.y, w: r.width, h: r.height }
}
fn sides(s: &inspect::Sides) -> SidesInfo {
    SidesInfo { top: s.top, right: s.right, bottom: s.bottom, left: s.left }
}
fn src(s: &inspect::Source) -> SourceInfo {
    SourceInfo { file: s.file.clone(), line: s.line, column: s.column }
}

/// Distances between a selected box and a hovered one (or the parent's content box), as guides.
#[uniffi::export]
pub fn spacing_guides(selected: RectInfo, other: Option<RectInfo>, parent_content: Option<RectInfo>) -> Vec<GuideInfo> {
    inspect::spacing(ri(&selected), other.as_ref().map(ri), parent_content.as_ref().map(ri))
        .into_iter()
        .map(|g| GuideInfo { x1: g.x1, y1: g.y1, x2: g.x2, y2: g.y2, px: g.px })
        .collect()
}

/// `vscode://file/<abs path>:<line>:<column>`.
#[uniffi::export]
pub fn editor_url(file: String, line: u32, column: u32) -> String {
    inspect::editor_url(&file, line, column)
}

#[derive(uniffi::Enum)]
pub enum MouseEvent {
    Move,
    Down,
    Up,
    Wheel,
}

/// Called on the core's browser thread: hop to the main thread before touching views.
#[uniffi::export(with_foreign)]
pub trait FrameListener: Send + Sync {
    fn frame(&self, info: FrameInfo);
    fn loaded(&self, frame: u32, ok: bool);
}

/// Surfaces a frame's pixels rotate through, so the one on screen is not written to.
const POOL: usize = 3;

struct Surfaces {
    listener: Arc<dyn FrameListener>,
    pools: Mutex<HashMap<FrameId, (Vec<Surface>, usize)>>,
}

impl Sink for Surfaces {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let t = Instant::now();
        let pointer = {
            let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
            let (pool, next) = pools.entry(u.frame).or_default();
            if pool.first().is_some_and(|s| s.width != u.width || s.height != u.height) {
                pool.clear();
            }
            if pool.len() < POOL {
                let Some(s) = Surface::new(u.width, u.height) else { return };
                pool.push(s);
                *next = pool.len() - 1;
            } else {
                *next = (*next + 1) % POOL;
            }
            let s = &pool[*next];
            s.write_rgba(rgba);
            s.pointer()
        };
        let copy_ms = t.elapsed().as_secs_f64() * 1000.0;
        self.listener.frame(FrameInfo {
            frame: u.frame,
            seq: u.seq,
            width: u.width,
            height: u.height,
            surface: pointer,
            damage_x: u.damage.0,
            damage_y: u.damage.1,
            damage_width: u.damage.2,
            damage_height: u.damage.3,
            full: u.full,
            paint_ms: u.paint_ms,
            raster_ms: u.raster_ms,
            copy_ms,
            since_cause_ms: u.since_cause_ms.map(|ms| ms + copy_ms),
        });
    }

    fn loaded(&self, frame: FrameId, ok: bool) {
        self.listener.loaded(frame, ok);
    }
}

#[derive(uniffi::Object)]
pub struct Studio {
    engine: Engine,
}

#[uniffi::export]
impl Studio {
    #[uniffi::constructor]
    pub fn new(listener: Arc<dyn FrameListener>) -> Result<Arc<Studio>, StudioError> {
        let sink = Surfaces { listener, pools: Mutex::new(HashMap::new()) };
        let engine = Engine::start(Box::new(sink)).map_err(|message| StudioError::Engine { message })?;
        Ok(Arc::new(Studio { engine }))
    }

    /// Opens `url` in a new frame of `width` x `height` CSS px.
    pub fn open(&self, url: String, width: u32, height: u32, scale: f64, mobile: bool) -> Result<u32, StudioError> {
        self.engine
            .open(FrameSpec { url, width, height, scale, mobile })
            .map_err(|message| StudioError::Engine { message })
    }

    pub fn close(&self, frame: u32) {
        self.engine.close(frame);
    }

    pub fn navigate(&self, frame: u32, url: String) {
        self.engine.navigate(frame, url);
    }

    pub fn resize(&self, frame: u32, width: u32, height: u32, scale: f64) {
        self.engine.resize(frame, width, height, scale);
    }

    /// `x`, `y` in CSS px of the frame's viewport; `dx`, `dy` only for a wheel.
    pub fn mouse(&self, frame: u32, event: MouseEvent, x: f64, y: f64, dx: f64, dy: f64) {
        let kind = match event {
            MouseEvent::Move => engine::Mouse::Move,
            MouseEvent::Down => engine::Mouse::Down,
            MouseEvent::Up => engine::Mouse::Up,
            MouseEvent::Wheel => engine::Mouse::Wheel,
        };
        self.engine.mouse(frame, kind, x, y, dx, dy);
    }

    pub fn text(&self, frame: u32, text: String) {
        self.engine.text(frame, text);
    }

    pub fn hit_test(&self, frame: u32, x: f64, y: f64) -> Option<HitInfo> {
        self.engine.hit_test(frame, x, y).map(|h| HitInfo {
            tag: h.tag,
            id: h.id,
            classes: h.classes,
            x: h.rect.0,
            y: h.rect.1,
            width: h.rect.2,
            height: h.rect.3,
            path: h.path,
            source: h.source,
        })
    }

    /// Where the element `path` names is in `frame` now.
    pub fn rect(&self, frame: u32, path: Vec<u32>) -> Option<RectInfo> {
        self.engine.rect(frame, path).map(|(x, y, width, height)| RectInfo { x, y, width, height })
    }

    /// Sets an inline style on the element `path` names in each of `frames`; how many had it.
    pub fn set_style(&self, frames: Vec<u32>, path: Vec<u32>, property: String, value: String) -> u32 {
        self.engine.set_style(frames, path, property, value)
    }

    /// The element tree of the frame's page.
    pub fn layers(&self, frame: u32) -> Result<Vec<LayerInfo>, StudioError> {
        let layers = inspect::layers(&self.engine, frame).map_err(|message| StudioError::Engine { message })?;
        Ok(layers.into_iter().map(|l| LayerInfo { path: l.path, depth: l.depth, tag: l.tag, id: l.id, classes: l.classes, text: l.text, children: l.children }).collect())
    }

    /// Changes when the frame's DOM or styles do.
    pub fn generation(&self, frame: u32) -> Option<u64> {
        inspect::generation(&self.engine, frame)
    }

    /// Border boxes (viewport CSS px) of many elements in one call.
    pub fn rects(&self, frame: u32, paths: Vec<Vec<u32>>) -> Vec<Option<RectInfo>> {
        match inspect::rects(&self.engine, frame, &paths) {
            Ok(v) => v.into_iter().map(|r| r.map(ir)).collect(),
            Err(_) => paths.iter().map(|_| None).collect(),
        }
    }

    pub fn content_rect(&self, frame: u32, path: Vec<u32>) -> Option<RectInfo> {
        inspect::content_box(&self.engine, frame, &path).ok().flatten().map(ir)
    }

    /// The deepest elements wholly inside the rectangle (viewport CSS px).
    pub fn nodes_in_rect(&self, frame: u32, x: f64, y: f64, width: f64, height: f64) -> Vec<Vec<u32>> {
        inspect::nodes_in_rect(&self.engine, frame, inspect::Rect { x, y, w: width, h: height }).unwrap_or_default()
    }

    pub fn inspect(&self, frame: u32, path: Vec<u32>) -> Result<InspectInfo, StudioError> {
        let i = inspect::inspect(&self.engine, frame, &path).map_err(|message| StudioError::Engine { message })?;
        Ok(InspectInfo {
            tag: i.tag,
            id: i.id,
            classes: i.classes,
            margin_box: ir(i.boxes.margin_box),
            border_box: ir(i.boxes.border_box),
            padding_box: ir(i.boxes.padding_box),
            content_box: ir(i.boxes.content_box),
            margin: sides(&i.boxes.margin),
            border: sides(&i.boxes.border),
            padding: sides(&i.boxes.padding),
            computed: i.computed.into_iter().map(|c| ComputedInfo { group: c.group, name: c.name, value: c.value }).collect(),
            rules: i
                .rules
                .into_iter()
                .map(|r| RuleInfo {
                    selector: r.selector,
                    declarations: r.declarations.into_iter().map(|d| DeclarationInfo { name: d.name, value: d.value, important: d.important }).collect(),
                    origin: r.origin,
                    sheet: r.sheet,
                    file: r.file,
                    line: r.line,
                    at: r.at,
                })
                .collect(),
            components: i.component.chain,
            source: i.component.source.as_ref().map(src),
            source_inferred: i.component.inferred,
            used_at: i.component.used_at.iter().map(|s| s.as_ref().map(src)).collect(),
            scroll_x: i.scroll.0,
            scroll_y: i.scroll.1,
        })
    }

    pub fn eval(&self, frame: u32, source: String) -> Result<String, StudioError> {
        self.engine.eval(frame, source).map_err(|message| StudioError::Engine { message })
    }
}
