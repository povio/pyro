//! Canvas 2D bitmaps: a [`Surface`] is one canvas's output bitmap, painted
//! with vello_cpu, plus the parts of the HTML canvas drawing model vello_cpu
//! has no notion of (compositing operators other than source-over, shadows,
//! the clipping region as a mask, pixel readback and writes).
//!
//! - The bitmap is allocated on the first draw or pixel write; a surface
//!   that is only read stays unallocated (reads are transparent black).
//! - Source-over draws without a shadow are batched into one vello scene and
//!   rasterized onto the bitmap when pixels are needed (a read, a snapshot,
//!   or a draw that cannot join the batch): source-over is associative, so a
//!   batch composited at once equals the draws composited one by one.
//! - Other draws render the source image alone (full surface), then
//!   composite it onto the bitmap per pixel with the operator, the global
//!   alpha and the clipping region's coverage ([`composite`]); a shadow is
//!   made from the source image's alpha, offset and blurred, and composited
//!   first. Its source is rendered apart, offset and with room for the blur,
//!   so geometry off the bitmap still casts a shadow onto it.
//! - Paths arrive in device coordinates (the canvas transform was applied as
//!   they were built); strokes are traced in user space and transformed, as
//!   HTML specifies, so a non-uniform transform shears the pen.
//!
//! Also here: the process's system fonts ([`fonts`], shared with page
//! rendering), canvas text layout ([`text`]) and image decode/encode
//! ([`codec`]).

pub mod codec;
mod composite;
pub mod fonts;
pub mod image_decoder;
mod guard;
pub mod text;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub use kurbo;
pub use peniko;
pub use vello_cpu::Pixmap;

use guard::{guard_path, guard_path_info};
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape, Stroke, Vec2};
use peniko::color::{AlphaColor, Srgb};
use peniko::{Extend, Fill, ImageQuality, ImageSampler};
use vello_cpu::{
    Image, ImageSource, PaintType, RasterizerSettings, RenderContext, RenderSettings, Resources, TargetInit,
};

/// A straight-alpha sRGB color.
pub type Color = AlphaColor<Srgb>;

/// Largest bitmap side, in pixels.
pub const MAX_SIDE: u32 = 16_384;
/// Largest bitmap area, in pixels (128 MiB of RGBA).
pub const MAX_AREA: u64 = 1 << 25;
/// Draws batched before the batch is rasterized, which bounds the memory a
/// page's unread drawing holds.
const MAX_BATCH: u32 = 4096;

/// `globalCompositeOperation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Composite {
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
    /// Porter-Duff clear (Fa = 0, Fb = 0).
    Clear,
    /// Porter-Duff destination (Fa = 0, Fb = 1).
    Destination,
    /// Porter-Duff plus-lighter (clamped sum).
    PlusLighter,
}

impl Composite {
    pub const ALL: [(&'static str, Composite); 29] = [
        ("source-over", Composite::SourceOver),
        ("source-in", Composite::SourceIn),
        ("source-out", Composite::SourceOut),
        ("source-atop", Composite::SourceAtop),
        ("destination", Composite::Destination),
        ("destination-over", Composite::DestinationOver),
        ("destination-in", Composite::DestinationIn),
        ("destination-out", Composite::DestinationOut),
        ("destination-atop", Composite::DestinationAtop),
        ("lighter", Composite::Lighter),
        ("plus-lighter", Composite::PlusLighter),
        ("copy", Composite::Copy),
        ("xor", Composite::Xor),
        ("multiply", Composite::Multiply),
        ("screen", Composite::Screen),
        ("overlay", Composite::Overlay),
        ("darken", Composite::Darken),
        ("lighten", Composite::Lighten),
        ("color-dodge", Composite::ColorDodge),
        ("color-burn", Composite::ColorBurn),
        ("hard-light", Composite::HardLight),
        ("soft-light", Composite::SoftLight),
        ("difference", Composite::Difference),
        ("exclusion", Composite::Exclusion),
        ("hue", Composite::Hue),
        ("saturation", Composite::Saturation),
        ("color", Composite::Color),
        ("luminosity", Composite::Luminosity),
        ("clear", Composite::Clear),
    ];

    pub fn from_name(name: &str) -> Option<Composite> {
        Self::ALL.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
    }

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|(_, c)| *c == self).map_or("source-over", |(n, _)| n)
    }
}

/// A canvas gradient's geometry (user space).
#[derive(Clone, Debug, PartialEq)]
pub enum GradientKind {
    Linear {
        start: Point,
        end: Point,
    },
    Radial {
        start: Point,
        start_radius: f64,
        end: Point,
        end_radius: f64,
    },
    /// `createConicGradient(angle, x, y)`: clockwise from `angle` (radians
    /// from the positive x axis).
    Conic {
        center: Point,
        angle: f64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub kind: GradientKind,
    /// In the order `addColorStop` added them (a stable sort by offset is
    /// applied when painting).
    pub stops: Vec<(f32, Color)>,
    /// Color space to interpolate in (`None` uses sRGB, or Oklab when a stop uses non-legacy CSS color syntax).
    pub interpolation_cs: Option<peniko::color::ColorSpaceTag>,
    /// Hue interpolation direction for cylindrical color spaces (`hsl`, `hwb`, `lch`, `oklch`).
    pub hue_direction: peniko::color::HueDirection,
}

#[derive(Clone, Debug)]
pub struct Pattern {
    pub image: Bitmap,
    pub repeat_x: bool,
    pub repeat_y: bool,
    /// `CanvasPattern.setTransform`.
    pub transform: Affine,
}

/// A fill or stroke style.
#[derive(Clone, Debug)]
pub enum Paint {
    Color(Color),
    Gradient(Arc<Gradient>),
    Pattern(Arc<Pattern>),
}

/// One `clip()` of the clipping region: the path in device coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipPath {
    pub path: BezPath,
    pub evenodd: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub color: Color,
    /// `shadowBlur` (the Gaussian's standard deviation is half of it).
    pub blur: f64,
    /// Device pixels: shadow offsets ignore the transform.
    pub offset: Vec2,
}

/// The drawing state a draw uses.
#[derive(Clone, Debug)]
pub struct DrawState<'a> {
    pub transform: Affine,
    pub alpha: f32,
    pub composite: Composite,
    /// Intersected; empty means no clipping.
    pub clip: &'a [ClipPath],
    pub shadow: Option<Shadow>,
    /// `imageSmoothingEnabled` (bilinear) or nearest neighbour.
    pub smoothing: bool,
    /// pyro: `filter` (none: `None`).
    pub filter: Option<&'a CanvasFilter>,
}

/// pyro: a canvas `filter` other than `none`: the value as given (CSS filter functions and
/// `url(#id)` references) and the markup of the document's elements it references by id (SVG
/// `<filter>`s), which the registered [`FilterRenderer`] applies to each draw's output.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasFilter {
    pub page: pyro_raster::PageRasters,
    pub value: String,
    pub defs: String,
    /// Linear CTM transform applied to the filter coordinate space (for `beginLayer` parent CTM).
    pub transform: Affine,
}

/// Applies a canvas filter to a draw's output (premultiplied, the canvas's size), or `None`
/// when it cannot (the output is then drawn unfiltered).
pub type FilterRenderer = fn(&Pixmap, &CanvasFilter) -> Option<Pixmap>;

static FILTER_RENDERER: std::sync::OnceLock<FilterRenderer> = std::sync::OnceLock::new();

/// Registers the renderer of canvas filters (`pyro-render` registers one).
pub fn set_filter_renderer(renderer: FilterRenderer) {
    let _ = FILTER_RENDERER.set(renderer);
}

impl DrawState<'_> {
    fn visible_shadow(&self) -> Option<Shadow> {
        self.shadow.filter(|s| s.color.components[3] > 0.0 && (s.blur > 0.0 || s.offset.x != 0.0 || s.offset.y != 0.0))
    }
}

/// Image encodings of `toDataURL`/`toBlob`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    Png,
    /// Quality in 0..=1.
    Jpeg(f32),
    /// Lossless (the encoder available).
    Webp,
}

/// Borrowed paint for internal emit paths (avoids heap-allocating `Arc<Pattern>` in `draw_image`).
#[derive(Clone, Copy)]
enum PaintRef<'a> {
    Color(Color),
    Gradient(&'a Gradient),
    Pattern {
        image: &'a Bitmap,
        repeat_x: bool,
        repeat_y: bool,
        transform: Affine,
    },
}

impl<'a> PaintRef<'a> {
    fn from_paint(p: &'a Paint) -> Self {
        match p {
            Paint::Color(c) => PaintRef::Color(*c),
            Paint::Gradient(g) => PaintRef::Gradient(g),
            Paint::Pattern(pat) => PaintRef::Pattern {
                image: &pat.image,
                repeat_x: pat.repeat_x,
                repeat_y: pat.repeat_y,
                transform: pat.transform,
            },
        }
    }
}

struct Batch {
    ctx: RenderContext,
    resources: Resources,
    ops: u32,
    active_clips: Vec<ClipPath>,
    has_non_src_over: bool,
    target_transparent: bool,
    seeded_pixmap: bool,
    blend_mode: peniko::BlendMode,
}

impl Batch {
    fn new(ctx: RenderContext) -> Box<Self> {
        Box::new(Self {
            ctx,
            resources: Resources::new(),
            ops: 0,
            active_clips: Vec::new(),
            has_non_src_over: false,
            target_transparent: false,
            seeded_pixmap: false,
            blend_mode: peniko::BlendMode::default(),
        })
    }

    fn pop_all_clips(&mut self) {
        for _ in 0..self.active_clips.len() {
            self.ctx.pop_clip();
        }
        self.active_clips.clear();
    }

    fn reset(&mut self) {
        self.ctx.reset();
        self.ops = 0;
        self.active_clips.clear();
        self.has_non_src_over = false;
        self.target_transparent = false;
        self.seeded_pixmap = false;
        self.blend_mode = peniko::BlendMode::default();
    }
}

#[derive(Clone)]
struct OwnedDrawState {
    transform: Affine,
    alpha: f32,
    composite: Composite,
    clip: Vec<ClipPath>,
    shadow: Option<Shadow>,
    smoothing: bool,
    filter: Option<CanvasFilter>,
}

impl OwnedDrawState {
    fn from_ref(s: &DrawState<'_>) -> Self {
        Self {
            transform: s.transform,
            alpha: s.alpha,
            composite: s.composite,
            clip: s.clip.to_vec(),
            shadow: s.shadow,
            smoothing: s.smoothing,
            filter: s.filter.cloned(),
        }
    }

    fn shifted<'a>(&'a self, offset: Vec2, clip_buf: &'a mut Vec<ClipPath>) -> DrawState<'a> {
        let tr = Affine::translate(offset);
        clip_buf.clear();
        clip_buf.extend(self.clip.iter().map(|c| {
            let mut path = c.path.clone();
            path.apply_affine(tr);
            ClipPath { path, evenodd: c.evenodd }
        }));
        DrawState {
            transform: tr * self.transform,
            alpha: self.alpha,
            composite: self.composite,
            clip: clip_buf.as_slice(),
            shadow: self.shadow,
            smoothing: self.smoothing,
            filter: self.filter.as_ref(),
        }
    }
}

#[derive(Clone)]
enum LayerOp {
    Fill { path: BezPath, evenodd: bool, paint: Paint, state: OwnedDrawState },
    FillRect { rect: Rect, paint: Paint, state: OwnedDrawState },
    Stroke { path: BezPath, stroke: Stroke, paint: Paint, state: OwnedDrawState },
    DrawImage { image: Bitmap, src: Rect, dst: Rect, state: OwnedDrawState },
    DrawTransparent { width: u32, height: u32, src: Rect, dst: Rect, state: OwnedDrawState },
    ClearRect { rect: Rect, transform: Affine, clip: Vec<ClipPath> },
}

struct LayerFrame {
    pixmap: Option<Bitmap>,
    batch: Option<Box<Batch>>,
    ops: Option<Vec<LayerOp>>,
    clean: bool,
}

/// One canvas's bitmap.
pub struct Surface {
    width: u32,
    height: u32,
    /// Premultiplied RGBA; `None` until something is drawn. Shared with
    /// snapshots (`drawImage` of this canvas, patterns, `ImageBitmap`s) and
    /// copied on the next write while one is alive.
    pixmap: Option<Bitmap>,
    batch: Option<Box<Batch>>,
    /// True when the surface's pre-batch pixel contents are logically clean (transparent black,
    /// or opaque black when `opaque && layers.is_empty()`). When `pixmap` is `Some` and `clean`
    /// is true, `pixmap`'s buffer may still contain stale pixels from before a full-canvas clear
    /// and is overwritten lazily by `TargetInit::Clear` on `flush()` or cleared on demand by
    /// `materialize_clean()`.
    clean: bool,
    /// Bumped by every change of the pixels.
    generation: u64,
    /// The straight-alpha RGBA of [`Surface::straight_rgba`], for the
    /// generation it was made at.
    straight: Option<(u64, Arc<Vec<u8>>)>,
    /// The premultiplied-alpha RGBA of [`Surface::premultiplied_rgba`], for the
    /// generation it was made at.
    premul: Option<(u64, Arc<Vec<u8>>)>,
    /// Reusable scratch buffers for non-batched draws and clip masks.
    scratch_ctx: Option<Box<Batch>>,
    scratch_pixmap: Option<Pixmap>,
    scratch_sub_ctx: Option<Box<Batch>>,
    scratch_sub_pixmap: Option<Pixmap>,
    scratch_shadow: Option<Pixmap>,
    scratch_shadow_ctx: Option<Box<Batch>>,
    cached_clip: Option<(Vec<ClipPath>, Arc<Vec<u8>>)>,
    /// pyro: the surfaces `beginLayer` set aside: the bitmap, batch, and recorded ops of each
    /// enclosing level, outermost first. The fields above are the innermost layer's (transparent
    /// black when it starts), so every draw goes to the open layer without the callers knowing.
    layers: Vec<LayerFrame>,
    /// pyro: `getContext('2d', {alpha: false})` (HTML "opaque" canvas): the bitmap starts as opaque
    /// black, `clearRect` and `reset()` leave opaque black, and no draw makes a pixel transparent
    /// ([`Surface::force_opaque`]). A layer `beginLayer` opens is transparent as always.
    opaque: bool,
}

/// Bytes of the process's live [`Bitmap`]s: surfaces' bitmaps and every
/// snapshot, `ImageBitmap`, pattern and decoded image that outlives them.
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
/// Most bitmap bytes the process holds: past it, a draw that needs a new
/// bitmap draws nothing and an image that needs one does not decode (as a
/// browser's failed allocation).
const MAX_TOTAL: usize = 2 << 30;

/// [`ALLOCATED`] bytes, given back when the last handle to the pixels they
/// count goes.
#[derive(Debug)]
struct Charge(usize);

impl Charge {
    fn new(bytes: usize) -> Option<Charge> {
        let total = ALLOCATED.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if total > MAX_TOTAL {
            ALLOCATED.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        }
        Some(Charge(bytes))
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        ALLOCATED.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// Premultiplied pixels counted toward the process's bitmap budget
/// ([`MAX_TOTAL`]) for as long as any clone of the handle lives, whichever
/// surface, snapshot or image made it.
#[derive(Clone)]
pub struct Bitmap {
    page_charge: Option<Arc<pyro_raster::Reservation>>,
    pixmap: Arc<Pixmap>,
    _charge: Arc<Charge>,
}

impl Bitmap {
    /// `pixmap`, counted; `None` when the process's budget has no room.
    pub fn new(pixmap: Pixmap) -> Option<Bitmap> {
        let charge = Charge::new(pixmap.data_as_u8_slice().len())?;
        Some(Bitmap { pixmap: Arc::new(pixmap), _charge: Arc::new(charge), page_charge: None })
    }

    /// The pixels as the rasterizer takes them.
    pub fn pixmap(&self) -> &Arc<Pixmap> {
        &self.pixmap
    }

    /// Bytes this bitmap counts.
    pub fn byte_len(&self) -> usize {
        self._charge.0
    }
}

impl std::ops::Deref for Bitmap {
    type Target = Pixmap;
    fn deref(&self) -> &Pixmap {
        &self.pixmap
    }
}

impl std::fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitmap({}x{})", self.pixmap.width(), self.pixmap.height())
    }
}

/// Bitmap bytes the process holds now ([`Bitmap`]).
pub fn allocated_bytes() -> usize {
    ALLOCATED.load(Ordering::Relaxed)
}

fn settings(width: u16, height: u16) -> RenderContext {
    // One thread: scratch and small canvas work stays on its thread.
    let settings = RenderSettings { num_threads: 0, ..RenderSettings::default() };
    RenderContext::new_with(width, height, settings)
}

fn batch_settings(width: u16, height: u16) -> RenderContext {
    // Multi-thread large canvases (>= 800x600) outside fork-safe mode; the batch
    // RenderContext (and its pool) is reused across frames.
    let pixels = u64::from(width) * u64::from(height);
    let num_threads = if pixels >= 800 * 600 && !crate::fonts::fork_safe_fonts() {
        std::thread::available_parallelism()
            .map_or(0, |n| n.get().saturating_sub(1).clamp(0, 6) as u16)
    } else {
        0
    };
    let settings = RenderSettings { num_threads, ..RenderSettings::default() };
    RenderContext::new_with(width, height, settings)
}

/// Whether a `width` by `height` bitmap can be allocated.
pub fn valid_size(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) <= MAX_AREA
}

impl Surface {
    pub fn new(width: u32, height: u32) -> Surface {
        Surface {
            width,
            height,
            pixmap: None,
            batch: None,
            clean: true,
            generation: 0,
            straight: None,
            premul: None,
            scratch_ctx: None,
            scratch_pixmap: None,
            scratch_sub_ctx: None,
            scratch_sub_pixmap: None,
            scratch_shadow: None,
            scratch_shadow_ctx: None,
            cached_clip: None,
            layers: Vec::new(),
            opaque: false,
        }
    }

    /// Makes the surface opaque: its context was created with `alpha: false`. Called before
    /// anything is drawn; the bitmap is opaque black from now on.
    pub fn set_opaque(&mut self) {
        // (Lazy, as any canvas: no bitmap until something is drawn or read; none reads as opaque
        // black, `materialize_opaque`.)
        self.opaque = true;
    }

    /// An opaque canvas that has no bitmap yet shows opaque black: made now for a reader that needs
    /// the pixels (`snapshot`, `straight_rgba`, `get_image_data`, `beginLayer`).
    fn materialize_opaque(&mut self) {
        if self.opaque && self.layers.is_empty() && self.pixmap.is_none() {
            let _ = self.pixmap_mut();
        }
    }

    /// Whether the context was created with `alpha: false`.
    pub fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// Opaque black, premultiplied: what an opaque canvas starts and clears to.
    fn opaque_black(pixmap: &mut Pixmap) {
        let black = u32::from_ne_bytes([0, 0, 0, 255]);
        bytemuck::cast_slice_mut::<u8, u32>(pixmap.data_as_u8_slice_mut()).fill(black);
    }

    /// An opaque canvas's bitmap after a draw that may have made pixels transparent (`copy`,
    /// `destination-out`, `clearRect`, `putImageData`): what is left is what shows over black
    /// (the premultiplied colour), as Chromium's opaque surfaces keep it. Nothing for other canvases
    /// and for a layer (transparent until `endLayer` draws it).
    fn force_opaque(&mut self) {
        self.force_opaque_in(None);
    }

