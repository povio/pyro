//! What the Swift shell sees (UniFFI). Thin: every call goes to `engine` (Live frames) or, for a
//! frame that `States` opened, to its fork (State frames): see `frames`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::writeback;
use crate::edit::{self, EditIntent, EditSession, Scope, Target};
use crate::engine::{self, Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use crate::frames::{Holder, Host, Remotes};
use crate::host::FrameHost;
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
    /// Another declaration of this property wins the cascade for the element.
    pub overridden: bool,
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
    /// Selector specificity: ids, classes, types (the style attribute is 0, 0, 0 with the highest `order`).
    pub specificity: Vec<u32>,
    /// Position in the cascade: later wins a tie.
    pub order: u32,
    /// The `@layer` the rule is in.
    pub layer: Option<String>,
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
    /// Why `source` is empty, in plain words (for example: the element is made by a script).
    pub source_note: Option<String>,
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
    /// Every `frame` call since the last `frames_done` belongs together (one render pass): show them in one go.
    fn frames_done(&self);
}

/// Surfaces a frame's pixels rotate through, so the one on screen is not written to.
const POOL: usize = 3;

pub(crate) struct Surfaces {
    listener: Arc<dyn FrameListener>,
    pools: Mutex<HashMap<FrameId, (Vec<Surface>, usize)>>,
    /// Each frame's pixels from before the session's first edit (Split draws them).
    held: Mutex<HashMap<FrameId, Surface>>,
    /// Inside an engine render pass: `frames_done` waits for its end.
    in_pass: std::sync::atomic::AtomicBool,
}

impl Surfaces {
    pub(crate) fn new(listener: Arc<dyn FrameListener>) -> Arc<Surfaces> {
        Arc::new(Surfaces { listener, pools: Mutex::new(HashMap::new()), held: Mutex::new(HashMap::new()), in_pass: std::sync::atomic::AtomicBool::new(false) })
    }

    /// Keeps the surface `frame` shows now as its "before" picture: it leaves the rotation, so
    /// later frames are written elsewhere.
    fn hold(&self, frame: FrameId) -> bool {
        let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        let Some((pool, next)) = pools.get_mut(&frame) else { return false };
        if pool.is_empty() {
            return false;
        }
        let s = pool.remove(*next);
        *next = pool.len().saturating_sub(1);
        self.held.lock().unwrap_or_else(|e| e.into_inner()).insert(frame, s);
        true
    }
}

impl Holder for Surfaces {
    fn hold(&self, frame: FrameId) -> bool {
        Surfaces::hold(self, frame)
    }
    fn held(&self) -> Vec<(FrameId, u64)> {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(f, s)| (*f, s.pointer())).collect()
    }
    fn release(&self, frame: FrameId) {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).remove(&frame);
    }
}

pub(crate) struct SinkOf(pub(crate) Arc<Surfaces>);

impl Sink for SinkOf {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        self.0.frame(u, rgba);
    }
    fn loaded(&self, frame: FrameId, ok: bool) {
        self.0.loaded(frame, ok);
    }
    fn pass_begin(&self) {
        self.0.in_pass.store(true, std::sync::atomic::Ordering::Release);
    }
    fn pass_end(&self) {
        self.0.in_pass.store(false, std::sync::atomic::Ordering::Release);
        self.0.listener.frames_done();
    }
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
        if !self.in_pass.load(std::sync::atomic::Ordering::Acquire) {
            self.listener.frames_done();
        }
    }

    fn loaded(&self, frame: FrameId, ok: bool) {
        self.listener.loaded(frame, ok);
    }
}

#[derive(uniffi::Object)]
pub struct Studio {
    /// Live frames (`host.engine`) and, through `remotes`, the State frames `States` opened.
    host: Host,
    surfaces: Arc<Surfaces>,
    /// The Live frames, in the order they were opened.
    live: Mutex<Vec<FrameId>>,
    session: Mutex<EditSession>,
    /// Component sources the inspector found, by element path (they ride along in edit targets).
    sources: Mutex<HashMap<Vec<u32>, inspect::Source>>,
    /// Frames that lost their overrides (reloaded) and wait for the page to settle.
    waiting: Mutex<HashMap<FrameId, u64>>,
    /// Apply to code is waiting for HMR: `edit_maintain` leaves the page alone meanwhile.
    writing: std::sync::atomic::AtomicBool,
}

