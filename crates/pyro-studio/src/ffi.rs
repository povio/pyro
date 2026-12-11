//! What the Swift shell sees (UniFFI). Thin: every call goes to `engine`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::engine::{self, Engine, FrameId, FrameSpec, FrameUpdate, Sink};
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

    pub fn eval(&self, frame: u32, source: String) -> Result<String, StudioError> {
        self.engine.eval(frame, source).map_err(|message| StudioError::Engine { message })
    }
}