    /// [`Surface::force_opaque`] for the pixels of `area` (x0, y0, x1, y1: what the operation
    /// touched) only; `None` for the whole bitmap. The bitmap is made unique first (one a snapshot
    /// shares is copied), so the invariant holds on it.
    fn force_opaque_in(&mut self, area: Option<(usize, usize, usize, usize)>) {
        if !self.opaque || !self.layers.is_empty() {
            return;
        }
        let Some(pixmap) = self.pixmap_mut() else { return };
        let width = usize::from(pixmap.width());
        let data = pixmap.data_as_u8_slice_mut();
        match area {
            None => force_opaque_slice(data),
            Some((x0, y0, x1, y1)) => {
                let height = data.len() / 4 / width.max(1);
                let x0 = x0.min(width);
                let x1 = x1.min(width);
                if x0 >= x1 {
                    return;
                }
                for y in y0.min(height)..y1.min(height) {
                    let row = &mut data[(y * width + x0) * 4..(y * width + x1) * 4];
                    force_opaque_slice(row);
                }
            }
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether the bitmap exists (something was drawn or written).
    pub fn is_allocated(&self) -> bool {
        // (An opaque canvas shows black before anything is drawn.)
        self.opaque
            || self.pixmap.is_some()
            || self.batch.as_ref().is_some_and(|b| b.ops > 0)
            || self.layers.iter().any(|l| l.pixmap.is_some())
    }

    fn record_layer_op(&mut self, make: impl FnOnce() -> LayerOp) {
        if let Some(frame) = self.layers.last_mut() {
            if let Some(ops) = frame.ops.as_mut() {
                if ops.len() < 4096 {
                    ops.push(make());
                } else {
                    frame.ops = None;
                }
            }
        }
    }

    fn invalidate_layer_ops(&mut self) {
        if let Some(frame) = self.layers.last_mut() {
            frame.ops = None;
        }
    }

    /// HTML `beginLayer()`: later draws go to a new transparent layer, which `end_layer`
    /// composites onto what is drawn now.
    pub fn begin_layer(&mut self) {
        self.flush();
        self.materialize_clean();
        self.materialize_opaque();
        let parent = LayerFrame {
            pixmap: self.pixmap.take(),
            batch: self.batch.take(),
            ops: Some(Vec::new()),
            clean: self.clean,
        };
        self.layers.push(parent);
        self.clean = true;
        self.straight = None;
        self.premul = None;
        self.cached_clip = None;
    }

    /// HTML `beginLayer()` without a filter: skips recording per-draw `LayerOp` clones.
    pub fn begin_layer_unfiltered(&mut self) {
        self.flush();
        self.materialize_clean();
        self.materialize_opaque();
        let parent = LayerFrame {
            pixmap: self.pixmap.take(),
            batch: self.batch.take(),
            ops: None,
            clean: self.clean,
        };
        self.layers.push(parent);
        self.clean = true;
        self.straight = None;
        self.premul = None;
        self.cached_clip = None;
    }

    /// HTML `endLayer()`: the innermost layer is drawn onto its parent, whole and in device
    /// space, with `state`'s alpha, composite operator, shadow, clip and filter (the layer's
    /// own transform is already in its pixels, so `state.transform` is only used for the
    /// filter's coordinate space).
    pub fn end_layer(&mut self, state: &DrawState<'_>, layer_filter: Option<&CanvasFilter>) {
        let Some(frame) = self.layers.pop() else { return };
        self.flush();
        self.materialize_clean();
        let mut layer = std::mem::replace(&mut self.pixmap, frame.pixmap);
        self.batch = frame.batch;
        self.clean = frame.clean;
        self.changed();
        let Some((w, h)) = self.drawable() else { return };
        let [a, b, cc, d, _, _] = state.transform.as_coeffs();
        let linear_ctm = Affine::new([a, b, cc, d, 0.0, 0.0]);
        let mut ctx_filter = state.filter.cloned();
        let draw_alpha = state.alpha;
        let mut drop_shadow_from_filter: Option<Shadow> = None;
        if state.shadow.is_none() && (state.alpha - 1.0).abs() < 1e-6 {
            let single = match (layer_filter, ctx_filter.as_ref()) {
                (Some(lf), None) => Some((lf, true)),
                (None, Some(cf)) => Some((cf, false)),
                _ => None,
            };
            if let Some((f, is_layer_filter)) = single {
                if let Some(LayerFilterReach::DropShadow { dx, dy, rx, ry, color, opacity }) =
                    parse_layer_filter_reach(f)
                {
                    if rx == 0.0 && ry == 0.0 {
                        if let Some(c) = parse_drop_shadow_color(&color, &opacity) {
                            let (tdx, tdy) = if is_layer_filter {
                                (a * dx + cc * dy, b * dx + d * dy)
                            } else {
                                (dx, dy)
                            };
                            drop_shadow_from_filter = Some(Shadow {
                                color: c,
                                offset: Vec2::new(tdx, tdy),
                                blur: 0.0,
                            });
                            if !is_layer_filter {
                                ctx_filter = None;
                            }
                        }
                    }
                }
            }
        }
        if drop_shadow_from_filter.is_none() {
            if let Some(render) = FILTER_RENDERER.get() {
                if let Some(lf) = layer_filter {
                    let mut lf = lf.clone();
                    lf.transform = linear_ctm;
                    if let Some(expanded) = frame.ops.as_deref().filter(|o| !o.is_empty()).and_then(|ops| {
                        render_filtered_layer_ops(w, h, ops, &lf, linear_ctm, 1.0, *render)
                    }) {
                        layer = Some(expanded);
                    } else {
                        if let Some(device_lf) = device_space_layer_filter(&lf, linear_ctm) {
                            lf = device_lf;
                        }
                        let src = layer.as_ref().map(|b| (*b.pixmap()).clone()).unwrap_or_else(|| Arc::new(Pixmap::new(w, h)));
                        if let Some(filtered) = render(&src, &lf).filter(|p| p.width() == w && p.height() == h) {
                            layer = Bitmap::new(filtered);
                        }
                    }
                } else if let Some(cf) = ctx_filter.as_ref().filter(|_| (state.alpha - 1.0).abs() < 1e-6) {
                    if let Some(expanded) = frame.ops.as_deref().filter(|o| !o.is_empty()).and_then(|ops| {
                        render_filtered_layer_ops(w, h, ops, cf, Affine::IDENTITY, 1.0, *render)
                    }) {
                        layer = Some(expanded);
                        ctx_filter = None;
                    }
                }
            }
        }
        if let Some(shadow) = drop_shadow_from_filter {
            let fg = layer.as_ref().map(|b| (*b.pixmap()).clone()).unwrap_or_else(|| Arc::new(Pixmap::new(w, h)));
            let sh_bytes = if let Some(sh_src) = frame
                .ops
                .as_deref()
                .filter(|o| !o.is_empty())
                .and_then(|ops| replay_layer_ops(u32::from(w), u32::from(h), ops, shadow.offset))
            {
                composite::shadow_cropped(
                    sh_src.pixmap().data_as_u8_slice(),
                    usize::from(w),
                    usize::from(h),
                    0,
                    usize::from(w),
                    usize::from(h),
                    &shadow,
                )
            } else {
                composite::shadow(fg.data_as_u8_slice(), usize::from(w), usize::from(h), &shadow)
            };
            self.flush();
            let mask = self.clip_mask(state.clip);
            let op = state.composite;
            let alpha = state.alpha.clamp(0.0, 1.0);
            if let Some(pixmap) = self.pixmap_mut() {
                composite::apply_with_shadow(
                    pixmap.data_as_u8_slice_mut(),
                    &sh_bytes,
                    fg.data_as_u8_slice(),
                    usize::from(w),
                    usize::from(h),
                    alpha,
                    op,
                    mask.as_deref().map(Vec::as_slice),
                );
                self.force_opaque();
                self.changed();
            }
            return;
        }
        let whole = Rect::new(0.0, 0.0, f64::from(self.width), f64::from(self.height));
        // Zero-copy swap when parent is empty and layer composites 1:1 with SourceOver at full alpha.
        if ctx_filter.is_none()
            && state.shadow.is_none()
            && state.clip.is_empty()
            && state.composite == Composite::SourceOver
            && (draw_alpha - 1.0).abs() < 1e-6
            && (self.pixmap.is_none() || self.clean)
            && self.batch.as_ref().is_none_or(|b| b.ops == 0)
            && !(self.opaque && self.layers.is_empty())
        {
            if let Some(layer_bmp) = layer {
                self.pixmap = Some(layer_bmp);
                self.clean = false;
                self.changed();
                return;
            }
        }
        // One layer pixel lands on one canvas pixel: nothing to smooth.
        let state = DrawState {
            transform: Affine::IDENTITY,
            alpha: draw_alpha,
            smoothing: false,
            filter: ctx_filter.as_ref(),
            ..state.clone()
        };
        match layer {
            Some(layer) => self.draw_image(&layer, whole, whole, &state),
            // Nothing was drawn in it: a transparent layer, which a filter (feFlood, a
            // drop shadow's flood) or an operator such as `copy` still changes.
            None => self.draw_transparent_image(self.width, self.height, whole, whole, &state),
        }
    }

    /// HTML `endLayer()` when the layer was opened with a non-invertible CTM:
    /// discards the layer and restores the parent without compositing anything.
    pub fn discard_layer(&mut self) {
        let Some(frame) = self.layers.pop() else { return };
        self.pixmap = frame.pixmap;
        self.batch = frame.batch;
        self.clean = frame.clean;
        self.straight = None;
        self.premul = None;
        self.cached_clip = None;
    }

    /// Changes whenever the pixels may have.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// A new size (or the same one): the bitmap is cleared and released.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.pixmap = None;
        self.batch = None;
        self.clean = true;
        self.straight = None;
        self.premul = None;
        self.scratch_ctx = None;
        self.scratch_pixmap = None;
        self.scratch_sub_ctx = None;
        self.scratch_sub_pixmap = None;
        self.scratch_shadow = None;
        self.scratch_shadow_ctx = None;
        self.cached_clip = None;
        self.layers.clear();
        self.generation += 1;
        // (An opaque canvas is opaque black again: no bitmap reads as that.)
    }

    fn drawable(&self) -> Option<(u16, u16)> {
        valid_size(self.width, self.height).then_some((self.width as u16, self.height as u16))
    }

    /// If `self.clean` is set and a backing `pixmap` buffer exists, materializes the clean
    /// fill (transparent black, or opaque black for an opaque surface) into it now.
    fn materialize_clean(&mut self) {
        if !self.clean {
            return;
        }
        self.clean = false;
        let opaque = self.opaque && self.layers.is_empty();
        if let Some(bmp) = self.pixmap.as_mut() {
            if let Some(pixmap) = Arc::get_mut(&mut bmp.pixmap) {
                if opaque {
                    Self::opaque_black(pixmap);
                } else {
                    pixmap.data_as_u8_slice_mut().fill(0);
                }
            } else {
                self.pixmap = None;
            }
        }
    }

    /// [`Surface::drawable`], once the bitmap exists (allocated on the
    /// first draw, when the process's bitmap budget has room for it).
    fn reserve(&mut self) -> Option<(u16, u16)> {
        let size = self.drawable()?;
        if self.pixmap.is_none() {
            let (w, h) = size;
            let mut pixmap = Pixmap::new(w, h);
            if self.opaque && self.layers.is_empty() && !self.clean {
                Self::opaque_black(&mut pixmap);
            }
            self.pixmap = Some(Bitmap::new(pixmap)?);
        }
        Some(size)
    }

    /// The bitmap, allocated, for a caller guaranteed to overwrite every pixel (e.g.
    /// `TargetInit::Clear` flush or full-canvas opaque fill): skips clearing stale clean pixels.
    fn pixmap_mut_for_overwrite(&mut self) -> Option<&mut Pixmap> {
        let (w, h) = self.drawable()?;
        self.clean = false;
        let unique = self.pixmap.as_mut().is_some_and(|b| Arc::get_mut(&mut b.pixmap).is_some());
        if !unique {
            self.pixmap = Some(Bitmap::new(Pixmap::new(w, h))?);
        }
        Arc::get_mut(&mut self.pixmap.as_mut()?.pixmap)
    }

    /// The bitmap, allocated, for writing. One a snapshot still shares is
    /// copied first; the copy is counted, the snapshot keeps its own count.
    fn pixmap_mut(&mut self) -> Option<&mut Pixmap> {
        let (w, h) = self.drawable()?;
        self.materialize_clean();
        let unique = self.pixmap.as_mut().is_some_and(|b| Arc::get_mut(&mut b.pixmap).is_some());
        if !unique {
            let pixmap = match &self.pixmap {
                Some(shared) => Pixmap::clone(&shared.pixmap),
                None => {
                    let mut pixmap = Pixmap::new(w, h);
                    // An opaque canvas starts as opaque black; what is drawn composites over it.
                    // (Not a layer, which `beginLayer` opens transparent.)
                    if self.opaque && self.layers.is_empty() {
                        Self::opaque_black(&mut pixmap);
                    }
                    pixmap
                }
            };
            self.pixmap = Some(Bitmap::new(pixmap)?);
        }
        Arc::get_mut(&mut self.pixmap.as_mut()?.pixmap)
    }

    /// Rasterizes batched draws onto the bitmap.
    pub fn flush(&mut self) {
        let Some(mut batch) = self.batch.take() else { return };
        if batch.ops > 0 {
            batch.pop_all_clips();
            let was_clean = self.clean;
            let opaque = self.opaque && self.layers.is_empty();
            let need_force_opaque = batch.has_non_src_over;
            if batch.seeded_pixmap {
                if let Some((w, h)) = self.drawable() {
                    let mut dst = take_scratch_pixmap(&mut self.scratch_pixmap, w, h);
                    batch.ctx.flush();
                    let settings = RasterizerSettings {
                        target_init: TargetInit::Clear(Color::TRANSPARENT),
                        ..RasterizerSettings::default()
                    };
                    batch.ctx.render_with(&mut dst, &mut batch.resources, settings);
                    // Drop batch's Arc<Pixmap> reference to the old self.pixmap before swapping.
                    batch.reset();
                    self.clean = false;
                    if let Some(p) = self.pixmap.as_mut().and_then(|b| Arc::get_mut(&mut b.pixmap)) {
                        std::mem::swap(p, &mut dst);
                        self.scratch_pixmap = Some(dst);
                    } else if let Some(bmp) = Bitmap::new(dst) {
                        self.pixmap = Some(bmp);
                    }
                    if need_force_opaque {
                        self.force_opaque();
                    }
                } else {
                    batch.reset();
                }
            } else {
                let target_init = if batch.target_transparent {
                    TargetInit::Clear(Color::TRANSPARENT)
                } else if was_clean {
                    TargetInit::Clear(if opaque { Color::BLACK } else { Color::TRANSPARENT })
                } else {
                    TargetInit::SrcOver
                };
                let pixmap_opt = if was_clean || batch.target_transparent {
                    self.pixmap_mut_for_overwrite()
                } else {
                    self.pixmap_mut()
                };
                if let Some(pixmap) = pixmap_opt {
                    batch.ctx.flush();
                    let settings = RasterizerSettings { target_init, ..RasterizerSettings::default() };
                    batch.ctx.render_with(pixmap, &mut batch.resources, settings);
                }
                batch.reset();
                if need_force_opaque {
                    self.force_opaque();
                }
            }
        }
        self.batch = Some(batch);
    }

    fn changed(&mut self) {
        self.generation += 1;
        // The straight/premul copies are stale: release them now rather than at the next
        // snapshot.
        self.straight = None;
        self.premul = None;
    }

    /// The bitmap as it is now (premultiplied), `None` while nothing was
    /// drawn (transparent black).
    pub fn snapshot(&mut self) -> Option<Bitmap> {
        self.flush();
        self.materialize_clean();
        self.materialize_opaque();
        // pyro: with layers open the canvas shows what was drawn before the first one (a layer
        // is part of the drawing only once `endLayer` composites it).
        match self.layers.first() {
            Some(frame) => frame.pixmap.clone(),
            None => self.pixmap.clone(),
        }
    }

    /// Straight-alpha RGBA rows of the whole bitmap, `None` while nothing
    /// was drawn. Made once per change of the pixels.
    pub fn straight_rgba(&mut self) -> Option<Arc<Vec<u8>>> {
        self.flush();
        self.materialize_clean();
        self.materialize_opaque();
        if let Some(frame) = self.layers.first() {
            // Open layers: the base as snapshot() gives it, not cached (the pixels it counts do
            // not change until the layers close).
            let src = frame.pixmap.as_ref()?.data_as_u8_slice();
            let data = unpremultiply_to_vec(src);
            return Some(Arc::new(data));
        }
        let pixmap = self.pixmap.as_ref()?;
        if let Some((generation, data)) = &self.straight {
            if *generation == self.generation {
                return Some(data.clone());
            }
        }
        let src = pixmap.data_as_u8_slice();
        let data = if self.opaque && self.layers.is_empty() {
            src.to_vec()
        } else {
            unpremultiply_to_vec(src)
        };
        let data = Arc::new(data);
        self.straight = Some((self.generation, data.clone()));
        Some(data)
    }

    /// Premultiplied-alpha RGBA rows of the whole bitmap, `None` while nothing
    /// was drawn. Avoids a lossy premul -> straight -> premul roundtrip when
    /// compositing an sRGB `<canvas>` onto the page.
    pub fn premultiplied_rgba(&mut self) -> Option<Arc<Vec<u8>>> {
        self.flush();
        self.materialize_clean();
        self.materialize_opaque();
        if let Some(frame) = self.layers.first() {
            return Some(Arc::new(frame.pixmap.as_ref()?.data_as_u8_slice().to_vec()));
        }
        let pixmap = self.pixmap.as_ref()?;
        if let Some((generation, data)) = &self.premul {
            if *generation == self.generation {
                return Some(data.clone());
            }
        }
        let data = Arc::new(pixmap.data_as_u8_slice().to_vec());
        self.premul = Some((self.generation, data.clone()));
        Some(data)
    }

    /// Fills `path` (device coordinates).
    pub fn fill(&mut self, path: &BezPath, evenodd: bool, paint: &Paint, state: &DrawState<'_>) {
        if let Some(r) = axis_aligned_rect(path) {
            if rect_within_guard(r, self.width, self.height) {
                self.fill_rect(r, paint, state);
                return;
            }
        }
        let (guarded, has_curves) = guard_path_info(path, self.width, self.height);
        let path = if has_curves { fine_flatten(guarded, self.width, self.height) } else { guarded };
        self.record_layer_op(|| LayerOp::Fill {
            path: path.as_ref().clone(),
            evenodd,
            paint: paint.clone(),
            state: OwnedDrawState::from_ref(state),
        });
        let rule = if evenodd { Fill::EvenOdd } else { Fill::NonZero };
        self.draw_ref(
            PaintRef::from_paint(paint),
            state,
            Affine::IDENTITY,
            &mut || Some(path.bounding_box()),
            true,
            &mut |ctx, _| {
                ctx.set_fill_rule(rule);
                ctx.fill_path(&path);
            },
        );
    }

    /// Fills an axis-aligned rectangle `rect` (device coordinates), using direct pixel
    /// writes or `vello_cpu`'s `fill_rect` fast path.
    pub fn fill_rect(&mut self, rect: Rect, paint: &Paint, state: &DrawState<'_>) {
        let r = rect.abs();
        if r.width() == 0.0 || r.height() == 0.0 {
            return;
        }
        self.record_layer_op(|| LayerOp::FillRect {
            rect: r,
            paint: paint.clone(),
            state: OwnedDrawState::from_ref(state),
        });
        let has_filter = state.filter.is_some() && FILTER_RENDERER.get().is_some();
        if let Paint::Color(color) = *paint {
            if !has_filter && state.alpha.is_finite() {
                if let Some(clip_box) = integer_clip_rect(state.clip, self.width, self.height) {
                    let (cx0, cy0, cx1, cy1) = clip_box;
                    if let Some(shadow) = state.visible_shadow() {
                        let op = state.composite;
                        if composite::is_porter_duff(op)
                            && composite::bounded(op)
                            && r.x0.fract() == 0.0
                            && r.y0.fract() == 0.0
                            && r.x1.fract() == 0.0
                            && r.y1.fract() == 0.0
                            && shadow.offset.x.fract() == 0.0
                            && shadow.offset.y.fract() == 0.0
                        {
                            if cx0 >= cx1
                                || cy0 >= cy1
                                || r.x0 >= r.x1
                                || r.y0 >= r.y1
                                || (state.alpha <= 0.0 && op == Composite::SourceOver)
                            {
                                return;
                            }
                            self.flush();
                            let Some((w, h)) = self.drawable() else { return };
                            let (uw, uh) = (usize::from(w), usize::from(h));
                            let Some(pixmap) = self.pixmap_mut() else { return };
                            let alpha = state.alpha.clamp(0.0, 1.0);
                            let far = 2.0 * (1e6 + 64.0 * f64::from(w.max(h)));
                            if shadow.offset.x.abs() <= far && shadow.offset.y.abs() <= far {
                                let ox = shadow.offset.x as i64;
                                let oy = shadow.offset.y as i64;
                                let shifted = (
                                    r.x0 as i64 + ox,
                                    r.y0 as i64 + oy,
                                    r.x1 as i64 + ox,
                                    r.y1 as i64 + oy,
                                );
                                let src_alpha = color.components[3].clamp(0.0, 1.0);
                                composite::shadow_solid_rect_apply(
                                    pixmap.data_as_u8_slice_mut(),
                                    uw,
                                    uh,
                                    shifted,
                                    clip_box,
                                    src_alpha,
                                    alpha,
                                    op,
                                    &shadow,
                                );
                            }
                            if let Some((x0, y0, x1, y1)) =
                                integer_rect_clamped(r, u32::from(w), u32::from(h))
                            {
                                if x0 < x1 && y0 < y1 {
                                    let sp = color.premultiply().to_rgba8().to_u8_array();
                                    composite::fill_solid_rect_clipped(
                                        pixmap.data_as_u8_slice_mut(),
                                        uw,
                                        uh,
                                        (x0, y0, x1, y1),
                                        clip_box,
                                        sp,
                                        alpha,
                                        op,
                                    );
                                }
                            }
                            self.force_opaque_in(Some(clip_box));
                            self.changed();
                            return;
                        }
                    } else if let Some((x0, y0, x1, y1)) = integer_rect_clamped(r, self.width, self.height) {
                        if cx0 >= cx1 || cy0 >= cy1 {
                            return;
                        }
                        if state.composite == Composite::SourceOver {
                            if state.alpha <= 0.0 {
                                return;
                            }
                            let bx0 = x0.max(cx0);
                            let by0 = y0.max(cy0);
                            let bx1 = x1.min(cx1);
                            let by1 = y1.min(cy1);
                            if bx0 >= bx1 || by0 >= by1 {
                                return;
                            }
                            if self.batch.as_ref().is_none_or(|b| b.ops == 0) {
                                let Some((w, h)) = self.drawable() else { return };
                                let (uw, uh) = (usize::from(w), usize::from(h));
                                let sp = color.multiply_alpha(state.alpha).premultiply().to_rgba8().to_u8_array();
                                let full_overwrite =
                                    sp[3] == 255 && bx0 == 0 && by0 == 0 && bx1 == uw && by1 == uh;
                                let Some(pixmap) = (if full_overwrite {
                                    self.pixmap_mut_for_overwrite()
                                } else {
                                    self.pixmap_mut()
                                }) else {
                                    return;
                                };
                                composite::fill_solid_rect_clipped(
                                    pixmap.data_as_u8_slice_mut(),
                                    uw,
                                    uh,
                                    (bx0, by0, bx1, by1),
                                    clip_box,
                                    sp,
                                    1.0,
                                    Composite::SourceOver,
                                );
                                self.changed();
                                return;
                            }
                        } else if self.batch.as_ref().is_none_or(|b| b.ops == 0)
                            || batchable_blend_mode(state.composite, &PaintRef::Color(color), state.alpha).is_none()
                        {
                            self.flush();
                            let Some((w, h)) = self.drawable() else { return };
                            let (uw, uh) = (usize::from(w), usize::from(h));
                            let op = state.composite;
                            let full_overwrite = op == Composite::Copy
                                && x0 == 0
                                && y0 == 0
                                && x1 == uw
                                && y1 == uh
                                && clip_box == (0, 0, uw, uh);
                            let Some(pixmap) = (if full_overwrite {
                                self.pixmap_mut_for_overwrite()
                            } else {
                                self.pixmap_mut()
                            }) else {
                                return;
                            };
                            let sp = color.premultiply().to_rgba8().to_u8_array();
                            composite::fill_solid_rect_clipped(
                                pixmap.data_as_u8_slice_mut(),
                                uw,
                                uh,
                                (x0, y0, x1, y1),
                                clip_box,
                                sp,
                                state.alpha.clamp(0.0, 1.0),
                                op,
                            );
                            let dirty = if composite::bounded(op) {
                                Some((x0.max(cx0), y0.max(cy0), x1.min(cx1), y1.min(cy1)))
                            } else {
                                Some(clip_box)
                            };
                            self.force_opaque_in(dirty);
                            self.changed();
                            return;
                        }
                    }
                }
            }
        }
        self.draw_ref(
            PaintRef::from_paint(paint),
            state,
            Affine::IDENTITY,
            &mut || Some(r),
            true,
            &mut |ctx, _| {
                ctx.set_fill_rule(Fill::NonZero);
                ctx.fill_rect(&r);
            },
        );
    }

    /// Strokes `path` (device coordinates) with `stroke` in the user space
    /// of `state.transform`. A transform that cannot be inverted draws
    /// nothing.
    pub fn stroke(&mut self, path: &BezPath, stroke: &Stroke, paint: &Paint, state: &DrawState<'_>) {
        let t = state.transform;
        if !invertible(t) {
            return;
        }
        let guarded = guard_path(path, self.width, self.height);
        self.record_layer_op(|| LayerOp::Stroke {
            path: guarded.as_ref().clone(),
            stroke: stroke.clone(),
            paint: paint.clone(),
            state: OwnedDrawState::from_ref(state),
        });
        let t_inv = if t == Affine::IDENTITY { Affine::IDENTITY } else { t.inverse() };
        let user: std::borrow::Cow<'_, BezPath> = if t == Affine::IDENTITY {
            std::borrow::Cow::Borrowed(guarded.as_ref())
        } else {
            std::borrow::Cow::Owned(t_inv * guarded.as_ref())
        };
        // A pen wider than the canvas many times over covers what the
        // canvas shows; the stroker's work grows with the width. pyro: the
        // pen is narrowed no further than twice the extent of the path and
        // the canvas together (user space; up to 16 times the plain limit):
        // every canvas point then lies within half a pen of every path
        // point, so the body, caps and joins (miters scale about their
        // corner) cover the canvas as the wider pen does (WPT
        // 2d.line.miter.obtuse: a 1600 px miter corner 800 px off a 100 px
        // canvas).
        let scale = stretch(t);
        let mut limit = 4.0 * (f64::from(self.width) + f64::from(self.height)) / scale.max(1e-9);
        if stroke.width > limit {
            let canvas = Rect::new(0.0, 0.0, f64::from(self.width), f64::from(self.height));
            let corners = [
                canvas.origin(),
                Point::new(canvas.x1, 0.0),
                Point::new(0.0, canvas.y1),
                Point::new(canvas.x1, canvas.y1),
            ];
            let reach = corners.iter().fold(user.bounding_box(), |r, c| r.union_pt(t_inv * *c));
            let extent = 2.0 * reach.width().hypot(reach.height());
            if extent.is_finite() {
                limit = limit.max(extent.min(16.0 * limit));
            }
        }
        let drop_dashes = if !stroke.dash_pattern.is_empty() {
            let period: f64 = stroke.dash_pattern.iter().sum();
            period.is_nan() || period <= 0.0 || control_length(&user) / period > MAX_DASHES
        } else {
            false
        };
        let eff_stroke: std::borrow::Cow<'_, Stroke> = if stroke.width > limit || drop_dashes {
            let mut s = stroke.clone();
            if s.width > limit {
                s.width = limit;
            }
            if drop_dashes {
                s.dash_pattern.clear();
            }
            std::borrow::Cow::Owned(s)
        } else {
            std::borrow::Cow::Borrowed(stroke)
        };
        let union = if eff_stroke.dash_pattern.is_empty() {
            overlapping_polyline_stroke(&user, &eff_stroke)
        } else {
            None
        };
        let curved_fill = if union.is_none()
            && eff_stroke.dash_pattern.is_empty()
            && eff_stroke.width > 0.0
            && user.elements().iter().any(|el| matches!(el, PathEl::QuadTo(..) | PathEl::CurveTo(..)))
        {
            let bounds = user.bounding_box();
            let max_dim = 16.0 * f64::from(self.width.max(self.height)).max(256.0) / scale.max(1e-3);
            if bounds.width() <= max_dim && bounds.height() <= max_dim {
                let tol = (0.05 / scale.max(1e-3)).min(0.05);
                let expanded =
                    kurbo::stroke(user.elements().iter().copied(), &eff_stroke, &kurbo::StrokeOpts::default(), tol);
                Some(expanded)
            } else {
                None
            }
        } else {
            None
        };
        self.draw_ref(
            PaintRef::from_paint(paint),
            state,
            t,
            &mut || union.as_ref().or(curved_fill.as_ref()).map(|p| t.transform_rect_bbox(p.bounding_box())),
            true,
            &mut |ctx, _| {
                if let Some(union) = &union {
                    ctx.set_fill_rule(Fill::NonZero);
                    ctx.fill_path(union);
                } else if let Some(expanded) = &curved_fill {
                    ctx.set_fill_rule(Fill::NonZero);
                    ctx.fill_path(expanded);
                } else {
                    ctx.set_stroke(eff_stroke.as_ref().clone());
                    ctx.stroke_path(&user);
                }
            },
        );
    }

    /// `drawImage`: the `src` rectangle of `image` into the `dst` rectangle
    /// (user space). `src` is clipped to the image, `dst` with it.
    pub fn draw_image(&mut self, image: &Bitmap, src: Rect, dst: Rect, state: &DrawState<'_>) {
        self.record_layer_op(|| LayerOp::DrawImage {
            image: image.clone(),
            src,
            dst,
            state: OwnedDrawState::from_ref(state),
        });
        let size = (f64::from(image.width()), f64::from(image.height()));
        let Some((clipped, dst, mut to_dst)) = image_placement(size, src, dst) else { return };
        let t = state.transform;
        if !invertible(t) {
            return;
        }
        // Direct 1:1 integer pixel blit when no non-rect clip/shadow/filter and pure translation.
        let has_filter = state.filter.is_some() && FILTER_RENDERER.get().is_some();
        let [ta, tb, tc, td, te, tf] = t.as_coeffs();
        if state.visible_shadow().is_none()
            && !has_filter
            && state.alpha.is_finite()
            && ta == 1.0
            && tb == 0.0
            && tc == 0.0
            && td == 1.0
            && (dst.width() - clipped.width()).abs() == 0.0
            && (dst.height() - clipped.height()).abs() == 0.0
            && clipped.x0.fract() == 0.0
            && clipped.y0.fract() == 0.0
            && clipped.x1.fract() == 0.0
            && clipped.y1.fract() == 0.0
        {
            if let Some(clip_box) = integer_clip_rect(state.clip, self.width, self.height) {
                let (cx0, cy0, cx1, cy1) = clip_box;
                if cx0 >= cx1 || cy0 >= cy1 {
                    return;
                }
                let dev_x0 = dst.x0 + te;
                let dev_y0 = dst.y0 + tf;
                let dev_x1 = dst.x1 + te;
                let dev_y1 = dst.y1 + tf;
                if dev_x0.fract() == 0.0
                    && dev_y0.fract() == 0.0
                    && dev_x1.fract() == 0.0
                    && dev_y1.fract() == 0.0
                {
                    let can_direct = state.composite != Composite::SourceOver
                        || self.batch.as_ref().is_none_or(|b| b.ops == 0);
                    if can_direct {
                        if state.composite == Composite::SourceOver && state.alpha <= 0.0 {
                            return;
                        }
                        if state.composite != Composite::SourceOver {
                            self.flush();
                        }
                        let Some((w, h)) = self.drawable() else { return };
                        let (uw, uh) = (usize::from(w), usize::from(h));
                        let dx0 = dev_x0.clamp(0.0, f64::from(w)) as usize;
                        let dy0 = dev_y0.clamp(0.0, f64::from(h)) as usize;
                        let dx1 = dev_x1.clamp(0.0, f64::from(w)) as usize;
                        let dy1 = dev_y1.clamp(0.0, f64::from(h)) as usize;
                        let copy_w = dx1.saturating_sub(dx0);
                        let copy_h = dy1.saturating_sub(dy0);
                        let op = state.composite;
                        if copy_w == 0 || copy_h == 0 {
                            if !composite::bounded(op) {
                                let full_clear = clip_box == (0, 0, uw, uh);
                                let Some(pixmap) = (if full_clear {
                                    self.pixmap_mut_for_overwrite()
                                } else {
                                    self.pixmap_mut()
                                }) else {
                                    return;
                                };
                                let data = pixmap.data_as_u8_slice_mut();
                                if full_clear {
                                    data.fill(0);
                                } else {
                                    for y in cy0..cy1 {
                                        data[(y * uw + cx0) * 4..(y * uw + cx1) * 4].fill(0);
                                    }
                                }
                                self.force_opaque_in(Some(clip_box));
                                self.changed();
                            }
                            return;
                        }
                        let sx0 = (clipped.x0 as i64 + (dx0 as i64 - dev_x0 as i64)) as usize;
                        let sy0 = (clipped.y0 as i64 + (dy0 as i64 - dev_y0 as i64)) as usize;
                        let alpha = state.alpha.clamp(0.0, 1.0);
                        let full_overwrite = op == Composite::Copy
                            && (alpha - 1.0).abs() < 1e-6
                            && dx0 == 0
                            && dy0 == 0
                            && copy_w == uw
                            && copy_h == uh
                            && clip_box == (0, 0, uw, uh);
                        let Some(pixmap) = (if full_overwrite {
                            self.pixmap_mut_for_overwrite()
                        } else {
                            self.pixmap_mut()
                        }) else {
                            return;
                        };
                        composite::blit_rect_clipped(
                            pixmap.data_as_u8_slice_mut(),
                            uw,
                            uh,
                            (dx0, dy0),
                            clip_box,
                            image.data_as_u8_slice(),
                            usize::from(image.width()),
                            (sx0, sy0),
                            copy_w,
                            copy_h,
                            alpha,
                            op,
                        );
                        let dirty = if composite::bounded(op) {
                            Some((dx0.max(cx0), dy0.max(cy0), dx1.min(cx1), dy1.min(cy1)))
                        } else {
                            Some(clip_box)
                        };
                        self.force_opaque_in(dirty);
                        self.changed();
                        return;
                    }
                }
            }
        }
        if !state.smoothing {
            // Break exact half-pixel ties downward when nearest-neighbor sampling
            // (matches Skia/Blink, e.g. WPT drawimage_canvas scenario 12).
            to_dst = Affine::translate((1e-5, 1e-5)) * to_dst;
        }
        let paint = PaintRef::Pattern { image, repeat_x: false, repeat_y: false, transform: to_dst };
        // Axis-aligned transform fast path: skip BezPath allocation and use fill_rect.
        if tb == 0.0 && tc == 0.0 {
            let dev_rect = t.transform_rect_bbox(dst);
            if rect_within_guard(dev_rect, self.width, self.height) {
                self.draw_ref(paint, state, Affine::IDENTITY, &mut || Some(dev_rect), false, &mut |ctx, _| {
                    ctx.fill_rect(&dev_rect);
                });
                return;
            }
        }
        // The destination as a device path, guarded like any other.
        let mut raw_path = BezPath::new();
        raw_path.move_to(t * Point::new(dst.x0, dst.y0));
        raw_path.line_to(t * Point::new(dst.x1, dst.y0));
        raw_path.line_to(t * Point::new(dst.x1, dst.y1));
        raw_path.line_to(t * Point::new(dst.x0, dst.y1));
        raw_path.close_path();
        let path = guard_path(&raw_path, self.width, self.height);
        let clip_pattern_band = !matches!(path, std::borrow::Cow::Borrowed(_));
        self.draw_ref(
            paint,
            state,
            Affine::IDENTITY,
            &mut || Some(path.bounding_box()),
            clip_pattern_band,
            &mut |ctx, _| ctx.fill_path(&path),
        );
    }

    /// `drawImage` of a `width` by `height` source without a bitmap (a canvas
    /// with no context, or one not drawn on yet): transparent black pixels,
    /// which change the bitmap only under operators that a transparent source
    /// does not leave alone (`copy`, `source-in`, ...).
    pub fn draw_transparent_image(&mut self, width: u32, height: u32, src: Rect, dst: Rect, state: &DrawState<'_>) {
        self.record_layer_op(|| LayerOp::DrawTransparent {
            width,
            height,
            src,
            dst,
            state: OwnedDrawState::from_ref(state),
        });
        if composite::bounded(state.composite) && state.filter.is_none() {
            return;
        }
        let Some((_, dst, _)) = image_placement((f64::from(width), f64::from(height)), src, dst) else { return };
        let t = state.transform;
        if !invertible(t) {
            return;
        }
        let raw_path = t * dst.to_path(0.1);
        let path = guard_path(&raw_path, self.width, self.height);
        let paint = PaintRef::Color(Color::from_rgba8(0, 0, 0, 0));
        self.draw_ref(
            paint,
            state,
            Affine::IDENTITY,
            &mut || Some(path.bounding_box()),
            true,
            &mut |ctx, _| ctx.fill_path(&path),
        );
    }

    /// Draws a laid out text at `origin` (user space: the alphabetic baseline
    /// of the first glyph), squeezed horizontally by `x_scale`.
    pub fn text(
        &mut self,
        layout: &text::TextLayout,
        origin: Point,
        x_scale: f64,
        stroke: Option<&Stroke>,
        paint: &Paint,
        state: &DrawState<'_>,
    ) {
        self.invalidate_layer_ops();
        let t = state.transform;
        if !invertible(t) || layout.runs.is_empty() {
            return;
        }
        let g = t * Affine::translate(origin.to_vec2()) * Affine::scale_non_uniform(x_scale, 1.0);
        // Glyphs this large (device px) or this far away would take the
        // rasterizer long to outline and show nothing a canvas can hold.
        let device_size = stretch(g) * f64::from(layout.runs[0].size);
        let far = 1e7 + 64.0 * f64::from(self.width.max(self.height));
        let [.., e, f] = g.as_coeffs();
        if device_size.is_nan() || device_size > 1e5 || !(e.abs() <= far && f.abs() <= far) {
            return;
        }
        self.draw_ref(
            PaintRef::from_paint(paint),
            state,
            g,
            &mut || if stroke.is_none() { layout.ink.map(|r| g.transform_rect_bbox(r)) } else { None },
            true,
            &mut |ctx, resources| {
                if let Some(stroke) = stroke {
                    ctx.set_stroke(stroke.clone());
                }
                for run in &layout.runs {
                    let glyphs = run.glyphs.iter().copied();
                    let mut builder = ctx.glyph_run(resources, &run.font).font_size(run.size).hint(false);
                    if let Some(skew) = run.skew {
                        builder = builder.glyph_transform(Affine::skew(f64::from(skew).to_radians().tan(), 0.0));
                    }
                    let builder = builder.normalized_coords(bytemuck::cast_slice(&run.coords));
                    let _ = if stroke.is_some() { builder.stroke_glyphs(glyphs) } else { builder.fill_glyphs(glyphs) };
                }
            },
        );
    }

    /// `clearRect`: the rectangle (user space), within the clipping region,
    /// becomes transparent black.
    pub fn clear_rect(&mut self, rect: Rect, transform: Affine, clip: &[ClipPath]) {
        self.record_layer_op(|| LayerOp::ClearRect { rect, transform, clip: clip.to_vec() });
        let Some((w, h)) = self.drawable() else { return };
        if (self.pixmap.is_none() && !self.is_allocated())
            || (self.clean && self.batch.as_ref().is_none_or(|b| b.ops == 0))
        {
            return;
        }
        let rect = rect.abs();
        if rect.width() == 0.0 || rect.height() == 0.0 || !invertible(transform) {
            return;
        }
        let int_clip = integer_clip_rect(clip, self.width, self.height);
        if let Some((cx0, cy0, cx1, cy1)) = int_clip {
            if cx0 >= cx1 || cy0 >= cy1 {
                return;
            }
        }
        let device = transform.transform_rect_bbox(rect);
        let whole = Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
        let axis_aligned = transform.as_coeffs()[1] == 0.0 && transform.as_coeffs()[2] == 0.0;
        if clip.is_empty() && axis_aligned && device.contains_rect(whole) {
            // The whole bitmap: what was batched is dropped with it, and clearing the backing
            // buffer is deferred via `self.clean` so the next `flush()` overwrites directly with
            // `TargetInit::Clear`.
            if let Some(batch) = self.batch.as_mut() {
                batch.reset();
            }
            let unique = self.pixmap.as_mut().is_some_and(|b| Arc::get_mut(&mut b.pixmap).is_some());
            if !unique {
                // Shared with a snapshot: drop our reference so the snapshot keeps its pixels.
                self.pixmap = None;
            }
            self.clean = true;
            self.changed();
            return;
        }
        let (x0, y0, x1, y1) = device_bounds_in(Some(device), usize::from(w), usize::from(h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let opaque = self.opaque && self.layers.is_empty();
        if let Some((clx0, cly0, clx1, cly1)) = int_clip {
            if axis_aligned
                && device.x0.fract() == 0.0
                && device.y0.fract() == 0.0
                && device.x1.fract() == 0.0
                && device.y1.fract() == 0.0
            {
                let cx0 = ((device.x0 as i64).clamp(0, i64::from(w)) as usize).max(clx0);
                let cy0 = ((device.y0 as i64).clamp(0, i64::from(h)) as usize).max(cly0);
                let cx1 = ((device.x1 as i64).clamp(0, i64::from(w)) as usize).min(clx1);
                let cy1 = ((device.y1 as i64).clamp(0, i64::from(h)) as usize).min(cly1);
                if cx0 >= cx1 || cy0 >= cy1 {
                    return;
                }
                self.flush();
                let Some(pixmap) = self.pixmap_mut() else { return };
                let uw = usize::from(w);
                let data = pixmap.data_as_u8_slice_mut();
                if opaque {
                    let black = u32::from_ne_bytes([0, 0, 0, 255]);
                    for y in cy0..cy1 {
                        let row = &mut data[(y * uw + cx0) * 4..(y * uw + cx1) * 4];
                        bytemuck::cast_slice_mut::<u8, u32>(row).fill(black);
                    }
                } else {
                    for y in cy0..cy1 {
                        data[(y * uw + cx0) * 4..(y * uw + cx1) * 4].fill(0);
                    }
                }
                self.changed();
                return;
            }
        }
        self.flush();
        let (bw, bh) = ((x1 - x0) as u16, (y1 - y0) as u16);
        let shift = Affine::translate((-(x0 as f64), -(y0 as f64)));
        let coverage = coverage_with(&mut self.scratch_ctx, &mut self.scratch_pixmap, bw, bh, &mut |ctx| {
            ctx.set_transform(shift * transform);
            ctx.fill_rect(&rect);
        });
        let mask = self.clip_mask(clip);
        let Some(pixmap) = self.pixmap_mut() else { return };
        composite::clear_subrect(
            pixmap.data_as_u8_slice_mut(),
            usize::from(w),
            (x0, y0, x1, y1),
            &coverage,
            mask.as_deref().map(Vec::as_slice),
        );
        self.force_opaque_in(Some((x0, y0, x1, y1)));
        self.changed();
    }

    /// Straight RGBA of the `w` by `h` rectangle at (`x`, `y`) (any of it
    /// outside the bitmap is transparent black).
    pub fn get_image_data(&mut self, x: i64, y: i64, w: u32, h: u32) -> Vec<u8> {
        let total = w as usize * h as usize * 4;
        if total == 0 {
            return Vec::new();
        }
        self.flush();
        let opaque = self.opaque && self.layers.is_empty();
        if self.clean {
            let mut out = vec![0u8; total];
            if opaque {
                let Some((pw, ph)) = self.drawable() else { return out };
                let (pw, ph) = (i64::from(pw), i64::from(ph));
                let black = u32::from_ne_bytes([0, 0, 0, 255]);
                let x0 = x.max(0);
                let x1 = (x + i64::from(w)).min(pw);
                if x0 < x1 {
                    for row in 0..i64::from(h) {
                        let sy = y + row;
                        if sy < 0 || sy >= ph {
                            continue;
                        }
                        let start = ((row * i64::from(w) + (x0 - x)) * 4) as usize;
                        let len = ((x1 - x0) * 4) as usize;
                        bytemuck::cast_slice_mut::<u8, u32>(&mut out[start..start + len]).fill(black);
                    }
                }
            }
            return out;
        }
        self.materialize_opaque();
        let Some(pixmap) = self.pixmap.as_ref() else { return vec![0u8; total] };
        let (pw, ph) = (i64::from(pixmap.width()), i64::from(pixmap.height()));
        let data = pixmap.data_as_u8_slice();
        let in_bounds = x >= 0 && y >= 0 && x + i64::from(w) <= pw && y + i64::from(h) <= ph;
        if in_bounds {
            let mut out = Vec::with_capacity(total);
            // SAFETY: every row below writes all `w * 4` bytes of each row (`h` rows = `total` bytes).
            let out_slice = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr(), total) };
            let row_bytes = w as usize * 4;
            if x == 0 && i64::from(w) == pw {
                let src = &data[(y * pw * 4) as usize..(y * pw * 4) as usize + total];
                if opaque {
                    out_slice.copy_from_slice(src);
                } else {
                    unpremultiply_copy(src, out_slice);
                }
            } else {
                for row in 0..h as usize {
                    let sy = y as usize + row;
                    let src_start = (sy * pw as usize + x as usize) * 4;
                    let src = &data[src_start..src_start + row_bytes];
                    let dst = &mut out_slice[row * row_bytes..(row + 1) * row_bytes];
                    if opaque {
                        dst.copy_from_slice(src);
                    } else {
                        unpremultiply_copy(src, dst);
                    }
                }
            }
            // SAFETY: all `total` bytes were initialized above.
            unsafe {
                out.set_len(total);
            }
            return out;
        }
        let mut out = vec![0u8; total];
        let x0 = x.max(0);
        let x1 = (x + i64::from(w)).min(pw);
        if x0 < x1 {
            for row in 0..i64::from(h) {
                let sy = y + row;
                if sy < 0 || sy >= ph {
                    continue;
                }
                let src = &data[((sy * pw + x0) * 4) as usize..((sy * pw + x1) * 4) as usize];
                let start = ((row * i64::from(w) + (x0 - x)) * 4) as usize;
                let dst = &mut out[start..start + src.len()];
                if opaque {
                    dst.copy_from_slice(src);
                } else {
                    unpremultiply_copy(src, dst);
                }
            }
        }
        out
    }

    /// `putImageData`: straight RGBA `data` (`width` by `height`) written at
    /// (`dx`, `dy`), only its `dirty` rectangle (in `data`'s pixels, already
    /// clamped to it). No compositing, transform or clipping.
    pub fn put_image_data(
        &mut self,
        data: &[u8],
        width: u32,
        height: u32,
        dx: i64,
        dy: i64,
        dirty: (u32, u32, u32, u32),
    ) {
        if data.len() < width as usize * height as usize * 4 {
            return;
        }
        let (bx, by, bw, bh) = dirty;
        if bw == 0 || bh == 0 {
            return;
        }
        let Some((pw, ph)) = self.drawable() else { return };
        // Nothing of it lands on the bitmap: nothing to allocate.
        let (x0, y0) = ((dx + i64::from(bx)).max(0), (dy + i64::from(by)).max(0));
        let (x1, y1) = (
            (dx + i64::from(bx) + i64::from(bw)).min(i64::from(pw)),
            (dy + i64::from(by) + i64::from(bh)).min(i64::from(ph)),
        );
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.flush();
        let opaque = self.opaque && self.layers.is_empty();
        let full_overwrite = x0 == 0 && y0 == 0 && x1 == i64::from(pw) && y1 == i64::from(ph);
        let Some(pixmap) = (if full_overwrite { self.pixmap_mut_for_overwrite() } else { self.pixmap_mut() }) else {
            return;
        };
        let pw = i64::from(pw);
        let out = pixmap.data_as_u8_slice_mut();
        let copy_bytes = ((x1 - x0) * 4) as usize;
        if dx == 0 && x0 == 0 && i64::from(width) == pw && x1 == pw {
            let src_start = ((y0 - dy) * i64::from(width) * 4) as usize;
            let dst_start = (y0 * pw * 4) as usize;
            let len = ((y1 - y0) * pw * 4) as usize;
            premultiply_copy(&data[src_start..src_start + len], &mut out[dst_start..dst_start + len], opaque);
        } else {
            for y in y0..y1 {
                let sy = y - dy;
                let src_start = ((sy * i64::from(width) + (x0 - dx)) * 4) as usize;
                let src = &data[src_start..src_start + copy_bytes];
                let dst_start = ((y * pw + x0) * 4) as usize;
                let dst = &mut out[dst_start..dst_start + copy_bytes];
                premultiply_copy(src, dst, opaque);
            }
        }
        self.changed();
    }

    /// The bitmap in `encoding`; `None` when it has no pixels to encode
    /// (a zero-sized or too large canvas) or the encoder failed.
    pub fn encode(&mut self, encoding: Encoding) -> Option<Vec<u8>> {
        self.encode_with_cicp(encoding, None)
    }

    /// [`Surface::encode`] with an optional PNG `cICP` color-space chunk.
    pub fn encode_with_cicp(&mut self, encoding: Encoding, cicp: Option<[u8; 4]>) -> Option<Vec<u8>> {
        let (w, h) = self.drawable()?;
        if let Encoding::Jpeg(quality) = encoding {
            self.flush();
            self.materialize_clean();
            self.materialize_opaque();
            let pixmap = match self.layers.first() {
                Some(frame) => frame.pixmap.as_ref(),
                None => self.pixmap.as_ref(),
            };
            return match pixmap {
                Some(bmp) => codec::encode_premultiplied_jpeg(bmp.data_as_u8_slice(), u32::from(w), u32::from(h), quality),
                None => {
                    let zeros = vec![0u8; usize::from(w) * usize::from(h) * 4];
                    codec::encode_premultiplied_jpeg(&zeros, u32::from(w), u32::from(h), quality)
                }
            };
        }
        if self.opaque && self.layers.is_empty() {
            self.flush();
            self.materialize_clean();
            self.materialize_opaque();
            if let Some(bmp) = self.pixmap.as_ref() {
                return codec::encode_with_cicp(bmp.data_as_u8_slice(), u32::from(w), u32::from(h), encoding, cicp);
            }
        }
        let rgba = match self.straight_rgba() {
            Some(data) => data,
            None => Arc::new(vec![0; usize::from(w) * usize::from(h) * 4]),
        };
        codec::encode_with_cicp(&rgba, u32::from(w), u32::from(h), encoding, cicp)
    }

    /// One draw: `draw` issues the geometry with the paint set, in the
    /// coordinate system `geometry` (the scene transform it should use).
    #[allow(clippy::too_many_arguments)]
    fn draw_ref(
        &mut self,
        paint: PaintRef<'_>,
        state: &DrawState<'_>,
        geometry: Affine,
        bounds_fn: &mut dyn FnMut() -> Option<Rect>,
        clip_pattern_band: bool,
        draw: &mut dyn FnMut(&mut RenderContext, &mut Resources),
    ) {
        if !state.alpha.is_finite() {
            return;
        }
        let shadow = state.visible_shadow();
        let filter = state.filter.filter(|_| FILTER_RENDERER.get().is_some());
        if shadow.is_none() && filter.is_none() {
            if state.composite == Composite::Destination {
                return;
            }
            if state.alpha <= 0.0 && composite::bounded(state.composite) {
                return;
            }
        }
        let Some((w, h)) = self.reserve() else { return };
        if shadow.is_none() && filter.is_none() {
            if let Some(blend_mode) = batchable_blend_mode(state.composite, &paint, state.alpha) {
                let is_src_over = state.composite == Composite::SourceOver;
                let full = self.batch.as_ref().is_some_and(|b| b.ops >= MAX_BATCH);
                if full {
                    self.flush();
                }
                if !is_src_over {
                    let opaque = self.opaque && self.layers.is_empty();
                    let already_transparent_base = (self.clean && !opaque)
                        || self.batch.as_ref().is_some_and(|b| b.target_transparent);
                    if !already_transparent_base {
                        if self.clean && opaque && self.batch.as_ref().is_none_or(|b| b.ops == 0) {
                            let batch = self.batch.get_or_insert_with(|| Batch::new(batch_settings(w, h)));
                            batch.ctx.reset_transform();
                            batch.ctx.reset_paint_transform();
                            batch.ctx.set_blend_mode(peniko::BlendMode::default());
                            batch.blend_mode = peniko::BlendMode::default();
                            batch.ctx.set_paint(Color::BLACK);
                            batch.ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(w), f64::from(h)));
                            batch.ops += 1;
                            batch.target_transparent = true;
                        } else {
                            self.flush();
                            self.materialize_clean();
                            self.materialize_opaque();
                            if let Some(existing) = self.pixmap.as_ref() {
                                let batch = self.batch.get_or_insert_with(|| Batch::new(batch_settings(w, h)));
                                let seed = Image {
                                    image: ImageSource::Pixmap(existing.pixmap().clone()),
                                    sampler: ImageSampler {
                                        x_extend: Extend::Pad,
                                        y_extend: Extend::Pad,
                                        quality: ImageQuality::Low,
                                        alpha: 1.0,
                                    },
                                };
                                batch.ctx.reset_transform();
                                batch.ctx.reset_paint_transform();
                                batch.ctx.set_blend_mode(peniko::BlendMode::default());
                                batch.blend_mode = peniko::BlendMode::default();
                                batch.ctx.set_paint(PaintType::Image(seed));
                                batch.ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(w), f64::from(h)));
                                batch.ops += 1;
                                batch.target_transparent = true;
                                batch.seeded_pixmap = true;
                            }
                        }
                    }
                }
                let batch = self.batch.get_or_insert_with(|| Batch::new(batch_settings(w, h)));
                if !is_src_over {
                    batch.has_non_src_over = true;
                }
                sync_batch_clips(batch, state.clip, w, h);
                if batch.blend_mode != blend_mode {
                    batch.ctx.set_blend_mode(blend_mode);
                    batch.blend_mode = blend_mode;
                }
                emit(
                    &mut batch.ctx,
                    &mut batch.resources,
                    paint,
                    state,
                    geometry,
                    state.alpha,
                    &[],
                    (w, h),
                    clip_pattern_band,
                    draw,
                );
                batch.ops += 1;
                self.changed();
                return;
            }
        }
        self.flush();
        let int_clip = integer_clip_rect(state.clip, self.width, self.height);
        if let Some((cx0, cy0, cx1, cy1)) = int_clip {
            if cx0 >= cx1 || cy0 >= cy1 {
                return;
            }
        }
        let bounds = bounds_fn();
        let alpha = state.alpha.clamp(0.0, 1.0);
        // HTML canvas drawing model: when a filter is active, globalAlpha applies
        // to the source before the filter (and its shadow), so e.g. drop-shadow
        // uses the attenuated alpha and composites the semi-transparent source over it.
        let (emit_alpha, composite_alpha) = if filter.is_some() { (alpha, 1.0) } else { (1.0, alpha) };
        let uw = usize::from(w);
        let uh = usize::from(h);
        let op = state.composite;
        let mut dirty_bounds = if filter.is_some() { (0, 0, uw, uh) } else { device_bounds_in(bounds, uw, uh) };
        if shadow.is_none() && filter.is_none() && composite::bounded(op) {
            if let Some((cx0, cy0, cx1, cy1)) = int_clip {
                dirty_bounds = (
                    dirty_bounds.0.max(cx0),
                    dirty_bounds.1.max(cy0),
                    dirty_bounds.2.min(cx1),
                    dirty_bounds.3.min(cy1),
                );
            }
        }
        let (dx0, dy0, dx1, dy1) = dirty_bounds;
        if filter.is_none() && composite::bounded(op) && shadow.is_none() && (dx0 >= dx1 || dy0 >= dy1) {
            return;
        }
        let use_subrect = filter.is_none()
            && composite::bounded(op)
            && dx0 < dx1
            && dy0 < dy1
            && (dx1 - dx0) * (dy1 - dy0) <= (uw * uh) / 2;
        let empty_src = filter.is_none() && composite::bounded(op) && (dx0 >= dx1 || dy0 >= dy1);
        let (source_opt, src_origin, src_stride, filtered_source) = if empty_src {
            (None, (0, 0), 0, None)
        } else if use_subrect {
            let (bw, bh) = ((dx1 - dx0) as u16, (dy1 - dy0) as u16);
            let shift = Affine::translate((-(dx0 as f64), -(dy0 as f64)));
            let shifted_state = DrawState { transform: shift * state.transform, ..state.clone() };
            let mut sub_ctx = take_scratch_ctx(&mut self.scratch_sub_ctx, bw, bh);
            emit(
                &mut sub_ctx.ctx,
                &mut sub_ctx.resources,
                paint,
                &shifted_state,
                shift * geometry,
                emit_alpha,
                &[],
                (bw, bh),
                clip_pattern_band,
                draw,
            );
            let mut sub_pix = take_scratch_pixmap(&mut self.scratch_sub_pixmap, bw, bh);
            sub_ctx.ctx.flush();
            sub_ctx.ctx.render(&mut sub_pix, &mut sub_ctx.resources);
            sub_ctx.ctx.reset();
            self.scratch_sub_ctx = Some(sub_ctx);
            (Some(sub_pix), (dx0, dy0), usize::from(bw), None)
        } else {
            let mut scratch = take_scratch_ctx(&mut self.scratch_ctx, w, h);
            emit(
                &mut scratch.ctx,
                &mut scratch.resources,
                paint,
                state,
                geometry,
                emit_alpha,
                &[],
                (w, h),
                clip_pattern_band,
                draw,
            );
            let mut source = take_scratch_pixmap(&mut self.scratch_pixmap, w, h);
            scratch.ctx.flush();
            scratch.ctx.render(&mut source, &mut scratch.resources);
            scratch.ctx.reset();
            self.scratch_ctx = Some(scratch);
            // pyro: the filter applies to the draw's output before its shadow and compositing (HTML
            // canvas drawing model).
            let mut filtered_source = None;
            if let (Some(filter), Some(render)) = (filter, FILTER_RENDERER.get()) {
                if let Some(filtered) = render(&source, filter).filter(|p| p.width() == w && p.height() == h) {
                    filtered_source = Some(filtered);
                }
            }
            (Some(source), (0, 0), uw, filtered_source)
        };
        // pyro: the shadow is cast by the whole drawing, also its parts off the bitmap that its
        // offset or blur bring onto it, so (without a filter, which needs the drawing at the
        // bitmap's size) its source is rendered apart, already offset, with room for the blur.
        // Fast path: when the shape fits strictly inside the already-rendered `source_opt` with a
        // 1px margin and the shadow offset is integer, reuse `source_opt` directly without a 2nd
        // `vello_cpu` rasterization.
        let shadow_source = match shadow {
            Some(shadow) if filter.is_none() => {
                let far = 2.0 * (1e6 + 64.0 * f64::from(w.max(h)));
                let reuse = if !(shadow.offset.x.abs() <= far && shadow.offset.y.abs() <= far) {
                    Some(ShadowSource::Empty)
                } else if shadow.offset.x.fract() == 0.0 && shadow.offset.y.fract() == 0.0 {
                    match (&source_opt, bounds) {
                        (Some(src_pix), Some(r))
                            if r.x0.is_finite()
                                && r.y0.is_finite()
                                && r.x1.is_finite()
                                && r.y1.is_finite()
                                && r.x0 >= src_origin.0 as f64 + 1.0
                                && r.y0 >= src_origin.1 as f64 + 1.0
                                && r.x1 <= (src_origin.0 + usize::from(src_pix.width())) as f64 - 1.0
                                && r.y1 <= (src_origin.1 + usize::from(src_pix.height())) as f64 - 1.0 =>
                        {
                            Some(ShadowSource::ReuseSrc(
                                src_origin.0 as isize + shadow.offset.x as isize,
                                src_origin.1 as isize + shadow.offset.y as isize,
                            ))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                Some(reuse.unwrap_or_else(|| {
                    shadow_source_in(
                        &mut self.scratch_shadow,
                        &mut self.scratch_shadow_ctx,
                        paint,
                        state,
                        geometry,
                        bounds,
                        (w, h),
                        &shadow,
                        draw,
                    )
                }))
            }
            _ => None,
        };
        let mask = if int_clip.is_some() { None } else { self.clip_mask(state.clip) };
        let src_bytes: &[u8] = filtered_source
            .as_ref()
            .or(source_opt.as_ref())
            .map_or(&[], |p| p.data_as_u8_slice());
        let src_h = filtered_source
            .as_ref()
            .or(source_opt.as_ref())
            .map_or(0, |p| usize::from(p.height()));
        let Some(pixmap) = self.pixmap_mut() else {
            if let Some(source) = source_opt {
                if use_subrect {
                    self.scratch_sub_pixmap = Some(source);
                } else {
                    self.scratch_pixmap = Some(source);
                }
            }
            return;
        };
        if let Some(shadow) = shadow {
            if let Some(ShadowSource::ReuseSrc(rx0, ry0)) = shadow_source {
                if shadow.blur == 0.0
                    && int_clip.is_none()
                    && mask.is_none()
                    && op == Composite::SourceOver
                {
                    composite::apply_unblurred_shadow_source_over(
                        pixmap.data_as_u8_slice_mut(),
                        src_bytes,
                        src_stride,
                        src_h,
                        (rx0, ry0),
                        uw,
                        uh,
                        composite_alpha,
                        &shadow,
                    );
                    composite::apply_subrect_clipped(
                        pixmap.data_as_u8_slice_mut(),
                        src_bytes,
                        src_origin,
                        src_stride,
                        uw,
                        uh,
                        dirty_bounds,
                        None,
                        composite_alpha,
                        op,
                        None,
                    );
                    self.force_opaque_in(None);
                    self.changed();
                    if let Some(source) = source_opt {
                        if use_subrect {
                            self.scratch_sub_pixmap = Some(source);
                        } else {
                            self.scratch_pixmap = Some(source);
                        }
                    }
                    return;
                }
            }
            let shadow = match shadow_source {
                Some(ShadowSource::Empty) => composite::ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 },
                Some(ShadowSource::ReuseSrc(rx0, ry0)) => {
                    composite::shadow_from_padded_src(src_bytes, src_stride, src_h, (rx0, ry0), uw, uh, &shadow)
                }
                Some(ShadowSource::Subrect(ref s, sx0, sy0)) => {
                    let (sw, sh) = (usize::from(s.width()), usize::from(s.height()));
                    composite::shadow_from_padded_src(s.data_as_u8_slice(), sw, sh, (sx0, sy0), uw, uh, &shadow)
                }
                Some(ShadowSource::Padded(ref s, pad)) => {
                    let (sw, sh) = (usize::from(s.width()), usize::from(s.height()));
                    let scan = bounds.map_or((0, 0, sw, sh), |r| {
                        let shifted = Rect::new(
                            r.x0 + shadow.offset.x + pad as f64,
                            r.y0 + shadow.offset.y + pad as f64,
                            r.x1 + shadow.offset.x + pad as f64,
                            r.y1 + shadow.offset.y + pad as f64,
                        );
                        device_bounds_in(Some(shifted), sw, sh)
                    });
                    composite::shadow_cropped_in(
                        s.data_as_u8_slice(),
                        sw,
                        sh,
                        pad,
                        uw,
                        uh,
                        scan,
                        &shadow,
                    )
                }
                None => composite::shadow(src_bytes, uw, uh, &shadow),
            };
            composite::apply_with_shadow_subrect_clipped(
                pixmap.data_as_u8_slice_mut(),
                &shadow,
                src_bytes,
                src_origin,
                src_stride,
                uw,
                uh,
                dirty_bounds,
                int_clip,
                composite_alpha,
                op,
                mask.as_deref().map(Vec::as_slice),
            );
        } else {
            composite::apply_subrect_clipped(
                pixmap.data_as_u8_slice_mut(),
                src_bytes,
                src_origin,
                src_stride,
                uw,
                uh,
                dirty_bounds,
                int_clip,
                composite_alpha,
                op,
                mask.as_deref().map(Vec::as_slice),
            );
        }
        if let Some(ShadowSource::Padded(s, _) | ShadowSource::Subrect(s, _, _)) = shadow_source {
            self.scratch_shadow = Some(s);
        }
        if let Some(source) = source_opt {
            if use_subrect {
                self.scratch_sub_pixmap = Some(source);
            } else {
                self.scratch_pixmap = Some(source);
            }
        }
        let force_area = if composite::bounded(op) {
            if shadow.is_some() { int_clip } else { Some(dirty_bounds) }
        } else {
            int_clip
        };
        self.force_opaque_in(force_area);
        self.changed();
    }

    /// The clipping region's coverage per pixel, `None` without clipping.
    fn clip_mask(&mut self, clip: &[ClipPath]) -> Option<Arc<Vec<u8>>> {
        if clip.is_empty() {
            return None;
        }
        if let Some((cached_clip, cached_mask)) = &self.cached_clip {
            if cached_clip.as_slice() == clip {
                return Some(cached_mask.clone());
            }
        }
        let (w, h) = self.drawable()?;
        let mask = Arc::new(coverage_with(&mut self.scratch_ctx, &mut self.scratch_pixmap, w, h, &mut |ctx| {
            let mut pushed = 0usize;
            for c in clip {
                if let Some(r) = axis_aligned_rect(&c.path) {
                    if rect_within_guard(r, self.width, self.height) {
                        ctx.push_clip_rect(&r);
                        pushed += 1;
                        continue;
                    }
                }
                ctx.set_fill_rule(if c.evenodd { Fill::EvenOdd } else { Fill::NonZero });
                ctx.push_clip_path(&guard_path(&c.path, self.width, self.height));
                pushed += 1;
            }
            ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(w), f64::from(h)));
            for _ in 0..pushed {
                ctx.pop_clip();
            }
        }));
        self.cached_clip = Some((clip.to_vec(), mask.clone()));
        Some(mask)
    }
}