#[derive(uniffi::Enum)]
pub enum ViewMode {
    Before,
    After,
    Split,
}

#[derive(uniffi::Enum)]
pub enum StateForce {
    None,
    Hover,
    Focus,
    FocusVisible,
    Active,
}

#[derive(uniffi::Enum)]
pub enum TokenScope {
    Light,
    Dark,
    Both,
}

/// What an edit, undo or redo did, and what the session holds now.
#[derive(uniffi::Record)]
pub struct EditResult {
    /// Operations that found their element, summed over frames.
    pub applied: u32,
    pub missing: u32,
    pub can_undo: bool,
    pub can_redo: bool,
    pub changes: u32,
}

#[derive(uniffi::Record)]
pub struct ChangeInfo {
    pub id: u64,
    /// `style`, `class`, `text`, `attribute` or `token`.
    pub kind: String,
    /// `button#save.primary`, or empty for a token.
    pub target: String,
    pub property: String,
    pub old: Option<String>,
    pub new: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    /// The `EditIntent` as JSON.
    pub json: String,
}

#[derive(uniffi::Record)]
pub struct TokenInfo {
    pub name: String,
    pub group: String,
    pub value: String,
    pub dark: Option<String>,
    pub resolved: Option<String>,
    pub usage: u32,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(uniffi::Record)]
pub struct BeforeInfo {
    pub frame: u32,
    /// An `IOSurfaceRef` with the frame's pixels from before the first edit.
    pub surface: u64,
}

#[derive(uniffi::Record)]
pub struct ForcingInfo {
    /// `none`, `hover`, `focus`, `focus-visible` or `active`.
    pub state: String,
    pub dark: Option<bool>,
}

fn scope(s: TokenScope) -> Scope {
    match s {
        TokenScope::Light => Scope::Light,
        TokenScope::Dark => Scope::Dark,
        TokenScope::Both => Scope::Both,
    }
}

fn result(s: &EditSession, r: edit::Report) -> EditResult {
    EditResult {
        applied: r.frames.iter().map(|f| f.1).sum(),
        missing: r.frames.iter().map(|f| f.2).sum(),
        can_undo: s.can_undo(),
        can_redo: s.can_redo(),
        changes: s.pending().len() as u32,
    }
}

fn err(message: String) -> StudioError {
    StudioError::Engine { message }
}

impl Studio {
    /// A Studio over the State frames of `remotes` (`Remotes::shared()` for the app: `States`
    /// objects make their frames known there; a test makes its own).
    pub fn with_remotes(listener: Arc<dyn FrameListener>, remotes: Arc<Remotes>) -> Result<Arc<Studio>, StudioError> {
        let surfaces = Surfaces::new(listener);
        let engine = Engine::start(Box::new(SinkOf(surfaces.clone()))).map_err(|message| StudioError::Engine { message })?;
        Ok(Arc::new(Studio {
            host: Host::new(engine, remotes),
            live: Mutex::new(Vec::new()),
            surfaces,
            session: Mutex::new(EditSession::new(Vec::new())),
            writing: std::sync::atomic::AtomicBool::new(false),
            sources: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
        }))
    }

    /// This Studio's registry of State frames.
    pub fn remotes(&self) -> &Arc<Remotes> {
        &self.host.remotes
    }
}

#[uniffi::export]
impl Studio {
    #[uniffi::constructor]
    pub fn new(listener: Arc<dyn FrameListener>) -> Result<Arc<Studio>, StudioError> {
        Studio::with_remotes(listener, Remotes::shared())
    }