/// If `path` is a single simple axis-aligned rectangle, returns its normalized `Rect`.
#[inline]
fn axis_aligned_rect(path: &BezPath) -> Option<Rect> {
    let els = path.elements();
    let (a, b, c, d) = match els {
        [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d)]
        | [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::ClosePath] => {
            (*a, *b, *c, *d)
        }
        [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::LineTo(e)]
        | [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::LineTo(e), PathEl::ClosePath]
            if *e == *a =>
        {
            (*a, *b, *c, *d)
        }
        _ => return None,
    };
    if !(a.x.is_finite()
        && a.y.is_finite()
        && b.x.is_finite()
        && b.y.is_finite()
        && c.x.is_finite()
        && c.y.is_finite()
        && d.x.is_finite()
        && d.y.is_finite())
    {
        return None;
    }
    let horiz = a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x;
    let vert = a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y;
    if !horiz && !vert {
        return None;
    }
    let (x0, x1) = if a.x <= c.x { (a.x, c.x) } else { (c.x, a.x) };
    let (y0, y1) = if a.y <= c.y { (a.y, c.y) } else { (c.y, a.y) };
    Some(Rect::new(x0, y0, x1, y1))
}

#[inline]
fn rect_within_guard(r: Rect, width: u32, height: u32) -> bool {
    let limit = 1e6 + 64.0 * f64::from(width.max(height));
    r.x0.abs() <= limit && r.y0.abs() <= limit && r.x1.abs() <= limit && r.y1.abs() <= limit
}