    /// Opens `url` in a new frame of `width` x `height` CSS px.
    pub fn open(&self, url: String, width: u32, height: u32, scale: f64, mobile: bool) -> Result<u32, StudioError> {
        let id = self.host.engine.open(FrameSpec { url, width, height, scale, mobile }).map_err(|message| StudioError::Engine { message })?;
        self.live.lock().unwrap_or_else(|e| e.into_inner()).push(id);
        Ok(id)
    }

    /// Like `open`, for a frame the edit session must leave alone (another workspace's app shown beside
    /// this one, as the variants are): edits, undo and Before/After do not reach it. Close it with `close`.
    pub fn open_detached(&self, url: String, width: u32, height: u32, scale: f64, mobile: bool) -> Result<u32, StudioError> {
        self.host.engine.open(FrameSpec { url, width, height, scale, mobile }).map_err(|message| StudioError::Engine { message })
    }

    pub fn close(&self, frame: u32) {
        self.host.engine.close(frame);
        self.live.lock().unwrap_or_else(|e| e.into_inner()).retain(|f| *f != frame);
    }

    pub fn navigate(&self, frame: u32, url: String) {
        self.host.engine.navigate(frame, url);
    }

    pub fn resize(&self, frame: u32, width: u32, height: u32, scale: f64) {
        self.host.engine.resize(frame, width, height, scale);
    }

    /// `x`, `y` in CSS px of the frame's viewport; `dx`, `dy` only for a wheel.
    pub fn mouse(&self, frame: u32, event: MouseEvent, x: f64, y: f64, dx: f64, dy: f64) {
        let kind = match event {
            MouseEvent::Move => engine::Mouse::Move,
            MouseEvent::Down => engine::Mouse::Down,
            MouseEvent::Up => engine::Mouse::Up,
            MouseEvent::Wheel => engine::Mouse::Wheel,
        };
        self.host.engine.mouse(frame, kind, x, y, dx, dy);
    }

    pub fn text(&self, frame: u32, text: String) {
        self.host.engine.text(frame, text);
    }

    pub fn hit_test(&self, frame: u32, x: f64, y: f64) -> Option<HitInfo> {
        self.host.hit_test(frame, x, y).map(|h| HitInfo {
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
        self.host.rect(frame, path).map(|(x, y, width, height)| RectInfo { x, y, width, height })
    }

    /// Sets an inline style on the element `path` names in each of `frames`; how many had it.
    pub fn set_style(&self, frames: Vec<u32>, path: Vec<u32>, property: String, value: String) -> u32 {
        engine::trace::mark(engine::trace::FFI_ENTER);
        let source = engine::set_style_script(&path, &property, &value);
        let (remote, live): (Vec<u32>, Vec<u32>) = frames.into_iter().partition(|f| self.host.remotes.contains(*f));
        let mut n = if live.is_empty() { 0 } else { self.host.engine.set_style(live, path, property, value) };
        n += self.host.eval_many(remote, source).into_iter().filter(|r| r.as_deref() == Ok("1")).count() as u32;
        engine::trace::mark(engine::trace::FFI_RETURN);
        n
    }

    /// The element tree of the frame's page.
    pub fn layers(&self, frame: u32) -> Result<Vec<LayerInfo>, StudioError> {
        let layers = inspect::layers(&self.host, frame).map_err(|message| StudioError::Engine { message })?;
        Ok(layers.into_iter().map(|l| LayerInfo { path: l.path, depth: l.depth, tag: l.tag, id: l.id, classes: l.classes, text: l.text, children: l.children }).collect())
    }

    /// Changes when the frame's DOM or styles do.
    pub fn generation(&self, frame: u32) -> Option<u64> {
        inspect::generation(&self.host, frame)
    }

    /// Border boxes (viewport CSS px) of many elements in one call.
    pub fn rects(&self, frame: u32, paths: Vec<Vec<u32>>) -> Vec<Option<RectInfo>> {
        match inspect::rects(&self.host, frame, &paths) {
            Ok(v) => v.into_iter().map(|r| r.map(ir)).collect(),
            Err(_) => paths.iter().map(|_| None).collect(),
        }
    }

    /// Where the inspector found elements written so far, by element path.
    pub fn known_sources(&self) -> Vec<crate::structure_ffi::KnownSource> {
        let m = self.sources.lock().unwrap_or_else(|e| e.into_inner());
        m.iter().map(|(p, s)| crate::structure_ffi::KnownSource { path: p.clone(), file: s.file.clone(), line: s.line, column: s.column, inferred: s.inferred }).collect()
    }

    pub fn content_rect(&self, frame: u32, path: Vec<u32>) -> Option<RectInfo> {
        inspect::content_box(&self.host, frame, &path).ok().flatten().map(ir)
    }

    /// The deepest elements wholly inside the rectangle (viewport CSS px).
    pub fn nodes_in_rect(&self, frame: u32, x: f64, y: f64, width: f64, height: f64) -> Vec<Vec<u32>> {
        inspect::nodes_in_rect(&self.host, frame, inspect::Rect { x, y, w: width, h: height }).unwrap_or_default()
    }

    pub fn inspect(&self, frame: u32, path: Vec<u32>) -> Result<InspectInfo, StudioError> {
        let i = inspect::inspect(&self.host, frame, &path).map_err(|message| StudioError::Engine { message })?;
        if let Some(src) = &i.component.source {
            self.sources.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone(), src.clone());
        }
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
                    declarations: r.declarations.into_iter().map(|d| DeclarationInfo { name: d.name, value: d.value, important: d.important, overridden: d.overridden }).collect(),
                    origin: r.origin,
                    sheet: r.sheet,
                    file: r.file,
                    line: r.line,
                    at: r.at,
                    specificity: vec![r.specificity.0, r.specificity.1, r.specificity.2],
                    order: r.order,
                    layer: r.layer,
                })
                .collect(),
            components: i.component.chain,
            source_note: i.component.source_note.clone(),
            source: i.component.source.as_ref().map(src),
            source_inferred: i.component.inferred,
            used_at: i.component.used_at.iter().map(|s| s.as_ref().map(src)).collect(),
            scroll_x: i.scroll.0,
            scroll_y: i.scroll.1,
        })
    }

    pub fn eval(&self, frame: u32, source: String) -> Result<String, StudioError> {
        self.host.eval(frame, source).map_err(|message| StudioError::Engine { message })
    }
}