#[inline]
fn integer_rect_clamped(r: Rect, width: u32, height: u32) -> Option<(usize, usize, usize, usize)> {
    if r.x0.fract() == 0.0 && r.y0.fract() == 0.0 && r.x1.fract() == 0.0 && r.y1.fract() == 0.0 {
        let wf = f64::from(width);
        let hf = f64::from(height);
        let x0 = r.x0.clamp(0.0, wf) as usize;
        let y0 = r.y0.clamp(0.0, hf) as usize;
        let x1 = r.x1.clamp(0.0, wf) as usize;
        let y1 = r.y1.clamp(0.0, hf) as usize;
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

/// If `clip` consists solely of integer axis-aligned rectangles within guard bounds (including empty
/// `clip`, which returns the full canvas), returns their intersection clamped to `(0..width, 0..height)`.
#[inline]
fn integer_clip_rect(clip: &[ClipPath], width: u32, height: u32) -> Option<(usize, usize, usize, usize)> {
    let mut x0 = 0usize;
    let mut y0 = 0usize;
    let mut x1 = width as usize;
    let mut y1 = height as usize;
    for c in clip {
        let r = axis_aligned_rect(&c.path)?;
        if !rect_within_guard(r, width, height) {
            return None;
        }
        let (rx0, ry0, rx1, ry1) = integer_rect_clamped(r, width, height)?;
        x0 = x0.max(rx0);
        y0 = y0.max(ry0);
        x1 = x1.min(rx1);
        y1 = y1.min(ry1);
    }
    if x0 >= x1 || y0 >= y1 {
        Some((0, 0, 0, 0))
    } else {
        Some((x0, y0, x1, y1))
    }
}

fn sync_batch_clips(batch: &mut Batch, clip: &[ClipPath], w: u16, h: u16) {
    let common = batch.active_clips.iter().zip(clip.iter()).take_while(|(a, b)| a == b).count();
    let to_pop = batch.active_clips.len() - common;
    for _ in 0..to_pop {
        batch.ctx.pop_clip();
    }
    batch.active_clips.truncate(common);
    if common < clip.len() {
        batch.ctx.reset_transform();
        let (uw, uh) = (u32::from(w), u32::from(h));
        for c in &clip[common..] {
            if let Some(r) = axis_aligned_rect(&c.path) {
                if rect_within_guard(r, uw, uh) {
                    batch.ctx.push_clip_rect(&r);
                    batch.active_clips.push(c.clone());
                    continue;
                }
            }
            batch.ctx.set_fill_rule(if c.evenodd { Fill::EvenOdd } else { Fill::NonZero });
            batch.ctx.push_clip_path(&guard_path(&c.path, uw, uh));
            batch.active_clips.push(c.clone());
        }
    }
}

fn device_bounds_in(bounds: Option<Rect>, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let Some(r) = bounds else { return (0, 0, w, h) };
    if !(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()) {
        return (0, 0, w, h);
    }
    let x0 = (r.x0.floor() - 2.0).clamp(0.0, w as f64) as usize;
    let y0 = (r.y0.floor() - 2.0).clamp(0.0, h as f64) as usize;
    let x1 = (r.x1.ceil() + 2.0).clamp(0.0, w as f64) as usize;
    let y1 = (r.y1.ceil() + 2.0).clamp(0.0, h as f64) as usize;
    (x0, y0, x1, y1)
}

fn take_scratch_ctx(slot: &mut Option<Box<Batch>>, w: u16, h: u16) -> Box<Batch> {
    if let Some(mut b) = slot.take() {
        if b.ctx.width() == w && b.ctx.height() == h {
            b.reset();
            return b;
        }
    }
    Batch::new(settings(w, h))
}

fn take_scratch_pixmap(slot: &mut Option<Pixmap>, w: u16, h: u16) -> Pixmap {
    if let Some(p) = slot.take() {
        if p.width() == w && p.height() == h {
            // Every caller immediately renders the full `(w, h)` scene with `TargetInit::Clear`,
            // overwriting all pixels without reading prior contents.
            return p;
        }
    }
    Pixmap::new(w, h)
}

fn force_opaque_slice(data: &mut [u8]) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = data.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= data.len()`, pointer is valid for 64-byte reads/writes.
            unsafe {
                force_opaque_neon(data.as_mut_ptr(), chunks);
            }
            offset = chunks * 64;
        }
    }
    for pixel in data[offset..].chunks_exact_mut(4) {
        pixel[3] = 255;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn force_opaque_neon(mut ptr: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        let mask = vreinterpretq_u8_u32(vdupq_n_u32(u32::from_ne_bytes([0, 0, 0, 255])));
        for _ in 0..chunks {
            let p0 = vld1q_u8(ptr);
            let p1 = vld1q_u8(ptr.add(16));
            let p2 = vld1q_u8(ptr.add(32));
            let p3 = vld1q_u8(ptr.add(48));
            vst1q_u8(ptr, vorrq_u8(p0, mask));
            vst1q_u8(ptr.add(16), vorrq_u8(p1, mask));
            vst1q_u8(ptr.add(32), vorrq_u8(p2, mask));
            vst1q_u8(ptr.add(48), vorrq_u8(p3, mask));
            ptr = ptr.add(64);
        }
    }
}

enum ShadowSource {
    Empty,
    ReuseSrc(isize, isize),
    Subrect(Pixmap, isize, isize),
    Padded(Pixmap, usize),
}

#[allow(clippy::too_many_arguments)]
fn shadow_source_in(
    scratch_shadow: &mut Option<Pixmap>,
    scratch_shadow_ctx: &mut Option<Box<Batch>>,
    paint: PaintRef<'_>,
    state: &DrawState<'_>,
    geometry: Affine,
    bounds: Option<Rect>,
    (w, h): (u16, u16),
    shadow: &Shadow,
    draw: &mut dyn FnMut(&mut RenderContext, &mut Resources),
) -> ShadowSource {
    let side = u32::from(w.max(h));
    // Room for the blur (three box passes of `composite::blur_box` each),
    // bounded so the bitmap stays a valid canvas size.
    let sigma = shadow.blur / 2.0;
    let box_reach = (composite::blur_box(sigma, usize::try_from(side).unwrap_or(usize::MAX)) * 3 / 2 + 1) as u32;
    let gauss_reach = if sigma > 0.0 && sigma <= 32.0 { (sigma * 3.0).ceil() as u32 + 1 } else { 0 };
    let reach = box_reach.max(gauss_reach);
    // Geometry within range of the canvas (see `guard`) cannot be offset onto
    // it from farther than this.
    let far = 2.0 * (1e6 + 64.0 * f64::from(side));
    if !(shadow.offset.x.abs() <= far && shadow.offset.y.abs() <= far) {
        return ShadowSource::Empty;
    }
    if let Some(r) = bounds.filter(|r| r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()) {
        let reach_i = i64::from(reach);
        let sx0 = ((r.x0 + shadow.offset.x).floor() - 2.0).max(-reach_i as f64) as i64;
        let sy0 = ((r.y0 + shadow.offset.y).floor() - 2.0).max(-reach_i as f64) as i64;
        let sx1 = ((r.x1 + shadow.offset.x).ceil() + 2.0).min(f64::from(w) + reach_i as f64) as i64;
        let sy1 = ((r.y1 + shadow.offset.y).ceil() + 2.0).min(f64::from(h) + reach_i as f64) as i64;
        if sx0 >= sx1 || sy0 >= sy1 {
            return ShadowSource::Empty;
        }
        let sw = (sx1 - sx0) as u32;
        let sh = (sy1 - sy0) as u32;
        if u64::from(sw) * u64::from(sh) <= (u64::from(w) * u64::from(h)) / 2 && valid_size(sw, sh) {
            let (sw, sh) = (sw as u16, sh as u16);
            let shift = Affine::translate(shadow.offset - Vec2::new(sx0 as f64, sy0 as f64));
            let shifted = DrawState { transform: shift * state.transform, ..state.clone() };
            let mut sub_ctx = take_scratch_ctx(scratch_shadow_ctx, sw, sh);
            emit(&mut sub_ctx.ctx, &mut sub_ctx.resources, paint, &shifted, shift * geometry, 1.0, &[], (sw, sh), true, draw);
            let mut pixmap = take_scratch_pixmap(scratch_shadow, sw, sh);
            sub_ctx.ctx.flush();
            sub_ctx.ctx.render(&mut pixmap, &mut sub_ctx.resources);
            sub_ctx.ctx.reset();
            *scratch_shadow_ctx = Some(sub_ctx);
            return ShadowSource::Subrect(pixmap, sx0 as isize, sy0 as isize);
        }
    }
    let room = (MAX_SIDE - side) / 2;
    let mut pad = reach.min(room);
    while pad > 0 && !valid_size(u32::from(w) + 2 * pad, u32::from(h) + 2 * pad) {
        pad /= 2;
    }
    let (pw, ph) = ((u32::from(w) + 2 * pad) as u16, (u32::from(h) + 2 * pad) as u16);
    let mut pixmap = take_scratch_pixmap(scratch_shadow, pw, ph);
    let shift = Affine::translate(shadow.offset + Vec2::new(f64::from(pad), f64::from(pad)));
    let shifted = DrawState { transform: shift * state.transform, ..state.clone() };
    let mut scratch = take_scratch_ctx(scratch_shadow_ctx, pw, ph);
    emit(&mut scratch.ctx, &mut scratch.resources, paint, &shifted, shift * geometry, 1.0, &[], (pw, ph), true, draw);
    scratch.ctx.flush();
    scratch.ctx.render(&mut pixmap, &mut scratch.resources);
    scratch.ctx.reset();
    *scratch_shadow_ctx = Some(scratch);
    ShadowSource::Padded(pixmap, pad as usize)
}

/// The coverage (alpha) of what `draw` fills, per pixel.
fn coverage_with(
    scratch_ctx: &mut Option<Box<Batch>>,
    scratch_pixmap: &mut Option<Pixmap>,
    w: u16,
    h: u16,
    draw: &mut dyn FnMut(&mut RenderContext),
) -> Vec<u8> {
    let mut scratch = take_scratch_ctx(scratch_ctx, w, h);
    scratch.ctx.set_paint(Color::WHITE);
    draw(&mut scratch.ctx);
    let mut pixmap = take_scratch_pixmap(scratch_pixmap, w, h);
    scratch.ctx.flush();
    scratch.ctx.render(&mut pixmap, &mut scratch.resources);
    scratch.ctx.reset();
    *scratch_ctx = Some(scratch);
    let out = extract_alpha_u8(pixmap.data_as_u8_slice());
    *scratch_pixmap = Some(pixmap);
    out
}

fn extract_alpha_u8(rgba: &[u8]) -> Vec<u8> {
    let n = rgba.len() / 4;
    let mut out = Vec::with_capacity(n);
    let mut done = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = n / 16;
        if chunks > 0 {
            // SAFETY: `chunks * 16 <= n`, `chunks * 64 <= rgba.len()`, `out` has capacity `n`.
            unsafe {
                extract_alpha_u8_neon(rgba.as_ptr(), out.as_mut_ptr(), chunks);
                out.set_len(chunks * 16);
            }
            done = chunks * 16;
        }
    }
    for p in rgba[done * 4..].chunks_exact(4) {
        out.push(p[3]);
    }
    out
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn extract_alpha_u8_neon(mut src: *const u8, mut dst: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        for _ in 0..chunks {
            let rgba = vld4q_u8(src);
            vst1q_u8(dst, rgba.3);
            src = src.add(64);
            dst = dst.add(16);
        }
    }
}

/// Where `drawImage` puts an image of `size`: clipped `src`, `dst` with it,
/// and the image-to-user transform; `None` when nothing is drawn.
fn image_placement(size: (f64, f64), src: Rect, dst: Rect) -> Option<(Rect, Rect, Affine)> {
    let bounds = Rect::new(0.0, 0.0, size.0, size.1);
    let (src, dst) = (src.abs(), dst.abs());
    if src.width() == 0.0 || src.height() == 0.0 || dst.width() == 0.0 || dst.height() == 0.0 {
        return None;
    }
    let clipped = src.intersect(bounds);
    if clipped.width() <= 0.0 || clipped.height() <= 0.0 {
        return None;
    }
    let (sx, sy) = (dst.width() / src.width(), dst.height() / src.height());
    let dst = Rect::new(
        dst.x0 + (clipped.x0 - src.x0) * sx,
        dst.y0 + (clipped.y0 - src.y0) * sy,
        dst.x0 + (clipped.x1 - src.x0) * sx,
        dst.y0 + (clipped.y1 - src.y0) * sy,
    );
    let to_dst = Affine::translate(dst.origin().to_vec2())
        * Affine::scale_non_uniform(sx, sy)
        * Affine::translate(-clipped.origin().to_vec2());
    Some((clipped, dst, to_dst))
}

/// How much `t` stretches lengths at most (a bound on its largest singular
/// value).
fn stretch(t: Affine) -> f64 {
    let [a, b, c, d, _, _] = t.as_coeffs();
    (a.abs() + c.abs()).max(b.abs() + d.abs())
}

/// The area a pen of `stroke.width` covers along a polyline `path` (lines only) whose joins have
/// an inner side the pen overreaches: a segment shorter than `radius * tan(turn / 2)` before a
/// join. kurbo's stroker offsets each side as one outline and, with a bevel or miter join, closes
/// the inner side by a chord between the two offset points, which sweeps a wedge the pen never
/// covered (WPT 2d.line.cross: a 200 px wide bevel-joined stroke filled a corner of the canvas).
/// Skia joins the inner side through the vertex. Here the stroke is the union of one rectangle per
/// segment and the outer wedge of each join (bevel triangle, miter quadrilateral within the
/// limit, a circular wedge for round), all oriented alike so that a nonzero fill unites them. `None` for a
/// path with curves, a subpath without length, or when no join overreaches (kurbo's outline is
/// exact then and stays the one used).
/// Zero-allocation, transcendental-free pre-check for [`overlapping_polyline_stroke`].
/// Returns `true` iff `path` is a valid polyline within `MAX_UNION_POINTS` where at least one join
/// overreaches `radius * tan(turn / 2) > min(len1, len2)`.
fn polyline_overreaches(path: &BezPath, radius: f64) -> bool {
    #[inline]
    fn join_overreaches(d1: Vec2, len1: f64, d2: Vec2, len2: f64, radius: f64) -> bool {
        let dot = d1.dot(d2);
        let min_len = len1.min(len2);
        let one_plus = 1.0 + dot;
        if one_plus <= 1e-12 {
            let phi = dot.clamp(-1.0, 1.0).acos();
            let reach = radius * (phi / 2.0).tan();
            !(reach <= min_len)
        } else {
            // Exact half-angle identity: tan(phi / 2) = |cross| / (1 + dot).
            !(radius * d1.cross(d2).abs() <= min_len * one_plus)
        }
    }

    let mut total_points = 0usize;
    let mut overreaches = false;

    let mut has_subpath = false;
    let mut closed = false;
    let mut count = 0usize;
    let mut first = Point::ZERO;
    let mut second = Point::ZERO;
    let mut prev_prev = Point::ZERO;
    let mut prev = Point::ZERO;
    let mut first_dir = Vec2::ZERO;
    let mut first_len = 0.0f64;
    let mut prev_dir = Vec2::ZERO;
    let mut prev_len = 0.0f64;
    let mut prev_prev_dir = Vec2::ZERO;
    let mut prev_prev_len = 0.0f64;

    let finish_subpath = |has_subpath: bool,
                          closed: bool,
                          mut count: usize,
                          first: Point,
                          prev: Point,
                          prev_prev: Point,
                          first_dir: Vec2,
                          first_len: f64,
                          prev_dir: Vec2,
                          prev_len: f64,
                          prev_prev_dir: Vec2,
                          prev_prev_len: f64,
                          total_points: &mut usize,
                          overreaches: &mut bool|
     -> bool {
        if !has_subpath {
            return true;
        }
        let (last, last_dir, last_len) = if closed && count > 1 && first == prev {
            count -= 1;
            (prev_prev, prev_prev_dir, prev_prev_len)
        } else {
            (prev, prev_dir, prev_len)
        };
        if count < 2 || (closed && count < 3) {
            return false;
        }
        *total_points += count;
        if *total_points > MAX_UNION_POINTS {
            return false;
        }
        if closed && !*overreaches {
            let v = first - last;
            let close_len = v.hypot();
            let close_dir = v / close_len;
            if join_overreaches(last_dir, last_len, close_dir, close_len, radius)
                || join_overreaches(close_dir, close_len, first_dir, first_len, radius)
            {
                *overreaches = true;
            }
        }
        true
    };

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                if !finish_subpath(
                    has_subpath,
                    closed,
                    count,
                    first,
                    prev,
                    prev_prev,
                    first_dir,
                    first_len,
                    prev_dir,
                    prev_len,
                    prev_prev_dir,
                    prev_prev_len,
                    &mut total_points,
                    &mut overreaches,
                ) {
                    return false;
                }
                has_subpath = true;
                closed = false;
                count = 1;
                first = p;
                prev = p;
                prev_prev = p;
                prev_len = 0.0;
                prev_prev_len = 0.0;
            }
            PathEl::LineTo(p) => {
                if !has_subpath {
                    return false;
                }
                if p == prev {
                    continue;
                }
                let v = p - prev;
                let len = v.hypot();
                let dir = v / len;
                if count == 1 {
                    second = p;
                    first_dir = dir;
                    first_len = len;
                } else if !overreaches && join_overreaches(prev_dir, prev_len, dir, len, radius) {
                    overreaches = true;
                }
                prev_prev = prev;
                prev_prev_dir = prev_dir;
                prev_prev_len = prev_len;
                prev = p;
                prev_dir = dir;
                prev_len = len;
                count += 1;
                if total_points + count > MAX_UNION_POINTS {
                    return false;
                }
            }
            PathEl::ClosePath => {
                if !has_subpath {
                    return false;
                }
                closed = true;
                if count > 1 && first == prev {
                    count -= 1;
                    prev = prev_prev;
                    prev_dir = prev_prev_dir;
                    prev_len = prev_prev_len;
                    // If `second` was the only other point, count == 2 which finish_subpath rejects.
                    let _ = second;
                }
            }
            _ => return false,
        }
    }
    if !finish_subpath(
        has_subpath,
        closed,
        count,
        first,
        prev,
        prev_prev,
        first_dir,
        first_len,
        prev_dir,
        prev_len,
        prev_prev_dir,
        prev_prev_len,
        &mut total_points,
        &mut overreaches,
    ) {
        return false;
    }
    overreaches
}

fn overlapping_polyline_stroke(path: &BezPath, stroke: &Stroke) -> Option<BezPath> {
    use kurbo::{Join, Cap};
    let radius = stroke.width / 2.0;
    if !(radius.is_finite() && radius > 0.0) {
        return None;
    }
    if !polyline_overreaches(path, radius) {
        return None;
    }
    // Subpaths as point lists without repeated points, and whether each was closed.
    let mut subpaths: Vec<(Vec<Point>, bool)> = Vec::new();
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => subpaths.push((vec![p], false)),
            PathEl::LineTo(p) => {
                let (points, _) = subpaths.last_mut()?;
                if points.last() != Some(&p) {
                    points.push(p);
                }
            }
            PathEl::ClosePath => {
                let (points, closed) = subpaths.last_mut()?;
                *closed = true;
                if points.len() > 1 && points.first() == points.last() {
                    points.pop();
                }
            }
            _ => return None,
        }
    }
    let direction = |a: Point, b: Point| (b - a) / (b - a).hypot();
    // A closed subpath's segments, in order, wrapping around.
    let segments = |points: &[Point], closed: bool| -> usize { if closed { points.len() } else { points.len() - 1 } };
    let mut out = BezPath::new();
    let mut add = |mut shape: BezPath| {
        if shape.area() < 0.0 {
            shape = shape.reverse_subpaths();
        }
        out.extend(shape);
    };
    let polygon = |points: &[Point]| {
        let mut bez = BezPath::new();
        bez.move_to(points[0]);
        for p in &points[1..] {
            bez.line_to(*p);
        }
        bez.close_path();
        bez
    };
    // The wedge of the pen's circle at `center` from `start` (a vector of length `radius`) through the
    // signed `sweep` (radians): only the part the rectangles do not cover, its straight sides on theirs,
    // so that no two pieces cover the same antialiased pixels of the boundary (a whole disc would lie
    // across the rectangles' edges and, summed, darken them).
    let fan = |center: Point, start: Vec2, sweep: f64| {
        let step = if radius > ARC_TOLERANCE { 2.0 * (1.0 - ARC_TOLERANCE / radius).acos() } else { std::f64::consts::PI };
        let n = ((sweep.abs() / step).ceil() as usize).clamp(1, MAX_ARC_SEGMENTS);
        let a0 = start.atan2();
        let mut bez = BezPath::new();
        bez.move_to(center);
        for k in 0..=n {
            let a = a0 + sweep * k as f64 / n as f64;
            bez.line_to(center + Vec2::new(a.cos(), a.sin()) * radius);
        }
        bez.close_path();
        bez
    };
    let normal = |d: Vec2| Vec2::new(-d.y, d.x) * radius;
    for (points, closed) in &subpaths {
        let n = points.len();
        let count = segments(points, *closed);
        for i in 0..count {
            let (a, b) = (points[i], points[(i + 1) % n]);
            let d = direction(a, b);
            let nm = normal(d);
            // Open ends take their cap: a square one extends the rectangle, a round one is a disc.
            let (mut from, mut to) = (a, b);
            if !*closed {
                if i == 0 {
                    match stroke.start_cap {
                        Cap::Square => from = a - d * radius,
                        Cap::Round => add(fan(a, nm, std::f64::consts::PI)),
                        Cap::Butt => {}
                    }
                }
                if i + 1 == count {
                    match stroke.end_cap {
                        Cap::Square => to = b + d * radius,
                        Cap::Round => add(fan(b, nm, -std::f64::consts::PI)),
                        Cap::Butt => {}
                    }
                }
            }
            add(polygon(&[from + nm, to + nm, to - nm, from - nm]));
            let next = if *closed || i + 1 < count { Some(points[(i + 2) % n]) } else { None };
            let Some(c) = next else { continue };
            let d2 = direction(b, c);
            let (cross, dot) = (d.cross(d2), d.dot(d2));
            if cross.abs() < 1e-12 && dot > 0.0 {
                continue;
            }
            match stroke.join {
                Join::Round => {
                    // The outer side's wedge from one segment's normal to the next's: the pen turns by
                    // the angle between the directions (a U-turn takes the half circle ahead).
                    let sweep = cross.abs().atan2(dot);
                    if cross > 0.0 {
                        add(fan(b, -normal(d), sweep));
                    } else {
                        add(fan(b, normal(d), -sweep));
                    }
                }
                Join::Bevel | Join::Miter => {
                    // The outer side is the right of a left turn, the left of a right turn.
                    let side = if cross > 0.0 { -1.0 } else { 1.0 };
                    let (na, nb) = (normal(d) * side, normal(d2) * side);
                    let miter_ok = stroke.join == Join::Miter && (1.0 + dot) / 2.0 >= 1.0 / (stroke.miter_limit * stroke.miter_limit);
                    if miter_ok && dot > -1.0 {
                        let tip = b + (na + nb) / (1.0 + dot);
                        add(polygon(&[b, b + na, tip, b + nb]));
                    } else {
                        add(polygon(&[b, b + na, b + nb]));
                    }
                }
            }
        }
    }
    Some(out)
}

/// Chord error (px) of the arcs the polyline stroke adds (round joins and caps), and the most segments
/// one arc takes.
const ARC_TOLERANCE: f64 = 0.02;
const MAX_ARC_SEGMENTS: usize = 256;
/// Points of a polyline past which [`overlapping_polyline_stroke`] leaves the stroke to kurbo.
const MAX_UNION_POINTS: usize = 50_000;

/// `path` with its curves flattened to a hundredth of a pixel. vello_cpu flattens at a quarter of
/// a pixel, which cuts a corner of a curved edge by up to that much: a pixel that lies fully inside
/// a large ellipse came out a twentieth uncovered at the edge (WPT 2d.path.arc.scale.1, exact
/// pixels). A path far larger than the canvas keeps its curves (the segment count grows with the
/// square root of the size).
fn fine_flatten<'a>(path: std::borrow::Cow<'a, BezPath>, width: u32, height: u32) -> std::borrow::Cow<'a, BezPath> {
    let bounds = path.bounding_box();
    let limit = 16.0 * f64::from(width.max(height)).max(256.0);
    if !(bounds.width() <= limit && bounds.height() <= limit) {
        return path;
    }
    let mut els = Vec::with_capacity(path.elements().len().saturating_mul(8));
    kurbo::flatten(path.elements().iter().copied(), 0.05, |el| els.push(el));
    std::borrow::Cow::Owned(BezPath::from_vec(els))
}

/// Dash periods along one stroke past which dashes are dropped.
const MAX_DASHES: f64 = 100_000.0;

/// The length of `path`'s control polygon: at least its length, in O(n).
fn control_length(path: &BezPath) -> f64 {
    let mut last = Point::ZERO;
    let mut start = Point::ZERO;
    let mut length = 0.0;
    let mut to = |p: Point, last: &mut Point| {
        length += last.distance(p);
        *last = p;
    };
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                last = p;
                start = p;
            }
            PathEl::LineTo(p) => to(p, &mut last),
            PathEl::QuadTo(a, b) => {
                to(a, &mut last);
                to(b, &mut last);
            }
            PathEl::CurveTo(a, b, c) => {
                to(a, &mut last);
                to(b, &mut last);
                to(c, &mut last);
            }
            PathEl::ClosePath => to(start, &mut last),
        }
    }
    length
}

fn invertible(t: Affine) -> bool {
    let det = t.determinant();
    det != 0.0 && det.is_finite() && t.as_coeffs().iter().all(|v| v.is_finite())
}

fn batchable_blend_mode(op: Composite, paint: &PaintRef<'_>, alpha: f32) -> Option<peniko::BlendMode> {
    use peniko::{BlendMode, Compose, Mix};
    if op != Composite::SourceOver && matches!(paint, PaintRef::Pattern { .. }) && (alpha - 1.0).abs() > 1e-6 {
        return None;
    }
    let mode = match op {
        Composite::SourceOver => BlendMode::new(Mix::Normal, Compose::SrcOver),
        Composite::DestinationOver => BlendMode::new(Mix::Normal, Compose::DestOver),
        Composite::DestinationOut => BlendMode::new(Mix::Normal, Compose::DestOut),
        Composite::SourceAtop => BlendMode::new(Mix::Normal, Compose::SrcAtop),
        Composite::Lighter | Composite::PlusLighter => BlendMode::new(Mix::Normal, Compose::Plus),
        Composite::Clear => {
            if alpha > 0.0 && matches!(paint, PaintRef::Color(c) if c.components[3] > 0.0) {
                BlendMode::new(Mix::Normal, Compose::Clear)
            } else {
                return None;
            }
        }
        Composite::Multiply => BlendMode::new(Mix::Multiply, Compose::SrcOver),
        Composite::Screen => BlendMode::new(Mix::Screen, Compose::SrcOver),
        Composite::Overlay => BlendMode::new(Mix::Overlay, Compose::SrcOver),
        Composite::Darken => BlendMode::new(Mix::Darken, Compose::SrcOver),
        Composite::Lighten => BlendMode::new(Mix::Lighten, Compose::SrcOver),
        Composite::ColorDodge => BlendMode::new(Mix::ColorDodge, Compose::SrcOver),
        Composite::ColorBurn => BlendMode::new(Mix::ColorBurn, Compose::SrcOver),
        Composite::HardLight => BlendMode::new(Mix::HardLight, Compose::SrcOver),
        Composite::SoftLight => BlendMode::new(Mix::SoftLight, Compose::SrcOver),
        Composite::Difference => BlendMode::new(Mix::Difference, Compose::SrcOver),
        Composite::Exclusion => BlendMode::new(Mix::Exclusion, Compose::SrcOver),
        Composite::Hue => BlendMode::new(Mix::Hue, Compose::SrcOver),
        Composite::Saturation => BlendMode::new(Mix::Saturation, Compose::SrcOver),
        Composite::Color => BlendMode::new(Mix::Color, Compose::SrcOver),
        Composite::Luminosity => BlendMode::new(Mix::Luminosity, Compose::SrcOver),
        _ => return None,
    };
    Some(mode)
}

/// Sets the paint for one draw and issues it, inside the clipping region.
#[allow(clippy::too_many_arguments)]
fn emit(
    ctx: &mut RenderContext,
    resources: &mut Resources,
    paint: PaintRef<'_>,
    state: &DrawState<'_>,
    geometry: Affine,
    alpha: f32,
    clip: &[ClipPath],
    (w, h): (u16, u16),
    clip_pattern_band: bool,
    draw: &mut dyn FnMut(&mut RenderContext, &mut Resources),
) {
    if !invertible(geometry) {
        return;
    }
    let t = state.transform;
    let mut clips = 0;
    ctx.reset_transform();
    ctx.reset_paint_transform();
    for c in clip {
        if let Some(r) = axis_aligned_rect(&c.path) {
            if rect_within_guard(r, u32::from(w), u32::from(h)) {
                ctx.push_clip_rect(&r);
                clips += 1;
                continue;
            }
        }
        ctx.set_fill_rule(if c.evenodd { Fill::EvenOdd } else { Fill::NonZero });
        ctx.push_clip_path(&guard_path(&c.path, u32::from(w), u32::from(h)));
        clips += 1;
    }
    let drawn = match paint {
        PaintRef::Color(color) => {
            ctx.set_paint(color.multiply_alpha(alpha));
            true
        }
        PaintRef::Gradient(g) => match gradient_paint(g, alpha) {
            Some(gradient) if invertible(t) => {
                let paint_transform = if geometry == Affine::IDENTITY { t } else { geometry.inverse() * t };
                ctx.set_paint(PaintType::Gradient(gradient));
                ctx.set_paint_transform(paint_transform);
                true
            }
            _ => false,
        },
        PaintRef::Pattern { image, repeat_x, repeat_y, transform } => {
            let to_device = t * transform;
            if invertible(to_device) {
                let quality = if state.smoothing { ImageQuality::Medium } else { ImageQuality::Low };
                let extend = |repeat| if repeat { Extend::Repeat } else { Extend::Pad };
                let img = Image {
                    image: ImageSource::Pixmap(image.pixmap().clone()),
                    sampler: ImageSampler {
                        x_extend: extend(repeat_x),
                        y_extend: extend(repeat_y),
                        quality,
                        alpha,
                    },
                };
                // A pattern that does not repeat on an axis is transparent
                // past its image there: clip to the image's band.
                if clip_pattern_band && (!repeat_x || !repeat_y) {
                    let inverse = to_device.inverse();
                    let canvas = inverse.transform_rect_bbox(Rect::new(0.0, 0.0, f64::from(w), f64::from(h)));
                    let (iw, ih) = (f64::from(image.width()), f64::from(image.height()));
                    let band = Rect::new(
                        if repeat_x { canvas.x0.min(0.0) } else { 0.0 },
                        if repeat_y { canvas.y0.min(0.0) } else { 0.0 },
                        if repeat_x { canvas.x1.max(iw) } else { iw },
                        if repeat_y { canvas.y1.max(ih) } else { ih },
                    );
                    let [_, b, c, _, _, _] = to_device.as_coeffs();
                    if b == 0.0 && c == 0.0 {
                        ctx.push_clip_rect(&to_device.transform_rect_bbox(band));
                    } else {
                        ctx.set_fill_rule(Fill::NonZero);
                        ctx.push_clip_path(&(to_device * band.to_path(0.1)));
                    }
                    clips += 1;
                }
                let paint_transform = if geometry == Affine::IDENTITY {
                    to_device
                } else {
                    geometry.inverse() * to_device
                };
                ctx.set_paint(PaintType::Image(img));
                ctx.set_paint_transform(paint_transform);
                true
            } else {
                false
            }
        }
    };
    if drawn {
        ctx.set_transform(geometry);
        draw(ctx, resources);
    }
    ctx.reset_transform();
    for _ in 0..clips {
        ctx.pop_clip();
    }
}

/// Sample one non-sRGB gradient segment `[o0, o0 + span]` into sRGB stops with bounded
/// adaptive subdivision so degenerate or NaN-error hue transitions always terminate.
fn sample_gradient_segment(
    c0: Color,
    c1: Color,
    cs: peniko::color::ColorSpaceTag,
    hue_direction: peniko::color::HueDirection,
    o0: f32,
    span: f32,
) -> Vec<(f32, Color)> {
    use peniko::color::{AlphaColor, DynamicColor};
    let clamp_srgb = |c: AlphaColor<Srgb>| -> AlphaColor<Srgb> {
        let fix = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        let [r, g, b, a] = c.components;
        AlphaColor::new([fix(r), fix(g), fix(b), fix(a)])
    };
    let interp = DynamicColor::from(c0).interpolate_unpremultiplied(c1.into(), cs, hue_direction);
    let start = clamp_srgb(interp.eval(0.0).to_alpha_color::<Srgb>());
    let end = clamp_srgb(interp.eval(1.0).to_alpha_color::<Srgb>());
    let mut out = vec![(o0, start)];
    fn subdivide(
        interp: &peniko::color::UnpremultipliedInterpolator,
        clamp_srgb: &impl Fn(AlphaColor<Srgb>) -> AlphaColor<Srgb>,
        t0: f32,
        c0: AlphaColor<Srgb>,
        t1: f32,
        c1: AlphaColor<Srgb>,
        depth: u8,
        o0: f32,
        span: f32,
        out: &mut Vec<(f32, Color)>,
    ) {
        if depth < 10 {
            let tm = 0.5 * (t0 + t1);
            let cm = clamp_srgb(interp.eval(tm).to_alpha_color::<Srgb>());
            let approx = c0.lerp_rect(c1, 0.5);
            let err = cm
                .components
                .iter()
                .zip(approx.components.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            if err > 0.0005 || (!err.is_finite() && depth < 6) {
                subdivide(interp, clamp_srgb, t0, c0, tm, cm, depth + 1, o0, span, out);
                subdivide(interp, clamp_srgb, tm, cm, t1, c1, depth + 1, o0, span, out);
                return;
            }
        }
        out.push((o0 + span * t1, c1));
    }
    subdivide(&interp, &clamp_srgb, 0.0, start, 1.0, end, 0, o0, span, &mut out);
    out
}

/// The vello gradient of a canvas gradient with `alpha` applied, `None`
/// when it paints nothing (no stops, or a degenerate geometry).
fn gradient_paint(g: &Gradient, alpha: f32) -> Option<peniko::Gradient> {
    if g.stops.is_empty() {
        return None;
    }
    let alpha_bits = alpha.to_bits();
    thread_local! {
        static GRAD_CACHE: std::cell::RefCell<Vec<(Gradient, u32, peniko::Gradient)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    if let Some(cached) = GRAD_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let idx = cache
            .iter()
            .rposition(|(cg, ca, _)| *ca == alpha_bits && cg.stops.len() == g.stops.len() && cg == g)?;
        let last = cache.len() - 1;
        if idx != last {
            cache.swap(idx, last);
        }
        Some(cache[last].2.clone())
    }) {
        return Some(cached);
    }
    let mut stops: Vec<(f32, Color)> = g.stops.iter().map(|(o, c)| (*o, c.multiply_alpha(alpha))).collect();
    // Stable: stops at one offset keep their order (a hard transition).
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let gradient = match g.kind {
        GradientKind::Linear { start, end } => {
            if start == end {
                return None;
            }
            peniko::Gradient::new_linear(start, end)
        }
        GradientKind::Radial { start, start_radius, end, end_radius } => {
            if start == end && start_radius == end_radius {
                return None;
            }
            peniko::Gradient::new_two_point_radial(start, start_radius as f32, end, end_radius as f32)
        }
        GradientKind::Conic { center, angle } => {
            let a = angle as f32;
            // pyro: vello measures the angle in [0, 2π) and pads outside [start, start + 2π],
            // so any start other than 0 left part of the turn at an end stop (WPT
            // 2d.gradient.conic.positive.rotation); a conic gradient is one full turn from any
            // start, which repeating gives.
            peniko::Gradient::new_sweep(center, a, a + std::f32::consts::TAU).with_extend(Extend::Repeat)
        }
    };
    if let Some(cs) = g.interpolation_cs.filter(|&cs| cs != peniko::color::ColorSpaceTag::Srgb) {
        // Sample non-sRGB gradients finely into sRGB stops and add a sample 1/4096 before
        // each segment's end so vello_common sizes its u8_lut to 4096 entries (matching blitz-paint).
        let mut sampled: Vec<(f32, Color)> = Vec::new();
        for pair in stops.windows(2) {
            let (o0, c0) = pair[0];
            let (o1, c1) = pair[1];
            let span = o1 - o0;
            if span <= 0.0 {
                continue;
            }
            let mut seg = sample_gradient_segment(c0, c1, cs, g.hue_direction, o0, span);
            let fine = 1.0_f32 / 4096.0;
            if span > 2.0 * fine && seg.len() >= 2 {
                let interp = peniko::color::DynamicColor::from(c0)
                    .interpolate_unpremultiplied(c1.into(), cs, g.hue_direction);
                let start_t = fine / span;
                if seg[1].0 > o0 + span * start_t {
                    let c_start = interp.eval(start_t).to_alpha_color::<Srgb>();
                    seg.insert(1, (o0 + span * start_t, c_start));
                }
                let end_t = 1.0 - fine / span;
                if seg[seg.len() - 2].0 < o0 + span * end_t {
                    let c_end = interp.eval(end_t).to_alpha_color::<Srgb>();
                    let last = seg.pop().unwrap();
                    seg.push((o0 + span * end_t, c_end));
                    seg.push(last);
                }
            }
            for (offset, c) in seg {
                if sampled.last().is_some_and(|(prev, _)| (offset - *prev).abs() < 1e-6) {
                    continue;
                }
                sampled.push((offset, c));
            }
        }
        if !sampled.is_empty() {
            stops = sampled;
        }
    }
    let mut gradient = gradient.with_stops(&stops[..]);
    gradient.interpolation_alpha_space = peniko::InterpolationAlphaSpace::Unpremultiplied;
    GRAD_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.len() >= 8 {
            cache.remove(0);
        }
        cache.push((g.clone(), alpha_bits, gradient.clone()));
    });
    Some(gradient)
}

/// Straight to premultiplied, rounding as browsers do.
pub fn premultiply(data: &mut [u8]) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = data.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= data.len()`, pointer is valid for 64-byte reads/writes.
            unsafe {
                premultiply_neon(data.as_mut_ptr(), chunks);
            }
            offset = chunks * 64;
        }
    }
    for p in data[offset..].chunks_exact_mut(4) {
        let a = u32::from(p[3]);
        if a == 255 {
            continue;
        }
        if a == 0 {
            p[..3].fill(0);
            continue;
        }
        for c in &mut p[..3] {
            let t = u32::from(*c) * a + 128;
            *c = ((t + (t >> 8)) >> 8) as u8;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn premultiply_neon(mut ptr: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn mul_chan(c: uint8x16_t, a: uint8x16_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(c), vget_low_u8(a)), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(c), vget_high_u8(a)), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vcombine_u8(r_lo, r_hi)
    }
    unsafe {
        let c128 = vdupq_n_u16(128);
        for _ in 0..chunks {
            let mut px = vld4q_u8(ptr);
            if vminvq_u8(px.3) != 255 {
                px.0 = mul_chan(px.0, px.3, c128);
                px.1 = mul_chan(px.1, px.3, c128);
                px.2 = mul_chan(px.2, px.3, c128);
                vst4q_u8(ptr, px);
            }
            ptr = ptr.add(64);
        }
    }
}

/// Fused copy + premultiply (optionally forcing alpha=255 for opaque surfaces) in one pass.
fn premultiply_copy(src: &[u8], dst: &mut [u8], force_opaque: bool) {
    debug_assert_eq!(src.len(), dst.len());
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = src.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= src.len() == dst.len()`, pointers valid for 64-byte reads/writes.
            unsafe {
                premultiply_copy_neon(src.as_ptr(), dst.as_mut_ptr(), chunks, force_opaque);
            }
            offset = chunks * 64;
        }
    }
    for (s, d) in src[offset..].chunks_exact(4).zip(dst[offset..].chunks_exact_mut(4)) {
        let a = u32::from(s[3]);
        if a == 255 {
            d.copy_from_slice(s);
        } else if a == 0 {
            d[0] = 0;
            d[1] = 0;
            d[2] = 0;
            d[3] = if force_opaque { 255 } else { 0 };
        } else {
            for k in 0..3 {
                let t = u32::from(s[k]) * a + 128;
                d[k] = ((t + (t >> 8)) >> 8) as u8;
            }
            d[3] = if force_opaque { 255 } else { s[3] };
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn premultiply_copy_neon(mut src: *const u8, mut dst: *mut u8, chunks: usize, force_opaque: bool) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn mul_chan(c: uint8x16_t, a: uint8x16_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(c), vget_low_u8(a)), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(c), vget_high_u8(a)), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vcombine_u8(r_lo, r_hi)
    }
    unsafe {
        let c128 = vdupq_n_u16(128);
        let v255 = vdupq_n_u8(255);
        for _ in 0..chunks {
            let mut px = vld4q_u8(src);
            if vminvq_u8(px.3) != 255 {
                px.0 = mul_chan(px.0, px.3, c128);
                px.1 = mul_chan(px.1, px.3, c128);
                px.2 = mul_chan(px.2, px.3, c128);
                if force_opaque {
                    px.3 = v255;
                }
            }
            vst4q_u8(dst, px);
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

fn unpremultiply_to_vec(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    // SAFETY: `unpremultiply_copy` initializes all `src.len()` bytes before `set_len`.
    unsafe {
        let dst = std::slice::from_raw_parts_mut(out.as_mut_ptr(), src.len());
        unpremultiply_copy(src, dst);
        out.set_len(src.len());
    }
    out
}

/// Fused copy + unpremultiply in one pass.
fn unpremultiply_copy(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = src.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= src.len() == dst.len()`, pointers valid for 64-byte reads/writes.
            unsafe {
                unpremultiply_copy_neon(src.as_ptr(), dst.as_mut_ptr(), chunks);
            }
            offset = chunks * 64;
        }
    }
    if offset < src.len() {
        dst[offset..].copy_from_slice(&src[offset..]);
        unpremultiply(&mut dst[offset..]);
    }
}