impl Studio {
    /// The edit session, over every frame on the canvas: the Live frames in the order they were
    /// opened, then the State frames that are open.
    fn session(&self) -> std::sync::MutexGuard<'_, EditSession> {
        let mut s = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let mut frames = self.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        frames.extend(self.host.remotes.ids());
        if s.frames() != frames.as_slice() {
            s.set_frames(frames);
        }
        s
    }

    /// Keeps the surface `frame` shows now as its "before" picture (Live or State frame).
    fn hold(&self, frame: FrameId) -> bool {
        match self.host.remotes.get(frame) {
            Some(r) => r.holder.is_some_and(|h| h.hold(frame)),
            None => self.surfaces.hold(frame),
        }
    }

    fn targets(&self, frame: u32, paths: &[Vec<u32>]) -> Result<Vec<Target>, StudioError> {
        let sources = self.sources.lock().unwrap_or_else(|e| e.into_inner()).clone();
        paths.iter().map(|p| Target::locate(&self.host, frame, p, sources.get(p).cloned()).map_err(err)).collect()
    }

    /// Applies `intents`; the first edit of a session keeps every frame's current pixels as "before".
    fn edit(&self, intents: Vec<EditIntent>, coalesce: bool) -> Result<EditResult, StudioError> {
        let mut s = self.session();
        if s.pending().is_empty() {
            let frames = s.frames().to_vec();
            for f in frames {
                self.hold(f);
            }
        }
        let r = s.apply(&self.host, intents, coalesce).map_err(err)?;
        Ok(result(&s, r))
    }
}

/// The edit session (see `edit`): every call blocks until the browser thread has answered, so keep
/// them off the main thread.
#[uniffi::export]
impl Studio {
    /// Sets `property` on each element `paths` name (located in `frame`), in every frame.
    pub fn edit_style(&self, frame: u32, paths: Vec<Vec<u32>>, property: String, value: String, coalesce: bool) -> Result<EditResult, StudioError> {
        let intents = self.targets(frame, &paths)?.into_iter().map(|target| EditIntent::SetStyle { target, property: property.clone(), value: value.clone() }).collect();
        self.edit(intents, coalesce)
    }

    /// Sets several properties at once (one undo step): `properties[i]` to `values[i]`.
    pub fn edit_styles(&self, frame: u32, paths: Vec<Vec<u32>>, properties: Vec<String>, values: Vec<String>, coalesce: bool) -> Result<EditResult, StudioError> {
        let targets = self.targets(frame, &paths)?;
        let mut intents = Vec::new();
        for target in targets {
            for (property, value) in properties.iter().zip(&values) {
                intents.push(EditIntent::SetStyle { target: target.clone(), property: property.clone(), value: value.clone() });
            }
        }
        self.edit(intents, coalesce)
    }

    pub fn edit_class(&self, frame: u32, paths: Vec<Vec<u32>>, add: Vec<String>, remove: Vec<String>, coalesce: bool) -> Result<EditResult, StudioError> {
        let intents = self.targets(frame, &paths)?.into_iter().map(|target| EditIntent::SetClass { target, add: add.clone(), remove: remove.clone() }).collect();
        self.edit(intents, coalesce)
    }

    pub fn edit_text(&self, frame: u32, path: Vec<u32>, text: String, coalesce: bool) -> Result<EditResult, StudioError> {
        let intents = self.targets(frame, &[path])?.into_iter().map(|target| EditIntent::SetText { target, text: text.clone() }).collect();
        self.edit(intents, coalesce)
    }

    pub fn edit_attribute(&self, frame: u32, paths: Vec<Vec<u32>>, name: String, value: Option<String>, coalesce: bool) -> Result<EditResult, StudioError> {
        let intents = self.targets(frame, &paths)?.into_iter().map(|target| EditIntent::SetAttribute { target, name: name.clone(), value: value.clone() }).collect();
        self.edit(intents, coalesce)
    }

    /// Sets a design token on the root of every frame.
    pub fn edit_token(&self, name: String, value: String, scope_of: TokenScope, coalesce: bool) -> Result<EditResult, StudioError> {
        self.edit(vec![EditIntent::SetToken { name, value, scope: scope(scope_of) }], coalesce)
    }

    /// Applies intents written as a JSON array (what an agent sends).
    pub fn edit_json(&self, intents: String, coalesce: bool) -> Result<EditResult, StudioError> {
        let intents: Vec<EditIntent> = serde_json::from_str(&intents).map_err(|e| err(e.to_string()))?;
        self.edit(intents, coalesce)
    }

    /// Applies one structural gesture (insert, move, wrap, delete…) written as a `PathOp` in
    /// JSON: element paths in `frame` become targets with the sources the inspector found.
    pub fn edit_structure(&self, frame: u32, op_json: String) -> Result<EditResult, StudioError> {
        let op: crate::structure::PathOp = serde_json::from_str(&op_json).map_err(|e| err(e.to_string()))?;
        let sources = self.sources.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let intent = crate::structure::intent_from_op(&self.host, frame, &op, &sources).map_err(err)?;
        self.edit(vec![intent], false)
    }

    pub fn edit_undo(&self) -> Result<EditResult, StudioError> {
        let mut s = self.session();
        let r = s.undo(&self.host).map_err(err)?;
        Ok(result(&s, r))
    }

    pub fn edit_redo(&self) -> Result<EditResult, StudioError> {
        let mut s = self.session();
        let r = s.redo(&self.host).map_err(err)?;
        Ok(result(&s, r))
    }

    pub fn edit_revert(&self, id: u64) -> Result<EditResult, StudioError> {
        let mut s = self.session();
        let r = s.revert(&self.host, id).map_err(err)?;
        Ok(result(&s, r))
    }