/// Premultiplied to straight, rounding as browsers do.
pub fn unpremultiply(data: &mut [u8]) {
    static RECIP: std::sync::LazyLock<[u64; 256]> = std::sync::LazyLock::new(|| {
        let mut t = [0u64; 256];
        let mut a = 1usize;
        while a < 256 {
            t[a] = (1u64 << 32) / (a as u64) + 1;
            a += 1;
        }
        t
    });
    let recip_table = &*RECIP;
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = data.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= data.len()`, pointer is valid for 64-byte reads/writes.
            unsafe {
                unpremultiply_neon(data.as_mut_ptr(), chunks);
            }
            offset = chunks * 64;
        }
    }
    unpremultiply_scalar(&mut data[offset..], recip_table);
}

#[inline]
fn unpremultiply_scalar(data: &mut [u8], recip_table: &[u64; 256]) {
    for p in data.chunks_exact_mut(4) {
        let a = u32::from(p[3]);
        match a {
            255 => {}
            0 => p[..3].fill(0),
            1 => {
                p[0] = if p[0] == 0 { 0 } else { 255 };
                p[1] = if p[1] == 0 { 0 } else { 255 };
                p[2] = if p[2] == 0 { 0 } else { 255 };
            }
            _ => {
                let recip = recip_table[a as usize];
                let half_a = a >> 1;
                for c in &mut p[..3] {
                    let n = u64::from(u32::from(*c) * 255 + half_a);
                    *c = ((n * recip) >> 32).min(255) as u8;
                }
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
const UNPREMUL_RECIP30: [i32; 256] = {
    let mut t = [0i32; 256];
    let mut a = 1usize;
    while a < 256 {
        t[a] = ((1u64 << 30) / (a as u64) + 1) as i32;
        a += 1;
    }
    t
};

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn unpremul_chan_neon(
    c: std::arch::aarch64::uint8x16_t,
    half_a: std::arch::aarch64::uint8x16_t,
    v255: std::arch::aarch64::uint8x16_t,
    r0: std::arch::aarch64::int32x4_t,
    r1: std::arch::aarch64::int32x4_t,
    r2: std::arch::aarch64::int32x4_t,
    r3: std::arch::aarch64::int32x4_t,
) -> std::arch::aarch64::uint8x16_t {
    use std::arch::aarch64::*;
    let lo16 = vaddw_u8(vmull_u8(vget_low_u8(c), vget_low_u8(v255)), vget_low_u8(half_a));
    let hi16 = vaddw_u8(vmull_high_u8(c, v255), vget_high_u8(half_a));
    let n0 = vreinterpretq_s32_u32(vshll_n_u16::<1>(vget_low_u16(lo16)));
    let n1 = vreinterpretq_s32_u32(vshll_high_n_u16::<1>(lo16));
    let n2 = vreinterpretq_s32_u32(vshll_n_u16::<1>(vget_low_u16(hi16)));
    let n3 = vreinterpretq_s32_u32(vshll_high_n_u16::<1>(hi16));
    let q0 = vqdmulhq_s32(n0, r0);
    let q1 = vqdmulhq_s32(n1, r1);
    let q2 = vqdmulhq_s32(n2, r2);
    let q3 = vqdmulhq_s32(n3, r3);
    let out_lo = vcombine_u16(vqmovun_s32(q0), vqmovun_s32(q1));
    let out_hi = vcombine_u16(vqmovun_s32(q2), vqmovun_s32(q3));
    vcombine_u8(vqmovn_u16(out_lo), vqmovn_u16(out_hi))
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn load_recip30_4(src: *const u8) -> (
    std::arch::aarch64::int32x4_t,
    std::arch::aarch64::int32x4_t,
    std::arch::aarch64::int32x4_t,
    std::arch::aarch64::int32x4_t,
) {
    use std::arch::aarch64::*;
    unsafe {
        let t = UNPREMUL_RECIP30.as_ptr();
        let a0 = [
            *t.add(*src.add(3) as usize),
            *t.add(*src.add(7) as usize),
            *t.add(*src.add(11) as usize),
            *t.add(*src.add(15) as usize),
        ];
        let a1 = [
            *t.add(*src.add(19) as usize),
            *t.add(*src.add(23) as usize),
            *t.add(*src.add(27) as usize),
            *t.add(*src.add(31) as usize),
        ];
        let a2 = [
            *t.add(*src.add(35) as usize),
            *t.add(*src.add(39) as usize),
            *t.add(*src.add(43) as usize),
            *t.add(*src.add(47) as usize),
        ];
        let a3 = [
            *t.add(*src.add(51) as usize),
            *t.add(*src.add(55) as usize),
            *t.add(*src.add(59) as usize),
            *t.add(*src.add(63) as usize),
        ];
        (vld1q_s32(a0.as_ptr()), vld1q_s32(a1.as_ptr()), vld1q_s32(a2.as_ptr()), vld1q_s32(a3.as_ptr()))
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn unpremultiply_neon(mut ptr: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        let zero = vdupq_n_u8(0);
        let v255 = vdupq_n_u8(255);
        for _ in 0..chunks {
            let mut px = vld4q_u8(ptr);
            if vminvq_u8(px.3) != 255 {
                if vmaxvq_u8(px.3) == 0 {
                    px.0 = zero;
                    px.1 = zero;
                    px.2 = zero;
                    vst4q_u8(ptr, px);
                } else {
                    let half_a = vshrq_n_u8::<1>(px.3);
                    let (r0, r1, r2, r3) = load_recip30_4(ptr);
                    px.0 = unpremul_chan_neon(px.0, half_a, v255, r0, r1, r2, r3);
                    px.1 = unpremul_chan_neon(px.1, half_a, v255, r0, r1, r2, r3);
                    px.2 = unpremul_chan_neon(px.2, half_a, v255, r0, r1, r2, r3);
                    vst4q_u8(ptr, px);
                }
            }
            ptr = ptr.add(64);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn unpremultiply_copy_neon(mut src: *const u8, mut dst: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        let zero = vdupq_n_u8(0);
        let v255 = vdupq_n_u8(255);
        for _ in 0..chunks {
            let mut px = vld4q_u8(src);
            if vminvq_u8(px.3) != 255 {
                if vmaxvq_u8(px.3) == 0 {
                    px.0 = zero;
                    px.1 = zero;
                    px.2 = zero;
                } else {
                    let half_a = vshrq_n_u8::<1>(px.3);
                    let (r0, r1, r2, r3) = load_recip30_4(src);
                    px.0 = unpremul_chan_neon(px.0, half_a, v255, r0, r1, r2, r3);
                    px.1 = unpremul_chan_neon(px.1, half_a, v255, r0, r1, r2, r3);
                    px.2 = unpremul_chan_neon(px.2, half_a, v255, r0, r1, r2, r3);
                }
            }
            vst4q_u8(dst, px);
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

/// A pixmap from premultiplied RGBA rows (a rasterized SVG image).
pub fn pixmap_from_premultiplied(data: Vec<u8>, width: u32, height: u32) -> Option<Pixmap> {
    if !valid_size(width, height) || data.len() != width as usize * height as usize * 4 {
        return None;
    }
    Some(Pixmap::from_parts(
        data,
        width as u16,
        height as u16,
        vello_cpu::PixelMetadata::new(peniko::ImageAlphaType::AlphaPremultiplied, true),
    ))
}

/// A pixmap from straight RGBA rows (`ImageData`, decoded images).
pub fn pixmap_from_straight(mut data: Vec<u8>, width: u32, height: u32) -> Option<Pixmap> {
    if !valid_size(width, height) || data.len() != width as usize * height as usize * 4 {
        return None;
    }
    premultiply(&mut data);
    Some(Pixmap::from_parts(
        data,
        width as u16,
        height as u16,
        vello_cpu::PixelMetadata::new(peniko::ImageAlphaType::AlphaPremultiplied, true),
    ))
}

fn replay_layer_ops(w: u32, h: u32, ops: &[LayerOp], offset: Vec2) -> Option<Bitmap> {
    if !valid_size(w, h) {
        return None;
    }
    let mut s = Surface::new(w, h);
    let tr = Affine::translate(offset);
    let mut clip_buf = Vec::new();
    for op in ops {
        match op {
            LayerOp::Fill { path, evenodd, paint, state } => {
                let mut p = path.clone();
                p.apply_affine(tr);
                let ds = state.shifted(offset, &mut clip_buf);
                s.fill(&p, *evenodd, paint, &ds);
            }
            LayerOp::FillRect { rect, paint, state } => {
                let r = Rect::new(
                    rect.x0 + offset.x,
                    rect.y0 + offset.y,
                    rect.x1 + offset.x,
                    rect.y1 + offset.y,
                );
                let ds = state.shifted(offset, &mut clip_buf);
                s.fill_rect(r, paint, &ds);
            }
            LayerOp::Stroke { path, stroke, paint, state } => {
                let mut p = path.clone();
                p.apply_affine(tr);
                let ds = state.shifted(offset, &mut clip_buf);
                s.stroke(&p, stroke, paint, &ds);
            }
            LayerOp::DrawImage { image, src, dst, state } => {
                let ds = state.shifted(offset, &mut clip_buf);
                s.draw_image(image, *src, *dst, &ds);
            }
            LayerOp::DrawTransparent { width, height, src, dst, state } => {
                let ds = state.shifted(offset, &mut clip_buf);
                s.draw_transparent_image(*width, *height, *src, *dst, &ds);
            }
            LayerOp::ClearRect { rect, transform, clip } => {
                clip_buf.clear();
                clip_buf.extend(clip.iter().map(|c| {
                    let mut p = c.path.clone();
                    p.apply_affine(tr);
                    ClipPath { path: p, evenodd: c.evenodd }
                }));
                s.clear_rect(*rect, tr * *transform, clip_buf.as_slice());
            }
        }
    }
    s.snapshot()
}

fn crop_pixmap(src: &Pixmap, x0: u32, y0: u32, w: u16, h: u16) -> Option<Pixmap> {
    let sw = usize::from(src.width());
    let (uw, uh) = (usize::from(w), usize::from(h));
    let mut out = vec![0u8; uw * uh * 4];
    let data = src.data_as_u8_slice();
    for row in 0..uh {
        let src_off = ((y0 as usize + row) * sw + x0 as usize) * 4;
        let dst_off = row * uw * 4;
        out[dst_off..dst_off + uw * 4].copy_from_slice(&data[src_off..src_off + uw * 4]);
    }
    pixmap_from_premultiplied(out, u32::from(w), u32::from(h))
}

enum LayerFilterReach {
    Blur { rx: f64, ry: f64 },
    DropShadow { dx: f64, dy: f64, rx: f64, ry: f64, color: String, opacity: String },
}

fn parse_drop_shadow_color(color: &str, opacity: &str) -> Option<Color> {
    let op = opacity.trim().parse::<f32>().ok().filter(|v| v.is_finite())?.clamp(0.0, 1.0);
    let s = color.trim();
    let parsed = if s.eq_ignore_ascii_case("black") {
        Color::from_rgba8(0, 0, 0, 255)
    } else if s.eq_ignore_ascii_case("transparent") {
        Color::from_rgba8(0, 0, 0, 0)
    } else if let Some(hex) = s.strip_prefix('#') {
        let hex = hex.as_bytes();
        let hex_u8 = |hi: u8, lo: u8| -> Option<u8> {
            let d = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            Some((d(hi)? << 4) | d(lo)?)
        };
        match hex.len() {
            6 => Color::from_rgba8(hex_u8(hex[0], hex[1])?, hex_u8(hex[2], hex[3])?, hex_u8(hex[4], hex[5])?, 255),
            8 => Color::from_rgba8(hex_u8(hex[0], hex[1])?, hex_u8(hex[2], hex[3])?, hex_u8(hex[4], hex[5])?, hex_u8(hex[6], hex[7])?),
            _ => return None,
        }
    } else if let Some(inner) = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if !matches!(parts.len(), 3 | 4) {
            return None;
        }
        let chan = |p: &str| -> Option<f32> {
            if let Some(pct) = p.strip_suffix('%') {
                Some(pct.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0)
            } else {
                Some(p.parse::<f32>().ok()?.clamp(0.0, 255.0) / 255.0)
            }
        };
        let a = match parts.get(3) {
            Some(p) => {
                if let Some(pct) = p.strip_suffix('%') {
                    pct.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0
                } else {
                    p.parse::<f32>().ok()?.clamp(0.0, 1.0)
                }
            }
            None => 1.0,
        };
        Color::new([chan(parts[0])?, chan(parts[1])?, chan(parts[2])?, a])
    } else {
        return None;
    };
    Some(parsed.multiply_alpha(op))
}

fn attr_value<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let start = s.find(&key)? + key.len();
    let end = s[start..].find('"')?;
    Some(&s[start..start + end])
}

fn parse_px_val(s: &str) -> Option<f64> {
    let t = s.trim();
    let num = t.strip_suffix("px").unwrap_or(t).trim();
    num.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_layer_filter_reach(filter: &CanvasFilter) -> Option<LayerFilterReach> {
    let trimmed = filter.value.trim();
    if filter.defs.is_empty() {
        if let Some(inner) = trimmed.strip_prefix("blur(").and_then(|s| s.strip_suffix(')')) {
            let r = parse_px_val(inner)?.max(0.0);
            return Some(LayerFilterReach::Blur { rx: r, ry: r });
        }
        if let Some(inner) = trimmed.strip_prefix("drop-shadow(").and_then(|s| s.strip_suffix(')')) {
            // Split top-level whitespace (ignoring spaces inside rgb(...) etc.).
            let mut parts = Vec::new();
            let mut depth = 0usize;
            let mut start = None;
            for (i, ch) in inner.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    c if c.is_ascii_whitespace() && depth == 0 => {
                        if let Some(s) = start.take() {
                            parts.push(&inner[s..i]);
                        }
                        continue;
                    }
                    _ => {}
                }
                if start.is_none() {
                    start = Some(i);
                }
            }
            if let Some(s) = start {
                parts.push(&inner[s..]);
            }
            let mut lengths = Vec::new();
            let mut color_parts = Vec::new();
            for p in parts {
                if color_parts.is_empty() && (p.ends_with("px") || p == "0" || p == "0.0") {
                    if let Some(v) = parse_px_val(p) {
                        lengths.push(v);
                        continue;
                    }
                }
                if !lengths.is_empty() && p.ends_with("px") && color_parts.is_empty() {
                    if let Some(v) = parse_px_val(p) {
                        lengths.push(v);
                        continue;
                    }
                }
                color_parts.push(p);
            }
            if lengths.len() >= 2 {
                let dx = lengths[0];
                let dy = lengths[1];
                let r = lengths.get(2).copied().unwrap_or(0.0).max(0.0);
                let color = if color_parts.is_empty() { "black".to_string() } else { color_parts.join(" ") };
                return Some(LayerFilterReach::DropShadow {
                    dx,
                    dy,
                    rx: r,
                    ry: r,
                    color,
                    opacity: "1".to_string(),
                });
            }
        }
        return None;
    }
    if let Some(pos) = filter.defs.find("<feDropShadow ") {
        let tag = &filter.defs[pos..];
        let end = tag.find("/>").unwrap_or(tag.len());
        let tag = &tag[..end];
        if !filter.defs[pos + end..].contains("<fe") {
            let dx = attr_value(tag, "dx").and_then(|v| v.parse::<f64>().ok()).unwrap_or(2.0);
            let dy = attr_value(tag, "dy").and_then(|v| v.parse::<f64>().ok()).unwrap_or(2.0);
            let std = attr_value(tag, "stdDeviation").unwrap_or("2 2");
            let mut nums = std.split_whitespace().filter_map(|v| v.parse::<f64>().ok());
            let rx = nums.next().unwrap_or(2.0).max(0.0);
            let ry = nums.next().unwrap_or(rx).max(0.0);
            let color = attr_value(tag, "flood-color").unwrap_or("black").to_string();
            let opacity = attr_value(tag, "flood-opacity").unwrap_or("1").to_string();
            return Some(LayerFilterReach::DropShadow { dx, dy, rx, ry, color, opacity });
        }
    }
    None
}

fn scale_bitmap_alpha(bmp: Bitmap, alpha: f32) -> Option<Bitmap> {
    let a = alpha.clamp(0.0, 1.0);
    if (a - 1.0).abs() < 1e-6 {
        return Some(bmp);
    }
    let (w, h) = (u32::from(bmp.width()), u32::from(bmp.height()));
    let mut out = Pixmap::new(w as u16, h as u16);
    composite::apply(out.data_as_u8_slice_mut(), bmp.pixmap().data_as_u8_slice(), a, Composite::SourceOver, None);
    Bitmap::new(out)
}

/// Converts a simple `blur` or `drop-shadow` filter with a non-identity linear CTM into an
/// equivalent device-space `CanvasFilter` with `Affine::IDENTITY` so `FILTER_RENDERER` does not
/// need to apply a rotated/scaled layer transform.
fn device_space_layer_filter(filter: &CanvasFilter, linear_ctm: Affine) -> Option<CanvasFilter> {
    if linear_ctm == Affine::IDENTITY {
        return None;
    }
    let reach = parse_layer_filter_reach(filter)?;
    let [a, b, cc, d, _, _] = linear_ctm.as_coeffs();
    let sx = a.hypot(b).max(1e-6);
    let sy = cc.hypot(d).max(1e-6);
    let attr = |s: &str| s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    match reach {
        LayerFilterReach::Blur { rx, ry } => {
            let (arx, ary) = (rx * sx, ry * sy);
            if filter.defs.is_empty() && (arx - ary).abs() < 1e-6 {
                Some(CanvasFilter {
                    page: filter.page.clone(),
                    value: format!("blur({arx}px)"),
                    defs: String::new(),
                    transform: Affine::IDENTITY,
                })
            } else {
                Some(CanvasFilter {
                    page: filter.page.clone(),
                    value: "url(#pyro-canvas-filter)".to_string(),
                    defs: format!(
                        "<filter id=\"pyro-canvas-filter\" x=\"-100%\" y=\"-100%\" width=\"300%\" height=\"300%\" color-interpolation-filters=\"sRGB\">\
                         <feGaussianBlur stdDeviation=\"{arx} {ary}\"/></filter>"
                    ),
                    transform: Affine::IDENTITY,
                })
            }
        }
        LayerFilterReach::DropShadow { dx, dy, rx, ry, color, opacity } => {
            let tdx = a * dx + cc * dy;
            let tdy = b * dx + d * dy;
            let (arx, ary) = (rx * sx, ry * sy);
            if filter.defs.is_empty() && (arx - ary).abs() < 1e-6 && opacity == "1" {
                Some(CanvasFilter {
                    page: filter.page.clone(),
                    value: format!("drop-shadow({tdx}px {tdy}px {arx}px {color})"),
                    defs: String::new(),
                    transform: Affine::IDENTITY,
                })
            } else {
                Some(CanvasFilter {
                    page: filter.page.clone(),
                    value: "url(#pyro-canvas-filter)".to_string(),
                    defs: format!(
                        "<filter id=\"pyro-canvas-filter\" x=\"-100%\" y=\"-100%\" width=\"300%\" height=\"300%\" color-interpolation-filters=\"sRGB\">\
                         <feDropShadow dx=\"{tdx}\" dy=\"{tdy}\" stdDeviation=\"{arx} {ary}\" flood-color=\"{}\" flood-opacity=\"{}\"/></filter>",
                        attr(&color),
                        attr(&opacity),
                    ),
                    transform: Affine::IDENTITY,
                })
            }
        }
    }
}

fn render_filtered_layer_ops(
    w: u16,
    h: u16,
    ops: &[LayerOp],
    filter: &CanvasFilter,
    linear_ctm: Affine,
    pre_alpha: f32,
    render: FilterRenderer,
) -> Option<Bitmap> {
    let reach = parse_layer_filter_reach(filter)?;
    let device_filter = device_space_layer_filter(filter, linear_ctm);
    let effective_filter = device_filter.as_ref().unwrap_or(filter);
    let [a, b, cc, d, _, _] = linear_ctm.as_coeffs();
    let sx = a.hypot(b).max(1e-6);
    let sy = cc.hypot(d).max(1e-6);
    match reach {
        LayerFilterReach::Blur { rx, ry } => {
            let pad_x = (3.0 * rx * sx).ceil() as u32 + 2;
            let pad_y = (3.0 * ry * sy).ceil() as u32 + 2;
            let (pw, ph) = (u32::from(w) + 2 * pad_x, u32::from(h) + 2 * pad_y);
            if !valid_size(pw, ph) {
                return None;
            }
            let src = replay_layer_ops(pw, ph, ops, Vec2::new(f64::from(pad_x), f64::from(pad_y)))?;
            let src = scale_bitmap_alpha(src, pre_alpha)?;
            let filtered = render(src.pixmap(), effective_filter)?;
            crop_pixmap(&filtered, pad_x, pad_y, w, h).and_then(Bitmap::new)
        }
        LayerFilterReach::DropShadow { dx, dy, rx, ry, color, opacity } => {
            let tdx = a * dx + cc * dy;
            let tdy = b * dx + d * dy;
            let bx = (3.0 * rx * sx).ceil() as u32 + 2;
            let by = (3.0 * ry * sy).ceil() as u32 + 2;
            if tdx.abs() <= 512.0 && tdy.abs() <= 512.0 {
                let pad_x = tdx.abs().ceil() as u32 + bx;
                let pad_y = tdy.abs().ceil() as u32 + by;
                let (pw, ph) = (u32::from(w) + 2 * pad_x, u32::from(h) + 2 * pad_y);
                if valid_size(pw, ph) {
                    let src = replay_layer_ops(pw, ph, ops, Vec2::new(f64::from(pad_x), f64::from(pad_y)))?;
                    let src = scale_bitmap_alpha(src, pre_alpha)?;
                    let filtered = render(src.pixmap(), effective_filter)?;
                    return crop_pixmap(&filtered, pad_x, pad_y, w, h).and_then(Bitmap::new);
                }
            }
            // Long-distance drop shadow: render shadow source shifted by (tdx, tdy) into a
            // small padded buffer, extract shadow-only via feFlood+feComposite+feGaussianBlur,
            // then composite the unshifted foreground over it.
            let (pw, ph) = (u32::from(w) + 2 * bx, u32::from(h) + 2 * by);
            if !valid_size(pw, ph) {
                return None;
            }
            let sh_src = replay_layer_ops(pw, ph, ops, Vec2::new(tdx + f64::from(bx), tdy + f64::from(by)))?;
            let sh_src = scale_bitmap_alpha(sh_src, pre_alpha)?;
            let attr = |s: &str| s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
            let (arx, ary) = (rx * sx, ry * sy);
            let defs = format!(
                "<filter id=\"pyro-canvas-filter\" x=\"-100%\" y=\"-100%\" width=\"300%\" height=\"300%\" color-interpolation-filters=\"sRGB\">\
                 <feFlood flood-color=\"{}\" flood-opacity=\"{}\"/>\
                 <feComposite in2=\"SourceAlpha\" operator=\"in\"/>\
                 <feGaussianBlur stdDeviation=\"{arx} {ary}\"/></filter>",
                attr(&color),
                attr(&opacity),
            );
            let sh_filter = CanvasFilter {
                page: filter.page.clone(),
                value: "url(#pyro-canvas-filter)".to_string(),
                defs,
                transform: Affine::IDENTITY,
            };
            let sh_filtered = render(sh_src.pixmap(), &sh_filter)?;
            let mut out = crop_pixmap(&sh_filtered, bx, by, w, h)?;
            if let Some(fg) = replay_layer_ops(u32::from(w), u32::from(h), ops, Vec2::ZERO) {
                composite::apply(out.data_as_u8_slice_mut(), fg.pixmap().data_as_u8_slice(), pre_alpha.clamp(0.0, 1.0), Composite::SourceOver, None);
            }
            Bitmap::new(out)
        }
    }
}

#[cfg(test)]
mod tests;