    pub fn edit_clear(&self) -> Result<EditResult, StudioError> {
        let mut s = self.session();
        let r = s.clear(&self.host).map_err(err)?;
        self.surfaces.held.lock().unwrap_or_else(|e| e.into_inner()).clear();
        for (f, remote) in self.host.remotes.all() {
            if let Some(h) = remote.holder {
                h.release(f);
            }
        }
        Ok(result(&s, r))
    }

    pub fn edit_state(&self) -> EditResult {
        result(&self.session(), edit::Report::default())
    }

    pub fn edit_view(&self, mode: ViewMode) -> Result<EditResult, StudioError> {
        let mut s = self.session();
        let r = s
            .set_view(&self.host, match mode {
                ViewMode::Before => edit::View::Before,
                ViewMode::After => edit::View::After,
                ViewMode::Split => edit::View::Split,
            })
            .map_err(err)?;
        Ok(result(&s, r))
    }

    /// What changed, old to new.
    pub fn edit_pending(&self) -> Vec<ChangeInfo> {
        self.session()
            .pending()
            .into_iter()
            .map(|c| {
                let kind = match &c.intent {
                    EditIntent::SetStyle { .. } => "style",
                    EditIntent::SetClass { .. } => "class",
                    EditIntent::SetText { .. } => "text",
                    EditIntent::SetAttribute { .. } => "attribute",
                    EditIntent::SetToken { .. } => "token",
                    _ => "structure",
                };
                let source = c.intent.target().and_then(|t| t.source.as_ref());
                ChangeInfo {
                    id: c.id,
                    kind: kind.into(),
                    target: c.intent.target().map(Target::label).unwrap_or_default(),
                    property: c.intent.property(),
                    old: c.old.clone(),
                    new: c.new.clone(),
                    file: source.map(|s| s.file.clone()),
                    line: source.map(|s| s.line),
                    json: serde_json::to_string(&c.intent).unwrap_or_default(),
                }
            })
            .collect()
    }

    /// The pending intents as one JSON array (for write-back and agents).
    pub fn edit_pending_json(&self) -> String {
        let intents: Vec<EditIntent> = self.session().pending().into_iter().map(|c| c.intent).collect();
        serde_json::to_string(&intents).unwrap_or_else(|_| "[]".into())
    }

    /// The page's design tokens as `frame` shows them.
    pub fn edit_tokens(&self, frame: u32) -> Result<Vec<TokenInfo>, StudioError> {
        let tokens = self.session().tokens(&self.host, frame).map_err(err)?;
        Ok(tokens
            .into_iter()
            .map(|t| TokenInfo {
                name: t.name,
                group: t.group,
                value: t.value,
                dark: t.dark,
                resolved: t.resolved,
                usage: t.usage,
                file: t.file,
                line: t.line,
                old: t.changed.as_ref().map(|c| c.0.clone()),
                new: t.changed.map(|c| c.1),
            })
            .collect())
    }

    /// Forces an interaction state on the element `path` names in `frame`.
    pub fn edit_force(&self, frame: u32, path: Vec<u32>, state: StateForce) -> bool {
        let state = match state {
            StateForce::None => edit::Forced::None,
            StateForce::Hover => edit::Forced::Hover,
            StateForce::Focus => edit::Forced::Focus,
            StateForce::FocusVisible => edit::Forced::FocusVisible,
            StateForce::Active => edit::Forced::Active,
        };
        self.session().force_state(&self.host, frame, path, state)
    }

    /// Dark (`Some(true)`), light, or the page's own (`None`) in one frame.
    pub fn edit_dark(&self, frame: u32, dark: Option<bool>) {
        self.session().set_dark(&self.host, frame, dark);
    }

    pub fn edit_forcing(&self, frame: u32) -> ForcingInfo {
        match self.session().forcing(frame) {
            Some(f) => ForcingInfo {
                state: match f.state {
                    edit::Forced::None => "none",
                    edit::Forced::Hover => "hover",
                    edit::Forced::Focus => "focus",
                    edit::Forced::FocusVisible => "focus-visible",
                    edit::Forced::Active => "active",
                }
                .into(),
                dark: f.dark,
            },
            None => ForcingInfo { state: "none".into(), dark: None },
        }
    }

    /// Call after frames change: puts the overrides back on a page that was reloaded (once it has
    /// settled, with its clean pixels kept as the new "before"). The frames it re-applied.
    pub fn edit_maintain(&self) -> Vec<u32> {
        if self.writing.load(std::sync::atomic::Ordering::Relaxed) {
            return Vec::new();
        }
        let mut s = self.session();
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        for f in s.maintain(&self.host) {
            waiting.insert(f, 0);
        }
        // A State frame opened or reset since (a fresh fork): it has none of the overrides.
        for f in self.host.remotes.take_fresh() {
            if !s.pending().is_empty() || s.forcing(f).is_some() {
                waiting.insert(f, 0);
            }
        }
        let mut ready = Vec::new();
        for (&f, last) in waiting.iter_mut() {
            let now = self.host.generation(f).unwrap_or(0);
            if now == *last {
                ready.push(f);
            }
            *last = now;
        }
        for f in &ready {
            waiting.remove(f);
            self.hold(*f);
        }
        if !ready.is_empty() {
            let _ = s.reapply(&self.host, &ready);
        }
        ready
    }

    /// Whether a reloaded frame is still waiting to get its overrides back.
    pub fn edit_waiting(&self) -> bool {
        !self.waiting.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Each frame's pixels from before the first edit.
    pub fn edit_before(&self) -> Vec<BeforeInfo> {
        let mut held: HashMap<FrameId, u64> = self.surfaces.held.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(f, s)| (*f, s.pointer())).collect();
        for (_, remote) in self.host.remotes.all() {
            if let Some(h) = remote.holder {
                held.extend(h.held());
            }
        }
        held.into_iter().map(|(frame, surface)| BeforeInfo { frame, surface }).collect()
    }
}

// MARK: Write-back

/// A place in the project (`file` relative to the project folder).
#[derive(uniffi::Record, Clone)]
pub struct PlaceInfo {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

/// What the designer chose for a change that reaches more than one element: `all` writes where
/// the element is defined (loop body, component); otherwise `place` is the usage to write on.
#[derive(uniffi::Record)]
pub struct ChoiceInfo {
    pub change: u64,
    pub all: bool,
    pub place: Option<PlaceInfo>,
}

#[derive(uniffi::Record)]
pub struct WriteEditInfo {
    pub file: String,
    pub changes: Vec<u64>,
    pub diff: String,
}

#[derive(uniffi::Record)]
pub struct WriteRefusalInfo {
    pub change: u64,
    /// `repeated`, `shared`, `from_props`, `conditional`, `spread`, `dynamic`, `not_found`, `inferred`, `unsupported`, `no_theme`.
    pub kind: String,
    pub reason: String,
    pub at: Option<PlaceInfo>,
    pub choices: Vec<PlaceInfo>,
}

#[derive(uniffi::Record)]
pub struct WriteNoteInfo {
    pub change: u64,
    pub text: String,
    pub at: Option<PlaceInfo>,
}

#[derive(uniffi::Record)]
pub struct WritePlanInfo {
    pub edits: Vec<WriteEditInfo>,
    pub refusals: Vec<WriteRefusalInfo>,
    pub notes: Vec<WriteNoteInfo>,
}

#[derive(uniffi::Record)]
pub struct WriteVerifyInfo {
    pub change: u64,
    pub ok: bool,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

#[derive(uniffi::Record)]
pub struct WriteResultInfo {
    pub plan: WritePlanInfo,
    /// Absolute paths written.
    pub written: Vec<String>,
    /// `prettier`, `biome` or none.
    pub formatter: Option<String>,
    pub format_error: Option<String>,
    pub hmr: bool,
    pub verified: Vec<WriteVerifyInfo>,
    /// Changes whose overrides are still live.
    pub kept: Vec<u64>,
    pub error: Option<String>,
}

fn place_info(p: &writeback::Place) -> PlaceInfo {
    PlaceInfo { file: p.file.clone(), line: p.line, column: p.column }
}

fn plan_info(plan: &writeback::WritePlan) -> WritePlanInfo {
    let diffs = plan.preview();
    WritePlanInfo {
        edits: plan
            .edits
            .iter()
            .map(|e| WriteEditInfo { file: e.file.to_string_lossy().into_owned(), changes: e.intents.clone(), diff: diffs.iter().find(|d| d.file == e.file).map(|d| d.diff.clone()).unwrap_or_default() })
            .collect(),
        refusals: plan
            .refusals
            .iter()
            .map(|r| WriteRefusalInfo {
                change: r.change,
                kind: serde_json::to_value(r.kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(),
                reason: r.reason.clone(),
                at: r.at.as_ref().map(place_info),
                choices: r.choices.iter().map(place_info).collect(),
            })
            .collect(),
        notes: plan.notes.iter().map(|n| WriteNoteInfo { change: n.change, text: n.text.clone(), at: n.at.as_ref().map(place_info) }).collect(),
    }
}

fn write_options(choices: Vec<ChoiceInfo>, token_files: Vec<String>) -> writeback::Options {
    let mut o = writeback::Options::default();
    for c in choices {
        let choice = match (c.all, c.place) {
            (_, Some(p)) => writeback::Choice::Instance(writeback::Place { file: p.file, line: p.line, column: p.column }),
            (true, None) => writeback::Choice::AllInstances,
            (false, None) => continue,
        };
        o.choices.insert(c.change, choice);
    }
    // `name=file` pairs of tokens whose file the Tokens tab knows.
    for t in token_files {
        if let Some((n, f)) = t.split_once('=') {
            o.token_files.insert(n.to_string(), f.to_string());
        }
    }
    o
}

/// Write-back (docs/plans/design-tool.md section 5): the pending changes as edits of the code in
/// `root` (the workspace's folder). Blocks (reads files, runs the formatter, waits for HMR): off
/// the main thread.
#[uniffi::export]
impl Studio {
    /// What Apply to code would write (a unified diff per file) and what it would refuse, and why.
    /// Writes nothing.
    pub fn writeback_plan(&self, root: String, choices: Vec<ChoiceInfo>, token_files: Vec<String>) -> WritePlanInfo {
        let changes = self.session().pending();
        plan_info(&writeback::plan(&changes, std::path::Path::new(&root), &write_options(choices, token_files)))
    }

    /// Writes the plan, formats the touched files, waits up to `timeout_ms` for HMR, drops the
    /// overrides that are in the code now and checks the page shows the same.
    pub fn writeback_apply(&self, root: String, choices: Vec<ChoiceInfo>, token_files: Vec<String>, timeout_ms: u32) -> WriteResultInfo {
        use std::sync::atomic::Ordering;
        self.writing.store(true, Ordering::Relaxed);
        drop(self.session());
        let o = writeback::roundtrip::apply(&self.session, &self.host, std::path::Path::new(&root), &write_options(choices, token_files), std::time::Duration::from_millis(u64::from(timeout_ms)));
        self.writing.store(false, Ordering::Relaxed);
        WriteResultInfo {
            plan: plan_info(&o.plan),
            written: o.written.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
            formatter: o.format.tool,
            format_error: o.format.error,
            hmr: o.hmr,
            verified: o.verified.into_iter().map(|v| WriteVerifyInfo { change: v.change, ok: v.ok, expected: v.expected, actual: v.actual }).collect(),
            kept: o.kept,
            error: o.error,
        }
    }
}

/// The project's stack in words for the project menu: "React, Tailwind 4, Vite, prettier".
#[uniffi::export]
pub fn detect_stack_summary(root: String) -> String {
    crate::writeback::detect::detect(std::path::Path::new(&root)).summary()
}

/// Nanoseconds on the monotonic clock `CACurrentMediaTime` reads (the selftest's stage table).
#[uniffi::export]
pub fn trace_now_ns() -> u64 {
    engine::trace::now_ns()
}

/// The core's stage timestamps of the latest edit (see `engine::trace`).
#[uniffi::export]
pub fn trace_marks() -> Vec<u64> {
    engine::trace::marks()
}
