//! pyro-render: renders a page [`Snapshot`] to pixels with Blitz (html5ever,
//! Stylo, Taffy, Parley; painted by Vello) and compares the result against a
//! baseline. No JS engine and no pyro crate but pyro-canvas (the
//! process's fonts, shared with canvas text): the browser thread
//! builds the snapshot (`pyro_webapi::PageDom::render_snapshot`), this crate
//! renders it on a [`worker::RenderWorker`] thread.
//!
//! Stages, timed separately ([`Timings`]):
//! 1. parse + style + layout, waiting for the sub-resources Blitz asks for
//!    (stylesheets, images, fonts) through a [`Fetcher`];
//! 2. paint into a backend-neutral display list and hash it ([`scene_hash`]);
//! 3. raster: replay the list into vello_cpu (default, deterministic) or
//!    vello on wgpu (`gpu` feature), read back RGBA.
//!
//! A match skips stage 3 when the display-list hash equals the hash recorded
//! for the baseline, and stops at the first differing pixel when no
//! difference is allowed.
//!
//! A [`Live`] snapshot carries the page as a keyed node list instead of
//! HTML: the renderer keeps the page's Blitz document and applies only what
//! changed since its previous render (`mirror` module).

mod color_profile;
mod compare;
pub use compare::shutdown_worker_pool as shutdown_for_fork;
mod geometry;
mod hash;
mod hit;
mod mirror;
mod transition_frame;
mod vtt;
mod net;

pub use blitz_dom::custom_layout::CustomLayoutSnapshot;

struct DomCustomLayoutBridge;

impl DomCustomLayoutBridge {
    fn map_prop(p: &blitz_dom::custom_layout::CustomLayoutPropValue) -> pyro_dom::custom_layout::CustomLayoutPropValue {
        match p {
            blitz_dom::custom_layout::CustomLayoutPropValue::Standard(s) => {
                pyro_dom::custom_layout::CustomLayoutPropValue::Standard(s.clone())
            }
            blitz_dom::custom_layout::CustomLayoutPropValue::Custom(s) => {
                pyro_dom::custom_layout::CustomLayoutPropValue::Custom(s.clone())
            }
            blitz_dom::custom_layout::CustomLayoutPropValue::Registered(v) => {
                pyro_dom::custom_layout::CustomLayoutPropValue::Registered(v.clone())
            }
        }
    }

    fn map_constraints_in(c: &blitz_dom::custom_layout::CustomLayoutConstraintsInput) -> pyro_dom::custom_layout::CustomLayoutConstraintsInput {
        pyro_dom::custom_layout::CustomLayoutConstraintsInput {
            available_inline_size: c.available_inline_size,
            available_block_size: c.available_block_size,
            fixed_inline_size: c.fixed_inline_size,
            fixed_block_size: c.fixed_block_size,
            percentage_inline_size: c.percentage_inline_size,
            percentage_block_size: c.percentage_block_size,
            data_id: c.data_id,
        }
    }

    fn map_constraints_out(c: pyro_dom::custom_layout::CustomLayoutConstraintsInput) -> blitz_dom::custom_layout::CustomLayoutConstraintsInput {
        blitz_dom::custom_layout::CustomLayoutConstraintsInput {
            available_inline_size: c.available_inline_size,
            available_block_size: c.available_block_size,
            fixed_inline_size: c.fixed_inline_size,
            fixed_block_size: c.fixed_block_size,
            percentage_inline_size: c.percentage_inline_size,
            percentage_block_size: c.percentage_block_size,
            data_id: c.data_id,
        }
    }

    fn map_node_info(info: &blitz_dom::custom_layout::CustomLayoutNodeInfo) -> pyro_dom::custom_layout::CustomLayoutNodeInfo {
        pyro_dom::custom_layout::CustomLayoutNodeInfo {
            edges: pyro_dom::custom_layout::CustomLayoutEdges {
                inline_start: info.edges.inline_start,
                inline_end: info.edges.inline_end,
                block_start: info.edges.block_start,
                block_end: info.edges.block_end,
            },
            constraints: Self::map_constraints_in(&info.constraints),
            properties: info.properties.iter().map(|(k, v)| (k.clone(), Self::map_prop(v))).collect(),
        }
    }

    fn map_children(children: &[blitz_dom::custom_layout::CustomLayoutChildInfo]) -> Vec<pyro_dom::custom_layout::CustomLayoutChildInfo> {
        children
            .iter()
            .map(|c| pyro_dom::custom_layout::CustomLayoutChildInfo {
                properties: c.properties.iter().map(|(k, v)| (k.clone(), Self::map_prop(v))).collect(),
            })
            .collect()
    }
}

impl blitz_dom::custom_layout::CustomLayoutHost for DomCustomLayoutBridge {
    fn is_registered(&self, name: &str) -> bool {
        pyro_dom::custom_layout::with_custom_layout_host(|h| h.is_registered(name)).unwrap_or(false)
    }
    fn input_properties(&self, name: &str) -> Vec<String> {
        pyro_dom::custom_layout::with_custom_layout_host(|h| h.input_properties(name)).unwrap_or_default()
    }
    fn child_input_properties(&self, name: &str) -> Vec<String> {
        pyro_dom::custom_layout::with_custom_layout_host(|h| h.child_input_properties(name)).unwrap_or_default()
    }
    fn layout_options(&self, name: &str) -> (bool, bool) {
        pyro_dom::custom_layout::with_custom_layout_host(|h| h.layout_options(name)).unwrap_or((true, false))
    }
    fn run_intrinsic_sizes(
        &self,
        name: &str,
        container: &blitz_dom::custom_layout::CustomLayoutNodeInfo,
        children: &[blitz_dom::custom_layout::CustomLayoutChildInfo],
        compute_child_intrinsic: &mut dyn FnMut(usize) -> (f32, f32),
    ) -> Option<(f32, f32)> {
        let c_info = Self::map_node_info(container);
        let ch_info = Self::map_children(children);
        pyro_dom::custom_layout::with_custom_layout_host(|h| {
            h.run_intrinsic_sizes(name, &c_info, &ch_info, compute_child_intrinsic)
        })
        .flatten()
    }
    fn run_layout(
        &self,
        name: &str,
        container: &blitz_dom::custom_layout::CustomLayoutNodeInfo,
        children: &[blitz_dom::custom_layout::CustomLayoutChildInfo],
        layout_child: &mut dyn FnMut(usize, blitz_dom::custom_layout::CustomLayoutConstraintsInput) -> blitz_dom::custom_layout::CustomChildFragmentResult,
    ) -> Option<blitz_dom::custom_layout::CustomLayoutOutput> {
        let c_info = Self::map_node_info(container);
        let ch_info = Self::map_children(children);
        let res = pyro_dom::custom_layout::with_custom_layout_host(|h| {
            h.run_layout(name, &c_info, &ch_info, &mut |idx, cin| {
                let r = layout_child(idx, Self::map_constraints_out(cin));
                pyro_dom::custom_layout::CustomChildFragmentResult {
                    inline_size: r.inline_size,
                    block_size: r.block_size,
                    baseline: r.baseline,
                    data_id: r.data_id,
                }
            })
        })
        .flatten()?;
        Some(blitz_dom::custom_layout::CustomLayoutOutput {
            auto_block_size: res.auto_block_size,
            baseline: res.baseline,
            data_id: res.data_id,
            child_fragments: res
                .child_fragments
                .into_iter()
                .map(|f| blitz_dom::custom_layout::CustomChildFragmentPlacement {
                    child_index: f.child_index,
                    inline_offset: f.inline_offset,
                    block_offset: f.block_offset,
                    constraints: Self::map_constraints_out(f.constraints),
                })
                .collect(),
        })
    }
}

pub fn set_custom_layout_bridge(enabled: bool) {
    if enabled {
        blitz_dom::custom_layout::set_custom_layout_host(Some(std::rc::Rc::new(DomCustomLayoutBridge)));
    } else {
        blitz_dom::custom_layout::set_custom_layout_host(None);
    }
}
mod page_box;
pub mod pdf;
mod svg_use;
pub mod worker;

use std::collections::HashMap;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use stylo_taffy::CopyStyleGetters;

use std::time::{Duration, Instant};

use anyrender::recording::Scene;
use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{DocumentConfig, StyleThreading};
use blitz_traits::shell::{ColorScheme, Viewport as BlitzViewport};
pub use blitz_traits::shell::{InputCapabilities, Pointer};
pub use blitz_dom::MediaEnvironment;

pub fn media_environment(viewport: &pyro_dom::media::Viewport) -> MediaEnvironment {
    MediaEnvironment {
        screen: Some((viewport.screen_width.unwrap_or(viewport.width), viewport.screen_height.unwrap_or(viewport.height))),
        reduced_motion: viewport.reduced_motion,
        device_posture_folded: viewport.device_posture_folded,
        forced_colors: viewport.forced_colors,
    }
}
use kurbo::{Affine, Rect};
use parley::fontique::Blob;
use parley::FontContext;
use peniko::{Color, Fill};

pub use compare::{
    compare, decode_png, diff_image, encode_jpeg, encode_png, encode_rgb24, encode_yuv420p, CompareResult,
};
pub use geometry::{child_index_builds, inline_index_builds, inline_root_walks, BoxPosition, BoxQuads, LayoutBox, StickyBox, TextWord};
pub use hash::scene_hash;
pub use hit::{HitProbe, HitVisit};
pub use blitz_paint::HitShape;
pub use mirror::{DeltaOp, MirrorStats, Rebuild, Tree, TreeKind, TreeNode, TOP};
pub use blitz_traits::net::{CorsCredentials, Destination, FetchOptions};
pub use net::{is_plain_cors, Fetched, Fetcher};

/// Whether the diagnostic timers run (`Pyro.geometryStats`,
/// `Performance.getMetrics` durations): off until a client asks for them, so
/// layout syncs read no clocks only to add their readings up. Counters, and
/// the clocks behaviour depends on (fetch deadlines), are not affected.
pub mod profiling {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ON: AtomicBool = AtomicBool::new(false);

    /// Turns the timers on for the rest of the process, Blitz's phase timers
    /// included.
    pub fn enable() {
        ON.store(true, Ordering::Relaxed);
        blitz_dom::phase_profile::set_timing(true);
    }

    /// Whether the timers are on.
    #[inline]
    pub fn on() -> bool {
        ON.load(Ordering::Relaxed)
    }
}

/// Where document syncs spend their time (diagnostics, `Pyro.geometryStats`;
/// only while [`profiling`] is on).
pub mod sync_profile {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static MIRROR: AtomicU64 = AtomicU64::new(0);
    static SETTLE: AtomicU64 = AtomicU64::new(0);
    static RESOLVE: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn record(mirror: Duration, settle: Duration, resolve: Duration) {
        MIRROR.fetch_add(mirror.as_nanos() as u64, Ordering::Relaxed);
        SETTLE.fetch_add(settle.as_nanos() as u64, Ordering::Relaxed);
        RESOLVE.fetch_add(resolve.as_nanos() as u64, Ordering::Relaxed);
    }

    /// As [`take`], without resetting.
    pub fn peek() -> (f64, f64, f64) {
        let ms = |a: &AtomicU64| a.load(Ordering::Relaxed) as f64 / 1e6;
        (ms(&MIRROR), ms(&SETTLE), ms(&RESOLVE))
    }

    /// Milliseconds applying node lists, settling sub-resources and resolving
    /// (style + layout) since the last call.
    pub fn take() -> (f64, f64, f64) {
        let ms = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / 1e6;
        (ms(&MIRROR), ms(&SETTLE), ms(&RESOLVE))
    }
}

/// Milliseconds per Blitz `resolve` phase on this thread (profiling).
/// Inline layouts Blitz built (shaped) on this thread, and their text bytes.
pub fn blitz_rebuilds() -> (u64, u64) {
    blitz_dom::phase_profile::rebuilds()
}

/// Times the default-width probe of a text field shaped a font on this thread (a cache miss).
pub fn blitz_square_font_shapings() -> u64 {
    blitz_dom::square_font_shapings()
}

/// Nodes Blitz's style traversal visited on this thread.
pub fn blitz_restyles() -> u64 {
    blitz_dom::phase_profile::restyles()
}

/// Elements Blitz styled, matched, shared and reused on this thread.
pub fn blitz_style_stats() -> [u64; 4] {
    blitz_dom::phase_profile::style_stats_peek()
}

/// Layout-children collections and table context builds Blitz made on this thread.
pub fn blitz_constructions() -> (u64, u64) {
    blitz_dom::phase_profile::constructions()
}

/// Inline layouts Blitz broke into lines on this thread, the lines it kept from their last
/// break (resumed after text changed past them), and the text bytes the line breaker went over.
pub fn blitz_line_breaks() -> (u64, u64, u64) {
    blitz_dom::phase_profile::line_breaks()
}

/// Layout algorithm runs Blitz made to place children on this thread (cache
/// misses, not size measurements), and how many were the root element's.
pub fn blitz_performed_layouts() -> (u64, u64) {
    blitz_dom::phase_profile::performed_layouts()
}

/// `resolve` calls Blitz made on this thread, and how many of their layout passes ran Taffy.
pub fn blitz_passes() -> (u64, u64) {
    blitz_dom::phase_profile::passes()
}

/// Layout nodes Blitz's rounding reached on this thread, and subtrees it skipped.
pub fn blitz_rounding() -> (u64, u64) {
    blitz_dom::phase_profile::rounding()
}

/// Tables Blitz built from scratch on this thread, and the table cells it read from their styles
/// (by those builds and by updates of the rows that changed).
pub fn blitz_tables() -> (u64, u64) {
    blitz_dom::phase_profile::tables()
}

/// Table grids Blitz laid out on this thread: whole, and again from their last layout in the rows
/// that changed.
pub fn blitz_table_grids() -> (u64, u64) {
    blitz_dom::phase_profile::table_grids()
}

pub fn blitz_phases() -> [f64; 9] {
    blitz_dom::phase_profile::peek()
}

pub fn blitz_set_style_layout_timing(on: bool) {
    blitz_dom::phase_profile::set_style_layout_timing(on);
}

pub fn blitz_style_and_layout_nanos() -> (u64, u64) {
    blitz_dom::phase_profile::style_and_layout_nanos()
}

/// Content digest for caching baselines (xxh3).
pub fn digest(bytes: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(bytes)
}

/// Tallest image a full-page render produces (device px).
pub const MAX_HEIGHT: u32 = 16_384;
/// Widest image (device px).
pub const MAX_WIDTH: u32 = 16_384;

/// What the browser thread hands to the renderer: plain data, `Send`.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub raster_budget: pyro_raster::PageRasters,
    pub transition_frames: Vec<pyro_dom::geometry::TransitionFrame>,
    pub paint_worklets: Vec<pyro_dom::geometry::PaintWorkletImage>,
    /// pyro: precomputed CSS Layout API (`display: layout(...)`) snapshots for render-thread layout.
    pub layout_worklets: Vec<(u64, blitz_dom::custom_layout::CustomLayoutSnapshot)>,
    /// pyro: precomputed CSS Layout API snapshots per child frame document (by frame client id).
    pub frame_layout_worklets: Vec<(String, Vec<(u64, blitz_dom::custom_layout::CustomLayoutSnapshot)>)>,
    /// The document as HTML: current DOM, form state written into
    /// attributes, `<style>` text from the style engine (CSSOM edits
    /// included), no scripts.
    pub html: String,
    /// pyro: the frame table: the documents the snapshot's frame elements show, by the index
    /// their `data-pyro-frame` names (`pyro_layout::frame_table`). Markup holds no frame content or client.
    pub frames: blitz_dom::FrameTable,
    /// Actual document URL when it differs from the resource base.
    pub document_url: Option<String>,
    /// Relative URLs resolve against this base.
    pub base_url: String,
    /// Texts of `<link rel=stylesheet>` sheets by absolute URL, served to
    /// Blitz without a fetch (they include CSSOM edits).
    pub sheets: HashMap<String, String>,
    /// CSS px.
    pub width: u32,
    pub height: u32,
    pub device_scale_factor: f64,
    pub dark: bool,
    /// Primary pointer precision and hover support for interaction media queries.
    pub input: InputCapabilities,
    pub media_environment: MediaEnvironment,
    /// `print` media (CDP `Emulation.setEmulatedMedia`): `@media print`
    /// rules apply instead of `screen` ones.
    pub print: bool,
    /// Window scroll position (CSS px).
    pub scroll_x: f64,
    pub scroll_y: f64,
    /// Sub-resource bytes fetched for an earlier snapshot of the same
    /// document are reused while this key is unchanged (the loader id).
    pub resource_scope: String,
    /// Whether the focused element matches `:focus-visible`.
    pub focus_visible: bool,
    /// Render key of the activated (`:active`) element, if any.
    pub active: Option<u64>,
    /// URLs committed in this context, for `:visited` link matching.
    pub visited_urls: Vec<String>,
    /// Permissions-Policy `vertical-scroll` is disabled for this document.
    pub vertical_scroll_disabled: bool,
    /// Active navigation transition URLs `(at, from, to)` for `@navigation` / `if(navigation(...))`.
    pub navigation_urls: (Option<String>, Option<String>, Option<String>),
    /// The page as a keyed tree, rendered with the page's persistent
    /// document instead of `html` (see [`Live`]).
    pub live: Option<Live>,
    /// Scroll offsets (CSS px) of elements of a [`Live`] document by key;
    /// those of other elements are reset. `None` leaves the document's.
    pub element_scroll: Option<Vec<(u64, (f64, f64))>>,
    /// How far each `position: sticky` element of a [`Live`] document is
    /// moved from its laid-out place (CSS px, by key), as the page's scroll
    /// positions have it; those of other elements are reset. `None` leaves
    /// the document's.
    pub sticky_offsets: Option<Vec<(u64, (f64, f64))>>,
    /// The current scroll targets of a [`Live`] document (CSS Overflow 5 § 2.1, scroll marker
    /// selection): each scroll container's key (`u64::MAX` for the viewport) and its target's.
    /// `None` leaves the document's.
    pub scroll_targets: Option<Vec<(u64, u64)>>,
    pub popover_anchors: Vec<(u64, u64)>,
    pub canvas_drawn_transforms: Vec<(u64, u64, [f64; 6])>,
    /// Straight RGBA painted under the document where it has no background
    /// (CDP `Emulation.setDefaultBackgroundColorOverride`); `None`: white.
    pub background: Option<[u8; 4]>,
    /// Bitmaps of the drawn canvases of a [`Live`] document, painted as
    /// their elements' content (other canvases paint nothing).
    pub canvases: Vec<CanvasImage>,
    /// The animated values of a [`Live`] document's elements now
    /// ([`Renderer::set_animations`]); `None` leaves the document's.
    pub animations: Option<Arc<AnimationFrame>>,
    /// pyro: the animations of the frames' documents now, by frame client (`srcdoc` frames'
    /// `data-pyro-frame-client`; their elements by `data-pyro-key`).
    pub frame_animations: Vec<(String, Arc<AnimationFrame>)>,
    /// pyro: the `content-visibility: auto` elements' state as the layout engine determined it
    /// (by key: skipped, last remembered size); `None` leaves the document's.
    pub content_visibility: Option<Vec<(u64, bool, [Option<f32>; 2])>>,
    /// An XML document (XHTML, SVG, other XML): selectors match element and
    /// attribute names case-sensitively. A [`Live`] document whose value
    /// changes is built anew.
    pub xml_document: bool,
    /// Document encoding is visual `ISO-8859-8`: applies the HTML § 15.3.5 ISO-8859-8
    /// `unicode-bidi` UA rules. A [`Live`] document whose value changes is built anew.
    pub iso_8859_8: bool,
    /// Document character encoding label (e.g. `"windows-1252"`, `"windows-1251"`). `None` / `"UTF-8"` uses UTF-8.
    pub charset: Option<String>,
    /// A document in quirks mode: percentage heights look through `auto`-height blocks for
    /// their basis (Quirks Mode §3.5). A [`Live`] document whose value changes is built anew.
    pub quirks_mode: bool,
    /// A document in limited-quirks mode: with [`Self::quirks_mode`], a line without text has no
    /// strut (Quirks Mode §3.3, the line height calculation quirk). A [`Live`] document whose
    /// value changes is built anew.
    pub limited_quirks_mode: bool,
    /// Container `<iframe>`/`<frame>` `marginwidth`/`marginheight` pixel lengths (HTML § 15.3.1).
    pub frame_margin_width: Option<f32>,
    pub frame_margin_height: Option<f32>,
    /// The document's HTTP `Content-Language` (one language tag), the last
    /// fallback for `:lang()`. A [`Live`] document whose value changes is
    /// built anew.
    pub content_language: Option<String>,
    /// The document's `CSS.registerProperty()` registrations, in order: name, syntax, inherits,
    /// initial value. Registered on the document before it is styled (a registration made since
    /// a [`Live`] document's last frame restyles it).
    pub registered_properties: Vec<(String, String, bool, Option<String>)>,
    /// The page's selection, painted highlighted in screenshots of a [`Live`]
    /// document ([`Renderer::paint`]; PDFs show none).
    pub selection: Option<TextSelection>,
    /// The page's custom highlights and target text, bottom first, painted under the selection
    /// in screenshots of a [`Live`] document.
    pub highlights: Vec<TextHighlight>,
    /// The focused text control's selection: its node key and start and end in UTF-16 code
    /// units of its value, painted in screenshots of a [`Live`] document.
    pub control_selection: Option<(u64, u32, u32)>,
    /// The replaced elements the selection holds (their node keys), painted with its tint.
    pub selected_replaced: Vec<u64>,
    /// Custom highlights covering replaced elements (images, video, canvas), bottom first.
    pub highlighted_replaced: Vec<(Option<String>, Vec<u64>)>,
    /// The caret of the focused editing host: a text node's key and an offset in UTF-16 code
    /// units of its data, or an element's key and 0 (no text at the caret), painted in
    /// screenshots of a [`Live`] document.
    pub caret: Option<(u64, u32)>,
    /// The element `:target` matches (its key).
    pub url_target: Option<u64>,
    /// Document timeline time in milliseconds for sampling animated raster images (e.g. APNG).
    pub image_time_ms: f64,
    /// Per-element animated image elapsed times (by render key) for `image-animation` transitions.
    pub image_anim_times: Vec<(u64, f64)>,
    /// Active WebVTT cues JSON per `<video>` element (by render key).
    pub video_cues: Vec<(u64, String)>,
    /// Active WebVTT cues JSON per child frame document (by frame client id), each holding
    /// `(render_key, json)` pairs for `<video>` elements in that frame.
    pub frame_video_cues: Vec<(String, Vec<(u64, String)>)>,
    /// Optional incremental delta against the page's existing [`Live`] mirror.
    /// When `Some`, [`Renderer::mirror`] applies these ops via `Mirror::apply_delta`
    /// instead of diffing `live.tree`, avoiding full-tree serialization on mutations.
    pub delta: Option<Vec<DeltaOp>>,
}

/// A highlight of a page ([`Snapshot::highlights`]): a custom highlight's name (`None`: the
/// target text, `::target-text`) and its ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextHighlight {
    pub name: Option<String>,
    pub ranges: Vec<TextSelection>,
}

/// A page's selection ([`Snapshot::selection`]): from `start` to `end` in
/// tree order, each the render key of a text node and an offset in UTF-16
/// code units of its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextSelection {
    pub start: (u64, u32),
    pub end: (u64, u32),
}

pub use blitz_dom::animation;
pub use blitz_dom::{FrameContent, FrameTable, FrameTableData};

/// The animated values of a persistent document's elements at one moment,
/// by element key (`blitz_dom::animation`): elements left out have none.
pub type AnimationFrame = Vec<(u64, animation::ElementEffects)>;

/// A canvas element's bitmap ([`Snapshot::canvases`]).
#[derive(Clone, Debug)]
pub struct CanvasImage {
    /// The canvas element's render key.
    pub key: u64,
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA rows. The same `Arc` as the previous render's
    /// means the pixels did not change.
    pub rgba: Arc<Vec<u8>>,
    /// A video frame of media a page must not read back (cross-origin without CORS): the
    /// HTML-in-Canvas privacy paint draws it and taints the canvas
    /// (`blitz_dom::node::RasterImageData::tainting`).
    pub tainting: bool,
    /// Whether `rgba` is already premultiplied (sRGB `<canvas>` bitmaps).
    pub premultiplied: bool,
}

/// A snapshot of a page whose Blitz document the renderer keeps between
/// renders: each render applies only what changed since the page's last
/// one (`mirror` module). A new `resource_scope` (navigation) or base URL
/// starts a new document; [`Renderer::forget`] drops it.
#[derive(Clone, Debug)]
pub struct Live {
    /// Which page's document (unique per renderer).
    pub page: u64,
    /// The page now. The same `Arc` as the previous render's means nothing
    /// changed.
    pub tree: Arc<Tree>,
    /// Key of the element [`Area::Element`] captures.
    pub clip: Option<u64>,
    /// Keys of the hovered and focused elements, put on the document before
    /// it is laid out ([`Renderer::set_interaction`]); `None` leaves the
    /// document's pointer and focus as they are.
    pub interaction: Option<(Option<u64>, Option<u64>)>,
}

/// All per-page interaction state applied to a mirror document before resolving.
#[derive(Clone, Debug)]
pub struct InteractionStates {
    pub hovered: Option<u64>,
    pub focused: Option<u64>,
    pub active: Option<u64>,
    pub focus_visible: bool,
    pub vertical_scroll_disabled: bool,
    pub navigation_urls: (Option<String>, Option<String>, Option<String>),
    pub marker_group: Option<(u64, bool)>,
    pub cv_selection: Option<(u64, u64)>,
}

/// Attribute the snapshot puts on the element a screenshot is clipped to.
pub const CLIP_ATTRIBUTE: &str = "data-pyro-render-clip";

pub struct LayoutBoxes {
    /// By render key (`pyro_dom::snapshot::render_key`).
    pub boxes: Vec<(u64, LayoutBox)>,
    /// `position: sticky` elements (their boxes are laid out as if static).
    pub sticky: Vec<(u64, StickyBox)>,
    pub document_width: f64,
    pub document_height: f64,
    /// `fetch`/`layout`: bringing the document up to date; `scene`: reading the boxes.
    pub timings: Timings,
}

/// Chrome's page geometry for a paper and margins in inches (top, right,
/// bottom, left), as [`PdfOptions::paper`] and [`PdfOptions::margins`] in CSS px;
/// `None` when no content area is left. Measured on Chrome 156 (Letter, A4,
/// Legal and small papers; margins from 0 to 1 in; scales 0.8 to 1.5):
///
/// - The paper is rounded up to whole points and margins down to whole points.
///   The content box is what is left of those, in points (0.4 in on Letter:
///   612 - 28 - 28 = 556 pt = 741.33 px).
/// - The written page size is that paper on a 300 dpi grid (A4's 596 x 842 pt
///   gives 2483 x 3508 dots, a 595.92 x 841.92 pt MediaBox, and 596 x 843 pt, Playwright's A4,
///   2483 x 3512).
/// - The content box's origin is the top and left margin in whole CSS px, rounded
///   (28 pt = 37.33 px starts at 37 px, 29 pt = 38.67 px at 39 px).
///
/// Scale does not enter: it divides the content box when laying out.
pub fn chrome_page_geometry(paper_in: (f64, f64), margins_in: [f64; 4]) -> Option<((f64, f64), [f64; 4])> {
    const PT_PER_IN: f64 = 72.0;
    const PT_PER_DOT: f64 = PT_PER_IN / 300.0;
    let paper_pt = ((paper_in.0 * PT_PER_IN).ceil(), (paper_in.1 * PT_PER_IN).ceil());
    let [top, right, bottom, left] = margins_in.map(|m| (m * PT_PER_IN).floor());
    let content_pt = (paper_pt.0 - left - right, paper_pt.1 - top - bottom);
    if content_pt.0 < 1.0 || content_pt.1 < 1.0 {
        return None;
    }
    let to_px = |pt: f64| pt / pdf::PX_TO_PT;
    // In single precision: 843 pt, 3512.5 dots exactly, is 3512 and 1191 pt, 4962.5, is 4963.
    let page_px = |pt: f64| {
        let dots = pt as f32 * (1.0 / PT_PER_DOT) as f32;
        to_px((dots as f64 + 0.5).floor() * PT_PER_DOT)
    };
    let paper = (page_px(paper_pt.0), page_px(paper_pt.1));
    let (origin_top, origin_left) = (to_px(top).round(), to_px(left).round());
    let margins = [
        origin_top,
        paper.0 - origin_left - to_px(content_pt.0),
        paper.1 - origin_top - to_px(content_pt.1),
        origin_left,
    ];
    Some((paper, margins))
}

/// Blink's layout units per CSS px.
const UNITS_PER_PX: f64 = 64.0;

fn whole_px_up(units: i64) -> f64 {
    (units as f64 / UNITS_PER_PX).ceil()
}

/// Paper and margins as Chrome's print settings hold them, whole points, for
/// [`PageArea::layout_sizes`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageArea {
    paper: (f32, f32),
    /// Top, right, bottom, left.
    margins: [f32; 4],
}

/// The [`PageArea`] of a paper and margins in inches.
pub fn chrome_page_area(paper_in: (f64, f64), margins_in: [f64; 4]) -> PageArea {
    PageArea {
        paper: ((paper_in.0 * 72.0).ceil() as f32, (paper_in.1 * 72.0).ceil() as f32),
        margins: margins_in.map(|m| (m * 72.0).floor() as f32),
    }
}

impl PageArea {
    /// What layout gets at `factor` (CSS px): the page area rounded up, which
    /// is the whole CSS px a page holds and what block-level content fills and percentages of it
    /// resolve against, and rounded down, which viewport units and what the initial
    /// containing block holds see (`LayoutView::GetLayoutSize`). Measured on Chrome 156
    /// by markers at 50% of each, on 192 papers, margins, scales and shrinks: A4 with
    /// no margins is 794.67 px, so 795 and 794; with 0.4 in margins 720.02, so 721
    /// and 720. A full-width link still ends at the page's 741.33 px on Letter with
    /// 0.4 in margins: it is 742 px wide, and clipped at what the page shows.
    ///
    /// The page area, as Blink computes it (`PageBoxDefaultSize`,
    /// `ResolvePageBoxGeometry`, `CreateConstraintSpaceForPageArea`), is in `f32`
    /// and layout units of 1/64 px: the paper in CSS px rounds to a unit, then
    /// the paper and each margin are scaled and truncate to a unit, and what the
    /// margins leave rounds up. A4 with 0.4 in margins is 1048 px by the numbers,
    /// but 842 pt is 1122.671875 in units and 28 pt is 37.328125, which leave
    /// 1048.015625: a page holds 1049 px. Measured on Chrome 156 by what fits in a
    /// page: 400 of 400 sizes (5 papers, 10 margins, 8 scales), and 198 of 198
    /// overflow widths.
    fn layout_sizes(&self, factor: f32) -> ((f64, f64), (f64, f64)) {
        let (w, h) = self.units(factor);
        let down = |units: i64| (units as f64 / UNITS_PER_PX).floor();
        ((whole_px_up(w), whole_px_up(h)), (down(w), down(h)))
    }

    /// How far down a page shows, before [`PageArea::layout_sizes`] rounds up (CSS px).
    /// Less than a unit on paper shows nothing, and a link in it has no
    /// annotation: measured 1 row in 1310.015625 px at scale 0.8 (0.0125 px on
    /// paper) is dropped, in 1048.015625 at scale 1 (0.015625) it is kept.
    fn shown_height(&self, factor: f32) -> f64 {
        let (_, units) = self.units(factor);
        let px = units as f64 / UNITS_PER_PX;
        let on_paper = px.fract() / factor as f64;
        if on_paper > 0.0 && on_paper * UNITS_PER_PX < 1.0 - 1e-3 {
            px.floor()
        } else {
            px
        }
    }

    /// The page area's size in layout units.
    fn units(&self, factor: f32) -> (i64, i64) {
        const UNITS: f32 = UNITS_PER_PX as f32;
        let px = |pt: f32| pt * 96.0 / 72.0;
        let scaled = |v: f32| (v * factor * UNITS) as i64;
        let side = |paper: f32, a: f32, b: f32| {
            let paper = (px(paper) * UNITS).round() / UNITS;
            scaled(paper) - scaled(px(a)) - scaled(px(b))
        };
        let [top, right, bottom, left] = self.margins;
        (side(self.paper.0, left, right), side(self.paper.1, top, bottom))
    }
}

/// `Page.printToPDF` options.
#[derive(Clone, Debug)]
pub struct PdfOptions {
    /// Elements that become one page each (Paprize: `.pz-page`).
    pub page_selector: String,
    /// Page size (CSS px) when no element matches.
    pub paper: (f64, f64),
    /// Paper margins when no element matches (CSS px: top, right, bottom,
    /// left): the document is cut into the content box's height.
    pub margins: [f64; 4],
    /// [`chrome_page_area`] of `paper` and `margins`; `None`: their difference.
    pub page_area: Option<PageArea>,
    /// Content scale when no element matches (1 = 100%).
    pub scale: f64,
    /// Paint background colors and images.
    pub print_background: bool,
    /// Pages to keep, 1-based inclusive ranges in order; empty keeps all.
    pub page_ranges: Vec<(usize, usize)>,
    /// `page_selector` pages go on `paper` as Chrome places them ([`page_box`]), rather than
    /// each being a page of its own size.
    pub place_on_paper: bool,
    /// The document prints in `print` media: not under an emulated `screen`.
    pub print_media: bool,
    /// Write a tag tree (headings, paragraphs, links) when no element
    /// matches (`generateTaggedPDF`, Chrome's default).
    pub tagged: bool,
    /// Maximum image resolution in pixels per inch (DPI) when embedding
    /// raster images. When `Some(dpi)` (positive, finite), images whose
    /// rendered resolution in the PDF exceeds `dpi` are downscaled to `dpi`
    /// before embedding; `None` keeps full resolution (or falls back to
    /// `PYRO_PDF_IMAGE_DPI` if set).
    pub image_dpi: Option<f64>,
}

impl PdfOptions {
    /// `page_selector` pages, else `paper` cuts without margins, at 100%,
    /// with backgrounds, every page.
    pub fn new(page_selector: impl Into<String>, paper: (f64, f64)) -> PdfOptions {
        PdfOptions {
            page_selector: page_selector.into(),
            paper,
            margins: [0.0; 4],
            page_area: None,
            scale: 1.0,
            print_background: true,
            page_ranges: Vec::new(),
            place_on_paper: false,
            print_media: true,
            tagged: true,
            image_dpi: None,
        }
    }
}

/// One page of a [`PdfOutput`].
#[derive(Clone, Debug)]
pub struct PdfPage {
    /// The page box in the document (device px).
    pub rect: Rect,
    /// How far content inside the box reaches past its right and bottom
    /// edges (CSS px; 0 when it fits).
    pub overflow_right: f64,
    pub overflow_bottom: f64,
    /// The box reaching furthest past the page (`<tag class>` x,y wxh), when one does.
    pub culprit: Option<String>,
    /// Where the page goes on paper; without one the page is its rectangle's size.
    pub placement: Option<pdf::Placement>,
}

/// A document's PDF pages painted but not written yet
/// ([`Renderer::paint_pdf_page`]): plain data, so another thread (the
/// render thread, [`Renderer::write_pdf`]) can write it.
pub struct PdfPaint {
    scene: Scene,
    pages: Vec<PdfPage>,
    by_selector: bool,
    /// Device px to points.
    scale: f64,
    /// The text runs painted into `scene`, in paint order.
    runs: Vec<blitz_paint::TextRun>,
    /// Paper cuts: links and structure ([`pdf::Extras`]).
    extras: Option<Box<pdf::Extras>>,
    /// The document was laid out again at the paper's width (and back).
    #[allow(dead_code)]
    relaid: bool,
    image_dpi: Option<f64>,
    timings: Timings,
}

pub struct PdfOutput {
    pub bytes: Vec<u8>,
    pub pages: Vec<PdfPage>,
    /// Pages came from `page_selector` (else: the document cut by `paper`).
    pub by_selector: bool,
    pub stats: pdf::PdfStats,
    /// Display-list commands of the whole document.
    pub commands: usize,
    /// `scene`: paint; `raster`: PDF writing.
    pub timings: Timings,
}

/// Which part of the page to rasterize.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Area {
    /// The viewport at the snapshot's scroll position.
    #[default]
    Viewport,
    /// The whole document from its top-left corner (`fullPage`,
    /// `captureBeyondViewport`).
    FullPage,
    /// A rectangle in CSS px, relative to the document (CDP `clip`), with
    /// its own scale factor. Without `beyond_viewport` the page keeps the
    /// snapshot's scroll position (fixed elements stay where the viewport
    /// shows them); with it the document is painted from its top-left
    /// corner (`captureBeyondViewport`).
    Clip { x: f64, y: f64, width: f64, height: f64, scale: f64, beyond_viewport: bool },
    /// The border box of the element marked with [`CLIP_ATTRIBUTE`].
    Element,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Backend {
    #[default]
    Cpu,
    /// vello on wgpu; falls back to the CPU when built without `gpu`.
    Gpu,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    pub transition_old_images: usize,
    pub transition_live_targets: usize,
    pub transition_live_recordings: usize,
    /// Sub-resources Blitz waited for.
    pub fetch: Duration,
    /// Parse, style and layout (fetch excluded).
    pub layout: Duration,
    /// Display list and its hash.
    pub scene: Duration,
    /// Raster and readback; zero on a hash hit.
    pub raster: Duration,
    /// Baseline PNG decode (first compare with a baseline only).
    pub decode: Duration,
    /// Pixel compare.
    pub compare: Duration,
    /// Style and layout passes while sub-resources arrived (1 when
    /// everything the page asked for came before the first layout).
    pub layout_passes: u32,
    /// How a [`Live`] snapshot used the page's document.
    pub mirror: Option<MirrorStats>,
    /// Encoding of the returned images (PNG, JPEG), or their conversion to
    /// pyro's raw formats.
    pub encode: Duration,
    /// Writing the image to the capture's file (`Job::Capture` `out`).
    pub write: Duration,
    /// CPU time of the process (all its threads) while the capture rendered,
    /// encoded and wrote, measured in `worker::capture` (zero elsewhere).
    pub cpu: Duration,
}

impl Timings {
    pub fn total(&self) -> Duration {
        self.fetch + self.layout + self.scene + self.raster + self.decode + self.compare + self.encode + self.write
    }
}

/// Straight (not premultiplied) RGBA8. Opaque unless the snapshot's
/// [`Snapshot::background`] is translucent.
#[derive(Clone, Debug, PartialEq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub(crate) const BACKDROP_KEY_BIT: u64 = 1 << 63;

#[derive(Clone, Debug)]
pub struct TransitionBox {
    pub key: u64,
    pub name: String,
    pub size: (f64, f64),
    pub transform: [f64; 6],
    pub transform_3d: Option<[f64; 16]>,
    pub ink: [f64; 4],
    pub image: Option<RgbaImage>,
    pub group_styles: String,
    pub group_classes: Vec<String>,
    pub containing_group: Option<String>,
    pub children_border: String,
    pub children_border_insets: [f64; 2],
}

/// Stages 1 and 2: the display list, not rasterized yet.
/// Parameters for painting a page's already-synced live document directly
/// ([`Renderer::paint_live_page`]) without building a [`Snapshot`] or [`Tree`].
#[derive(Clone, Copy, Debug)]
pub struct LivePaintOptions {
    pub width: u32,
    pub height: u32,
    pub dpr: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub background: Option<[u8; 4]>,
    pub clip: Option<u64>,
    pub image_time_ms: f64,
}

/// Metadata stored on the browser thread's `Mirror` for the last `Area::Viewport`
/// live capture cached on `RenderWorker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LiveFbMeta {
    pub width: u32,
    pub height: u32,
    pub dpr_bits: u64,
    pub scroll_x_bits: u64,
    pub scroll_y_bits: u64,
    pub background: Option<[u8; 4]>,
    pub page_dark: bool,
    pub opaque: bool,
    pub dom_version: u64,
    pub sheet_generation: u64,
    pub geometry_generation: u64,
    /// Cached result of scanning for `position: fixed` / `background-attachment: fixed`
    /// so consecutive scroll-blit frames skip walking the DOM.
    pub scroll_blit_safe: Option<bool>,
}

/// A partial dirty-rect tile painted on the browser thread for blitting into
/// `RenderWorker`'s cached viewport framebuffer (`Job::RasterDirtyTile`).
/// When `rect.2 == 0 || rect.3 == 0`, the pixels are unchanged and `RenderWorker`
/// re-encodes the cached framebuffer directly.
pub struct DirtyTile {
    pub page: u64,
    pub full_width: u32,
    pub full_height: u32,
    /// `(dx0, dy0, dw, dh)` in device pixels.
    pub rect: (u32, u32, u32, u32),
    /// `(dx, dy)` device-pixel scroll shift to apply to the cached framebuffer before blitting `rect`.
    /// `(0, 0)` for non-scroll dirty updates; `(0, dy)` for vertical scroll-blits.
    pub scroll_delta: (i32, i32),
    pub scene: Scene,
    pub opaque: bool,
    pub tile_hash: u64,
    pub timings: Timings,
}

/// Zero-copy `PaintScene` adapter that composes a fixed `Affine` transform into every command
/// pushed into `inner`, eliminating temporary `page_scene: Scene` allocation and `append_scene` copies.
struct TransformPaintScene<'a, S: PaintScene> {
    inner: &'a mut S,
    transform: Affine,
    has_backdrop_filter: bool,
}

impl<'a, S: PaintScene> TransformPaintScene<'a, S> {
    #[inline]
    fn new(inner: &'a mut S, transform: Affine) -> Self {
        Self { inner, transform, has_backdrop_filter: false }
    }
}

impl<S: PaintScene> anyrender::RenderContext for TransformPaintScene<'_, S> {}

impl<S: PaintScene> PaintScene for TransformPaintScene<'_, S> {
    #[inline]
    fn reset(&mut self) {
        self.inner.reset();
    }
    #[inline]
    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<peniko::BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl kurbo::Shape,
        filter: Option<Arc<anyrender::Filter>>,
        backdrop_filter: Option<Arc<anyrender::Filter>>,
    ) {
        if backdrop_filter.is_some() {
            self.has_backdrop_filter = true;
        }
        self.inner.push_layer(fill, blend, alpha, self.transform * transform, clip, filter, backdrop_filter);
    }
    #[inline]
    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl kurbo::Shape) {
        self.inner.push_clip_layer(fill, self.transform * transform, clip);
    }
    #[inline]
    fn pop_layer(&mut self) {
        self.inner.pop_layer();
    }
    #[inline]
    fn stroke<'b>(
        &mut self,
        style: &kurbo::Stroke,
        transform: Affine,
        paint: impl Into<anyrender::PaintRef<'b>>,
        brush_transform: Option<Affine>,
        shape: &impl kurbo::Shape,
    ) {
        self.inner.stroke(style, self.transform * transform, paint, brush_transform, shape);
    }
    #[inline]
    fn fill<'b>(
        &mut self,
        style: Fill,
        transform: Affine,
        paint: impl Into<anyrender::PaintRef<'b>>,
        brush_transform: Option<Affine>,
        shape: &impl kurbo::Shape,
    ) {
        self.inner.fill(style, self.transform * transform, paint, brush_transform, shape);
    }
    #[inline]
    fn draw_glyphs<'b, 's: 'b>(
        &'b mut self,
        font: &'b peniko::FontData,
        font_size: f32,
        hint: bool,
        normalized_coords: &'b [anyrender::NormalizedCoord],
        embolden: kurbo::Vec2,
        style: impl Into<peniko::StyleRef<'b>>,
        paint: impl Into<anyrender::PaintRef<'b>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = anyrender::Glyph> + Clone,
    ) {
        self.inner.draw_glyphs(
            font,
            font_size,
            hint,
            normalized_coords,
            embolden,
            style,
            paint,
            brush_alpha,
            self.transform * transform,
            glyph_transform,
            glyphs,
        );
    }
    #[inline]
    fn draw_box_shadow(&mut self, transform: Affine, rect: Rect, color: Color, radius: f64, std_dev: f64) {
        self.inner.draw_box_shadow(self.transform * transform, rect, color, radius, std_dev);
    }
    #[inline]
    fn append_scene(&mut self, scene: Scene, scene_transform: Affine) {
        if !self.has_backdrop_filter {
            self.has_backdrop_filter = scene.commands.iter().any(|cmd| {
                matches!(cmd, anyrender::recording::RenderCommand::PushLayer(l) if l.backdrop_filter.is_some())
            });
        }
        self.inner.append_scene(scene, self.transform * scene_transform);
    }
}

/// Thread-local pooled single-threaded `VelloCpuImageRenderer` for one-off SVG, canvas-filter,
/// and element-scene rasterizations, avoiding repeated internal tile/strip buffer allocations.
fn with_pooled_cpu_renderer<R>(
    w: u32,
    h: u32,
    threshold: Option<u8>,
    f: impl FnOnce(&mut VelloCpuImageRenderer) -> R,
) -> R {
    thread_local! {
        static POOLED: std::cell::RefCell<Option<(VelloCpuImageRenderer, (u32, u32))>> =
            const { std::cell::RefCell::new(None) };
    }
    POOLED.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            let r = ensure_cpu(&mut slot, w, h, 0);
            r.set_text_aliasing_threshold(threshold);
            f(r)
        } else {
            let mut r = VelloCpuImageRenderer::with_threads(w, h, 0);
            r.set_text_aliasing_threshold(threshold);
            f(&mut r)
        }
    })
}

/// Result of painting a live `Area::Viewport` capture on the browser thread.
pub enum LiveCapturePaint {
    /// Full viewport scene to rasterize and cache in `RenderWorker`'s `live_fb`.
    Full { page: u64, painted: Painted },
    /// Partial dirty-rect tile (or unchanged fast path) to blit into `RenderWorker`'s `live_fb`.
    Tile(DirtyTile),
}

/// A rendered display list ready for [`Renderer::raster`] (and `Send` across threads).
pub struct Painted {
    scene: Scene,
    /// Every pixel is opaque (raster output needs no un-premultiplying).
    opaque: bool,
    pub hash: u64,
    pub width: u32,
    pub height: u32,
    pub timings: Timings,
}

#[derive(Debug)]
pub enum RenderError {
    /// No element carries [`CLIP_ATTRIBUTE`] or it has no box.
    NoElement,
    Resource(String),
    /// The area is empty or larger than [`MAX_WIDTH`] x [`MAX_HEIGHT`].
    BadArea(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::Resource(m) => f.write_str(m),
            RenderError::NoElement => f.write_str("the element has no box to capture"),
            RenderError::BadArea(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RenderError {}

/// Loads system fonts without the platform font API, now, on this thread
/// (`serve --fork`): see [`pyro_canvas::fonts::use_fork_safe_fonts`]. Call
/// before any render.
pub fn use_fork_safe_fonts() {
    pyro_canvas::fonts::use_fork_safe_fonts();
    drop(process_fonts());
}

/// [`use_fork_safe_fonts`] on a thread of its own, so the caller can start its
/// engine meanwhile (the font scan is half of a fork template's start). From
/// this call on no font use touches the platform API; one that comes before
/// the scan is done waits for it. Join the thread before any `fork`. `None`:
/// the thread could not start and the fonts were loaded here.
pub fn load_fork_safe_fonts() -> Option<std::thread::JoinHandle<()>> {
    pyro_canvas::fonts::choose_fork_safe_fonts();
    let started = std::thread::Builder::new().name("pyro-fonts".into()).spawn(use_fork_safe_fonts);
    if started.is_err() {
        use_fork_safe_fonts();
    }
    started.ok()
}

/// Whether [`use_fork_safe_fonts`] was called (fonts never touch CoreText).
pub fn fork_safe_fonts() -> bool {
    pyro_canvas::fonts::fork_safe_fonts()
}

/// Enables or disables parallel Stylo/Rayon layout (`false` inside a
/// `serve --fork` template so thread pools are not spawned before `fork()`).
pub fn set_parallel_layout(enabled: bool) {
    blitz_dom::set_parallel_layout(enabled);
}

/// The process's fonts (`pyro_canvas::fonts`, shared with canvas text), with
/// Blitz's list bullet font added once: every [`Renderer`] works on a clone.
pub fn media_font_metrics() -> Box<dyn style::device::servo::FontMetricsProvider> {
    thread_local! {
        static MEDIA_FONTS: Arc<std::sync::Mutex<FontContext>> = Arc::new(std::sync::Mutex::new(process_fonts()));
    }
    MEDIA_FONTS.with(|fonts| blitz_dom::font_metrics_provider(fonts.clone()))
}

fn process_fonts() -> FontContext {
    static BULLET: std::sync::Once = std::sync::Once::new();
    BULLET.call_once(|| pyro_canvas::fonts::register_fonts(Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _)));
    pyro_canvas::fonts::font_context()
}

/// Warms the process-wide state a first render would otherwise pay for, on a
/// background thread: the system font scan, the system font database usvg
/// loads for the first inline SVG, Stylo's global data and the platform's
/// font fallback. Call once at startup, before any `fork`.
pub fn prewarm() -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("pyro-render-warm".into()).spawn(|| {
        struct NoFetch;
        impl Fetcher for NoFetch {
            fn fetch(&self, _url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
                done(Err("prewarm".into()));
            }
        }
        let snap = Snapshot {
            html: PREWARM_HTML.into(),
            base_url: "about:blank".into(),
            width: 64,
            height: 64,
            device_scale_factor: 1.0,
            ..Default::default()
        };
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let _ = Renderer::new().paint(&snap, Area::Viewport, &fetcher);
    })
}

/// Text in a few scripts (font fallback), a form control (text editor
/// layout) and an inline SVG (usvg's font database).
const PREWARM_HTML: &str = r#"<!doctype html><html><body style="font-family: system-ui">
<p>Aa 0 €<b>b</b><i>i</i> Ωж 中文 العربية</p><input value="x"><button>b</button>
<svg width="8" height="8"><text x="0" y="8">s</text></svg></body></html>"#;

/// UA rule that settles transitions and animations at their end values (the page samples them in).
/// `animation-name` only, not the `animation` shorthand: that would also reset `animation-timeline`
/// and `animation-range`, which the scroll-driven animations read from these styles.
static NO_TRANSITIONS: std::sync::LazyLock<blitz_dom::UserAgentStylesheet> = std::sync::LazyLock::new(|| {
    blitz_dom::UserAgentStylesheet::parse("*, *::before, *::after { transition: none !important; animation-name: none !important; }")
});
/// UA rules of HTML documents only (an XHTML document is styled without them, as Chrome):
/// HTML's rendering section hides a form the HTML parser put straight into a table, row group or
/// row, whatever author styles say (WPT html/rendering/non-replaced-elements/tables/form-in-tables
/// and form-in-tables-xhtml).
static HTML_ONLY: std::sync::LazyLock<blitz_dom::UserAgentStylesheet> = std::sync::LazyLock::new(|| {
    blitz_dom::UserAgentStylesheet::parse(
        "table > form, thead > form, tbody > form, tfoot > form, tr > form { display: none !important; }",
    )
});
/// Chrome's `<input type=file>` box ("Choose File · No file chosen"): Blitz
/// lays the control out with no content to size it by, so it would be
/// zero-sized and never visible or clickable.
static FILE_INPUT: std::sync::LazyLock<blitz_dom::UserAgentStylesheet> = std::sync::LazyLock::new(|| {
    blitz_dom::UserAgentStylesheet::parse(
        r#"input[type="file" i] { box-sizing: border-box; inline-size: 253px; min-block-size: 21px; }"#,
    )
});
/// HTML § 15.3.5 bidi UA rules for documents whose encoding is visual `ISO-8859-8`:
/// block/tabular/list elements get `bidi-override` (even with `dir`), while `textarea` and
/// non-button `<input>`s get `normal` (even with `dir`).
pub(crate) static ISO_8859_8_BIDI: std::sync::LazyLock<blitz_dom::UserAgentStylesheet> =
    std::sync::LazyLock::new(|| {
        blitz_dom::UserAgentStylesheet::parse(concat!(
            "@namespace url(http://www.w3.org/1999/xhtml);\n",
            ":is(address, blockquote, center, div, figure, figcaption, footer, form, header, hr, ",
            "legend, listing, main, p, plaintext, pre, search, summary, xmp, article, aside, h1, h2, h3, ",
            "h4, h5, h6, hgroup, nav, section, table, caption, colgroup, col, thead, tbody, ",
            "tfoot, tr, td, th, dir, dd, dl, dt, menu, ol, ul, li), ",
            ":is(address, blockquote, center, div, figure, figcaption, footer, form, header, hr, ",
            "legend, listing, main, p, plaintext, pre, search, summary, xmp, article, aside, h1, h2, h3, ",
            "h4, h5, h6, hgroup, nav, section, table, caption, colgroup, col, thead, tbody, ",
            "tfoot, tr, td, th, dir, dd, dl, dt, menu, ol, ul, li)[dir] { unicode-bidi: bidi-override; }\n",
            "textarea, textarea[dir], ",
            "input:not([type=\"submit\" i]):not([type=\"reset\" i]):not([type=\"button\" i]), ",
            "input:not([type=\"submit\" i]):not([type=\"reset\" i]):not([type=\"button\" i])[dir] ",
            "{ unicode-bidi: normal; }",
        ))
    });

static HYPHEN_DIGIT_BREAKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets the [`Renderer::hyphen_digit_breaks`] of every renderer made from now
/// on, in this process (`serve --hyphen-digit-breaks`). Off by default.
pub fn set_hyphen_digit_breaks(on: bool) {
    HYPHEN_DIGIT_BREAKS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The default [`set_hyphen_digit_breaks`] set.
pub fn hyphen_digit_breaks() -> bool {
    HYPHEN_DIGIT_BREAKS.load(std::sync::atomic::Ordering::Relaxed)
}

static TEXT_ANTIALIASING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Sets the [`Renderer::text_antialiasing`] of every renderer made from now on,
/// in this process (`serve --text-antialiasing off`). On by default.
pub fn set_text_antialiasing(on: bool) {
    TEXT_ANTIALIASING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The default [`set_text_antialiasing`] set.
pub fn text_antialiasing() -> bool {
    TEXT_ANTIALIASING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Sets how scrollbars take space in this process (`serve --scrollbars`): overlay scrollbars
/// (the default) take none; classic ones (`classic: true`, as Chrome's on Linux, where wpt.fyi
/// runs it) take 15 CSS px of their scroll container's padding box, and `scrollbar-gutter`
/// reserves that space. Call at startup, before any layout.
pub fn set_classic_scrollbars(classic: bool) {
    blitz_dom::set_scrollbar_mode(if classic {
        blitz_dom::ScrollbarMode::Classic
    } else {
        blitz_dom::ScrollbarMode::Overlay
    });
}

/// Whether classic scrollbars are the process default.
pub fn default_classic_scrollbars() -> bool {
    blitz_dom::current_scrollbar_mode() == blitz_dom::ScrollbarMode::Classic
}

/// Adds the font file at `path` (TTF/OTF/TTC) to the fonts of every page and
/// inline SVG in this process, as if it were installed (`serve --font`; WPT's
/// runner installs Ahem). Reads the file now and loads nothing else: call it
/// at startup, before any font use (a fork template may be made afterwards).
pub fn add_font_file(path: &std::path::Path) -> std::io::Result<()> {
    let bytes = Arc::new(std::fs::read(path)?);
    if skrifa::raw::FileRef::new(&bytes).is_err() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a TrueType or OpenType font"));
    }
    pyro_canvas::fonts::add_startup_font(Blob::new(bytes.clone() as _));
    blitz_dom::util::add_svg_font(bytes);
    Ok(())
}

/// The coverage (out of 255) from which a pixel of aliased text is painted: half
/// of the pixel, as Skia paints a pixel whose centre the outline covers.
const TEXT_ALIASING_THRESHOLD: u8 = 128;

/// A page's scroll offsets as last told ([`Renderer::set_timeline_scroll`], a snapshot's).
struct TimelineScroll {
    /// The scrolled elements, by key.
    elements: Vec<(u64, (f64, f64))>,
    viewport: (f64, f64),
    /// The page's document has them (false: it takes them at its next sync or render).
    applied: bool,
}

/// Fonts and raster backends, reused across renders on one thread.
/// Dense O(1) map for sequential `page: u64` IDs (`< 4096`), falling back to
/// `FxHashMap` only for arbitrary large IDs (e.g. unit tests). Eliminates hashing
/// on every `element_box`, `element_style`, and `hit_*` query.
struct PageMap<T> {
    dense: Vec<Option<T>>,
    overflow: rustc_hash::FxHashMap<u64, T>,
    count: usize,
}

impl<T> Default for PageMap<T> {
    fn default() -> Self {
        Self { dense: Vec::new(), overflow: rustc_hash::FxHashMap::default(), count: 0 }
    }
}

impl<T> PageMap<T> {
    const MAX_DENSE: u64 = 4096;

    #[inline]
    fn get(&self, key: &u64) -> Option<&T> {
        let k = *key;
        if k < Self::MAX_DENSE {
            self.dense.get(k as usize).and_then(Option::as_ref)
        } else {
            self.overflow.get(&k)
        }
    }

    #[inline]
    fn get_mut(&mut self, key: &u64) -> Option<&mut T> {
        let k = *key;
        if k < Self::MAX_DENSE {
            self.dense.get_mut(k as usize).and_then(Option::as_mut)
        } else {
            self.overflow.get_mut(&k)
        }
    }

    fn insert(&mut self, key: u64, value: T) -> Option<T> {
        if key < Self::MAX_DENSE {
            let idx = key as usize;
            if idx >= self.dense.len() {
                self.dense.resize_with(idx + 1, || None);
            }
            let prev = self.dense[idx].replace(value);
            if prev.is_none() {
                self.count += 1;
            }
            prev
        } else {
            let prev = self.overflow.insert(key, value);
            if prev.is_none() {
                self.count += 1;
            }
            prev
        }
    }

    fn remove(&mut self, key: &u64) -> Option<T> {
        let k = *key;
        let prev = if k < Self::MAX_DENSE {
            self.dense.get_mut(k as usize).and_then(Option::take)
        } else {
            self.overflow.remove(&k)
        };
        if prev.is_some() {
            self.count -= 1;
        }
        prev
    }

    #[inline]
    fn len(&self) -> usize {
        self.count
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<T> std::ops::Index<&u64> for PageMap<T> {
    type Output = T;
    #[inline]
    fn index(&self, key: &u64) -> &T {
        self.get(key).expect("no entry found for page")
    }
}

impl<T> std::ops::IndexMut<&u64> for PageMap<T> {
    #[inline]
    fn index_mut(&mut self, key: &u64) -> &mut T {
        self.get_mut(key).expect("no entry found for page")
    }
}

pub struct Renderer {
    /// Lazily initialized system `FontContext` (`process_fonts()`): deferred
    /// until the first geometry/layout/paint/PDF query so style-only Tier 1
    /// queries (`getComputedStyle`, `getByRole`, `toHaveCSS`) never pay for
    /// system font enumeration.
    font_ctx: Option<FontContext>,
    /// Fonts registered via [`Renderer::register_font`] before `font_ctx` was
    /// initialized (and also registered into lightweight style-only contexts).
    extra_fonts: Vec<Blob<u8>>,
    /// Content hashes of font and image blobs (`scene_hash`).
    blob_hashes: rustc_hash::FxHashMap<u64, u64>,
    cpu: Option<(VelloCpuImageRenderer, (u32, u32))>,
    /// The CPU backend for frames of [`THREADED_RASTER_PIXELS`] or more, on
    /// [`raster_threads`] threads of its own.
    cpu_threaded: Option<(VelloCpuImageRenderer, (u32, u32))>,
    #[cfg(feature = "gpu")]
    gpu: Option<(anyrender_vello::VelloImageRenderer, (u32, u32))>,
    resources: net::ResourceCache,
    /// Persistent documents of [`Live`] snapshots, by page.
    mirrors: PageMap<mirror::Mirror>,
    /// Per-page scrollbar gutter overrides (`None` follows process default).
    classic_scrollbars: PageMap<Option<bool>>,
    /// Animated values to sample into a page's persistent document at its
    /// next sync ([`Renderer::set_animations`]).
    animations: PageMap<Arc<AnimationFrame>>,
    /// The page's scroll offsets (scrolled elements by key, the viewport's) as last told, for
    /// scroll-driven animations, and whether the page's document has them. They outlive the
    /// document: one built again ([`Renderer::forget_document`], a rebuild in `mirror`) takes them
    /// at its first sync. (The page tells them once per change, so a document that lost them
    /// would sample its scroll timelines at offset 0 until the next scroll.)
    timeline_scroll: PageMap<TimelineScroll>,
    /// pyro: each page's pointer (client position) as last told ([`Renderer::set_pointer`]).
    pointer: PageMap<(f64, f64)>,
    /// pyro: each page's focused scroll marker group (its scroll container's key, and whether the
    /// focus ring shows) as last told ([`Renderer::set_focused_scroll_group`]).
    focused_scroll_group: PageMap<(u64, bool)>,
    /// OffscreenCanvas placeholder intrinsic sizes (`(render_key, (w, h))`), by page.
    canvas_placeholders: PageMap<Vec<(u64, (u32, u32))>>,
    /// pyro: the pages whose selection changed what `content-visibility: auto` holds relevant
    /// since the last [`Renderer::set_interaction_states`].
    cv_selection_changed: std::collections::HashSet<u64>,
    /// Interaction state staged by `BlitzGeometry::sync_inner` to fuse into the
    /// upcoming sync pass before `doc.resolve`.
    pending_interaction: PageMap<InteractionStates>,
    /// pyro: each page's scroll directions as last told ([`Renderer::set_scroll_directions`]),
    /// which a document built again takes at its next sync.
    scroll_directions: PageMap<Vec<(u64, (i8, i8))>>,
    /// pyro: each page's snap targets as last told ([`Renderer::set_snapped`]), likewise.
    snapped: PageMap<Vec<(u64, (bool, bool))>>,
    /// pyro: each page's scroll targets as last told ([`Renderer::set_scroll_targets`]), likewise.
    scroll_targets: PageMap<Vec<(u64, u64)>>,
    /// pyro: each page's stuck sticky boxes as last told ([`Renderer::set_stuck`]), likewise.
    stuck: PageMap<Vec<(u64, u8)>>,
    pdf_cache: pdf::PdfCache,
    /// Layout queries of persistent documents, by page (present once the
    /// page's document has been laid out for them).
    /// Cached geometry for each page now lives directly on `mirror::Mirror`.
    /// External SVG sprite files of persistent documents, by resource
    /// scope and URL.
    sprites: HashMap<(String, String), Arc<blitz_dom::util::SvgResource>>,
    /// External SVG `<image>`/`<feImage>` resources as `data:` URLs (`svg_use::resolve_images`),
    /// by resource scope and URL.
    svg_images: HashMap<(String, String), Arc<blitz_dom::util::SvgResource>>,
    /// Longest wait for sub-resources per render.
    pub fetch_timeout: Duration,
    /// Longest wait, before the first layout, for the fonts and images the
    /// document asked for (a browser's font block period); sheets block it
    /// until `fetch_timeout`.
    pub first_layout_wait: Duration,
    /// Chrome's soft wrap opportunity between a hyphen and a digit when the
    /// hyphen follows an ASCII letter or digit (`4b87-|916e`, `10-|20`; UAX
    /// #14 LB25 has none), while a minus sign stays with its number (`-120`,
    /// `A -5`): [`parley::HYPHEN_DIGIT_LINE_BREAK_OVERRIDE`]. Line breaking
    /// and min/max-content sizes (table columns, flex items) both use it.
    /// Read when a document is created: a page's persistent document keeps the
    /// value it was built with. Defaults to [`hyphen_digit_breaks`].
    pub hyphen_digit_breaks: bool,
    /// Glyphs rasterized antialiased (the default), or aliased: each pixel
    /// painted fully or not at all, as Chromium draws text when WPT's runner
    /// starts it without font antialiasing (`NoFontAntialiasing`), which the
    /// WPT reftests are judged with. Other drawing is antialiased either way,
    /// and PDFs are not rasterized. Defaults to [`text_antialiasing`].
    pub text_antialiasing: bool,
    /// Scratch framebuffer reused across [`Renderer::raster`] calls to avoid
    /// allocating and zero-filling 33 MB on every 4K frame.
    scratch_rgba: Vec<u8>,
    /// Persistent CPU framebuffer for the last `Area::Viewport` render of a live page,
    /// enabling dirty-rect partial paint + rasterization on small text-node deltas.
    cached_fb: Option<CachedFramebuffer>,
    /// Lightweight framebuffer cache on `RenderWorker` for `Job::RasterCapture` +
    /// `Job::RasterDirtyTile` (zero `BaseDocument` on `RenderWorker`).
    live_fb: Option<LiveFbCache>,
    /// Small reusable CPU rasterizer for dirty-rect tiles so the full-viewport
    /// `self.cpu` renderer is never resized.
    cpu_dirty: Option<(VelloCpuImageRenderer, (u32, u32))>,
    /// Scratch pixel buffer for dirty-rect tile rasterization.
    dirty_rgba: Vec<u8>,
    /// When true (`pyro-layout`), failed image/font fetches on mirrored documents
    /// are deferred so arriving sub-resources can be delivered incrementally via
    /// [`Renderer::retry_pending_resources`] without tearing down the document.
    defer_failed_subresources: bool,
    pub subpixel_text_positioning: bool,
}

struct LiveFbCache {
    page: u64,
    width: u32,
    height: u32,
    scene_hash: u64,
    pixels: Vec<u8>,
    encoded: Option<(worker::ImageFormat, Vec<u8>)>,
    png_bands: Option<compare::CachedPngBands>,
    jpeg_bands: Option<compare::CachedJpegBands>,
}

struct CachedFramebuffer {
    page: u64,
    width: u32,
    height: u32,
    dpr_bits: u64,
    scroll_x_bits: u64,
    scroll_y_bits: u64,
    opaque: bool,
    background: Option<[u8; 4]>,
    viewport_key: ViewportKey,
    page_dark: bool,
    text_antialiasing: bool,
    subpixel: bool,
    url_target: Option<u64>,
    interaction: Option<(Option<u64>, Option<u64>)>,
    active: Option<u64>,
    visited_urls: Vec<String>,
    focus_visible: bool,
    vertical_scroll_disabled: bool,
    navigation_urls: (Option<String>, Option<String>, Option<String>),
    element_scroll: Option<Vec<(u64, (f64, f64))>>,
    sticky_offsets: Option<Vec<(u64, (f64, f64))>>,
    scroll_targets: Option<Vec<(u64, u64)>>,
    popover_anchors: Vec<(u64, u64)>,
    canvas_drawn_transforms: Vec<(u64, u64, [f64; 6])>,
    content_visibility: Option<Vec<(u64, bool, [Option<f32>; 2])>>,
    scene_hash: u64,
    pixels: Vec<u8>,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

/// The alpha of an SVG image's tree drawn at `width` by `height` (each pixel's, row by row), for
/// blitz-dom's `shape-outside` image shapes: as the image paints, strokes, clips, masks and
/// opacity included.
fn svg_shape_alpha(tree: &anyrender_svg::usvg::Tree, width: u32, height: u32, page: &pyro_raster::PageRasters) -> Option<Vec<u8>> {
    let size = tree.size();
    // pyro: and no more pixels than an SVG canvas image (a float laid out huge keeps its box).
    if width == 0
        || height == 0
        || width > u16::MAX as u32
        || height > u16::MAX as u32
        || f64::from(width) * f64::from(height) > SVG_CANVAS_MAX_PIXELS
        || !(size.width() > 0.0 && size.height() > 0.0)
    {
        return None;
    }
    let _scope = anyrender_svg::PageRasterScope::enter(page);
    let _rgba_charge = page.reserve(width as usize * height as usize * 4).ok()?;
    let scale = kurbo::Affine::scale_non_uniform(width as f64 / size.width() as f64, height as f64 / size.height() as f64);
    let mut rgba = Vec::new();
    with_pooled_cpu_renderer(width, height, None, |renderer| {
        anyrender::ImageRenderer::render_to_vec(renderer, |scene| anyrender_svg::render_svg_tree(scene, tree, scale), &mut rgba);
    });
    Some(rgba.chunks_exact(4).map(|px| px[3]).collect())
}

fn memchr_foreign_object(bytes: &[u8]) -> bool {
    bytes.windows(14).any(|w| {
        w == b"foreignObject "
            || w == b"foreignObject>"
            || w == b"foreignObject\n"
            || w == b"foreignObject\r"
            || w == b"foreignObject\t"
    })
}

fn render_svg_document_scene(
    scene: &mut Scene,
    svg: &str,
    width: f32,
    height: f32,
    page: &pyro_raster::PageRasters,
    fragment: Option<&str>,
) -> bool {
    use blitz_dom::HtmlParserProvider as _;
    let vp_w = width.ceil().max(1.0) as u32;
    let vp_h = height.ceil().max(1.0) as u32;
    thread_local! {
        static SVG_FONT_CTX: FontContext = process_fonts();
    }
    let mut config = DocumentConfig {
        viewport: Some(blitz_traits::shell::Viewport::new(
            vp_w,
            vp_h,
            1.0,
            blitz_traits::shell::ColorScheme::Light,
        )),
        base_url: None,
        document_url: None,
        font_ctx: Some(SVG_FONT_CTX.with(|c| c.clone())),
        xml_document: true,
        raster_budget: page.clone(),
        html_parser_provider: Some(Arc::new(SvgImageParser)),
        frames: std::sync::Arc::new(blitz_dom::FrameTableData {
            nonce: blitz_dom::REJECT_ALL_NONCE.to_owned(),
            entries: Default::default(),
        }),
        ..DocumentConfig::default()
    };
    config.ua_stylesheets.push(NO_TRANSITIONS.clone());
    config.ua_stylesheets.push(FILE_INPUT.clone());
    let Some(mut document) = SvgImageParser.parse_svg_document(svg, config) else {
        return false;
    };
    let mut base = document.inner_mut();
    if let Some(frag) = fragment.filter(|f| !f.is_empty()) {
        let target = base.get_element_by_id(frag);
        base.set_url_target(target);
    }
    base.resolve(0.0);
    // SVG images drawn onto a canvas must never paint `:visited` link styles.
    let _unvisited = blitz_dom::node::UnvisitedPaint::enter();
    base.flush_text_input_layouts();
    blitz_paint::paint_scene_recording_text(scene, &mut base, 1.0, vp_w, vp_h, 0, 0, true);
    true
}

/// pyro-canvas's SVG images (`drawImage` of an `<img>` showing an SVG): the image at its natural
/// size (a dimension it lacks from its `viewBox` ratio, else 300 by 150), or at `target` size
/// when `createImageBitmap` requests resizing.
fn render_svg_canvas_image(
    bytes: &[u8],
    target: Option<(u32, u32)>,
    fragment: Option<&str>,
    page: &pyro_raster::PageRasters,
) -> Option<(Vec<u8>, u32, u32, pyro_raster::Reservation)> {
    let _scope = anyrender_svg::PageRasterScope::enter(page);
    let svg = blitz_dom::util::parse_svg_image_for_page(bytes, page).ok()?;
    let (width, height, w, h) = if let Some((tw, th)) = target {
        if tw == 0 || th == 0 || !pyro_canvas::valid_size(tw, th) {
            return None;
        }
        let wf = tw as f32;
        let hf = th as f32;
        if f64::from(tw) * f64::from(th) > SVG_CANVAS_MAX_PIXELS * 1.01 {
            return None;
        }
        (wf, hf, tw, th)
    } else {
        let ratio = svg.viewbox_aspect_ratio().filter(|r| r.is_finite() && *r > 0.0);
        let (width, height) = match (svg.intrinsic_width(), svg.intrinsic_height(), ratio) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some(r)) => (w, w / r),
            (None, Some(h), Some(r)) => (h * r, h),
            (Some(w), None, None) => (w, 150.0),
            (None, Some(h), None) => (300.0, h),
            (None, None, Some(r)) => (300.0, 300.0 / r),
            (None, None, None) => (300.0, 150.0),
        };
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return None;
        }
        // pyro: never more pixels than [`SVG_CANVAS_MAX_PIXELS`] (nor sides past the canvas's): an
        // image of a huge natural size is drawn smaller, and the canvas maps its source rectangle
        // onto the pixels (`drawImage`). The limit is checked before anything is allocated.
        let fit = (SVG_CANVAS_MAX_PIXELS / (f64::from(width) * f64::from(height))).sqrt().min(1.0);
        let fit = fit
            .min(f64::from(pyro_canvas::MAX_SIDE) / f64::from(width))
            .min(f64::from(pyro_canvas::MAX_SIDE) / f64::from(height));
        let (w, h) = (
            (f64::from(width) * fit).round().max(1.0) as u32,
            (f64::from(height) * fit).round().max(1.0) as u32,
        );
        if !pyro_canvas::valid_size(w, h) || f64::from(w) * f64::from(h) > SVG_CANVAS_MAX_PIXELS * 1.01 {
            return None;
        }
        (width, height, w, h)
    };
    let charge = page.reserve(w as usize * h as usize * 4).ok()?;
    let _scratch = page.reserve(w as usize * h as usize * 4).ok()?;
    let sized = svg.sized(width, height);
    let svg = sized.as_ref().unwrap_or(&svg);
    let viewport = svg.viewport_transform(width, height);
    let viewport = kurbo::Affine::new([viewport.sx, viewport.ky, viewport.kx, viewport.sy, viewport.tx, viewport.ty].map(f64::from));
    // Recorded, then replayed as a page is (the replay applies filter graphs and backdrops).
    let mut scene = Scene::new();
    let use_document = memchr_foreign_object(bytes) || fragment.is_some_and(|f| !f.is_empty());
    let rendered_doc = bytes.len() <= (256 << 10)
        && use_document
        && std::str::from_utf8(bytes)
            .ok()
            .is_some_and(|text| render_svg_document_scene(&mut scene, text, width, height, page, fragment));
    if !rendered_doc {
        if let Some(c) = svg.intrinsic_dimensions.root_background {
            let color = peniko::Color::from_rgba8(c.red, c.green, c.blue, c.alpha);
            let rect = kurbo::Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
            anyrender::PaintScene::fill(&mut scene, peniko::Fill::NonZero, kurbo::Affine::IDENTITY, color, None, &rect);
        }
        anyrender_svg::render_svg_tree(&mut scene, &svg.tree, viewport);
    }
    let mut rgba = Vec::new();
    let fit = kurbo::Affine::scale_non_uniform(f64::from(w) / f64::from(width), f64::from(h) / f64::from(height));
    with_pooled_cpu_renderer(w, h, None, |renderer| {
        anyrender::ImageRenderer::render_to_vec(renderer, |p| p.append_scene(scene, fit), &mut rgba);
    });
    Some((rgba, w, h, charge))
}

fn svg_canvas_image(
    bytes: &[u8],
    fragment: Option<&str>,
    page: &pyro_raster::PageRasters,
) -> Option<(Vec<u8>, u32, u32, pyro_raster::Reservation)> {
    render_svg_canvas_image(bytes, None, fragment, page)
}

fn svg_canvas_image_at_size(
    bytes: &[u8],
    width: u32,
    height: u32,
    fragment: Option<&str>,
    page: &pyro_raster::PageRasters,
) -> Option<(Vec<u8>, pyro_raster::Reservation)> {
    let (rgba, _, _, charge) = render_svg_canvas_image(bytes, Some((width, height)), fragment, page)?;
    Some((rgba, charge))
}

/// pyro: the most pixels an SVG image is rasterized at for a canvas (16 Mi: 64 MiB of RGBA).
const SVG_CANVAS_MAX_PIXELS: f64 = (1u64 << 24) as f64;

/// pyro-canvas's `filter`: the draw's output as the image of an SVG document holding the
/// referenced `<filter>`s, filtered by the value, as the canvas's pixels (user units are its
/// pixels, as Chromium filters a canvas in its bitmap's space).
/// pyro: registers the process's rasterizers other crates draw through: blitz-dom's for
/// `shape-outside` SVG images, pyro-canvas's for SVG images and canvas filters. Idempotent; done
/// by [`Renderer::new`] and by whoever installs layout before a page's scripts draw (pyro-layout).
pub fn register_hooks() {
    blitz_dom::set_svg_rasterizer(svg_shape_alpha);
    pyro_canvas::codec::set_svg_decoder(svg_canvas_image);
    pyro_canvas::codec::set_svg_sized_decoder(svg_canvas_image_at_size);
    pyro_canvas::set_filter_renderer(canvas_filter);
}

/// Parses a whitespace-separated list of standard CSS filter functions into an
/// `anyrender::Filter` so `canvas_filter` can filter the RGBA pixmap directly
/// without PNG-encoding into an SVG document and re-parsing with `usvg`.
/// Returns `None` for `url(...)` references, unknown functions, or complex units
/// so the caller falls back to the SVG filter path.
fn parse_css_canvas_filter(value: &str) -> Option<anyrender::Filter> {
    use anyrender::filters::FilterEffect;
    let s = value.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") {
        return None;
    }
    let parse_amount = |arg: &str, default: f32, clamp_max: Option<f32>| -> Option<f32> {
        let a = arg.trim();
        let v = if a.is_empty() {
            default
        } else if let Some(p) = a.strip_suffix('%') {
            p.trim().parse::<f32>().ok()? / 100.0
        } else {
            a.parse::<f32>().ok()?
        };
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        Some(match clamp_max {
            Some(max) => v.min(max),
            None => v,
        })
    };
    let parse_signed_px = |arg: &str| -> Option<f32> {
        let a = arg.trim();
        if a.is_empty() || a == "0" || a == "0.0" {
            return Some(0.0);
        }
        let px = a.strip_suffix("px").or_else(|| a.strip_suffix("PX"))?;
        let v = px.trim().parse::<f32>().ok()?;
        v.is_finite().then_some(v)
    };
    let parse_px = |arg: &str| -> Option<f32> {
        let v = parse_signed_px(arg)?;
        (v >= 0.0).then_some(v)
    };
    let parse_deg = |arg: &str| -> Option<f32> {
        let a = arg.trim();
        if a.is_empty() || a == "0" || a == "0.0" {
            return Some(0.0);
        }
        let lower = a.to_ascii_lowercase();
        let deg = if let Some(v) = lower.strip_suffix("deg") {
            v.trim().parse::<f32>().ok()?
        } else if let Some(v) = lower.strip_suffix("grad") {
            v.trim().parse::<f32>().ok()? * 0.9
        } else if let Some(v) = lower.strip_suffix("rad") {
            v.trim().parse::<f32>().ok()?.to_degrees()
        } else if let Some(v) = lower.strip_suffix("turn") {
            v.trim().parse::<f32>().ok()? * 360.0
        } else {
            return None;
        };
        deg.is_finite().then_some(deg)
    };

    let mut effects = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let open = rest.find('(')?;
        let name = rest[..open].trim();
        let after_open = &rest[open + 1..];
        let mut depth = 1usize;
        let mut close = None;
        for (idx, ch) in after_open.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        let arg = &after_open[..close];
        rest = &after_open[close + 1..];
        let effect = if name.eq_ignore_ascii_case("blur") {
            let r = parse_px(arg)?;
            // `Filter::linear_list` downscales blurs with sigma >= 8, which diverges from
            // full-resolution SVG `<feGaussianBlur>`; fall back to the SVG graph path.
            if r >= 8.0 {
                return None;
            }
            FilterEffect::blur(r)
        } else if name.eq_ignore_ascii_case("brightness") {
            FilterEffect::brightness(parse_amount(arg, 1.0, None)?)
        } else if name.eq_ignore_ascii_case("contrast") {
            FilterEffect::contrast(parse_amount(arg, 1.0, None)?)
        } else if name.eq_ignore_ascii_case("grayscale") {
            FilterEffect::grayscale(parse_amount(arg, 1.0, Some(1.0))?)
        } else if name.eq_ignore_ascii_case("hue-rotate") {
            FilterEffect::hue_rotate(parse_deg(arg)?)
        } else if name.eq_ignore_ascii_case("invert") {
            FilterEffect::invert(parse_amount(arg, 1.0, Some(1.0))?)
        } else if name.eq_ignore_ascii_case("opacity") {
            FilterEffect::opacity(parse_amount(arg, 1.0, Some(1.0))?)
        } else if name.eq_ignore_ascii_case("saturate") {
            FilterEffect::saturate(parse_amount(arg, 1.0, None)?)
        } else if name.eq_ignore_ascii_case("sepia") {
            FilterEffect::sepia(parse_amount(arg, 1.0, Some(1.0))?)
        } else {
            return None;
        };
        effects.push(effect);
    }
    if effects.is_empty() {
        return None;
    }
    Some(anyrender::Filter::linear_list(effects.into_iter()))
}

fn canvas_filter(source: &pyro_canvas::Pixmap, filter: &pyro_canvas::CanvasFilter) -> Option<pyro_canvas::Pixmap> {
    let _scope = anyrender_svg::PageRasterScope::enter(&filter.page);
    let (w, h) = (u32::from(source.width()), u32::from(source.height()));
    let _scratch = filter.page.reserve(w as usize * h as usize * 12).ok()?;
    let t = filter.transform;
    let is_identity = t == kurbo::Affine::IDENTITY;
    let inv = if is_identity { kurbo::Affine::IDENTITY } else { t.inverse() };
    // Fast path: standard CSS filter functions directly on the premultiplied RGBA pixmap,
    // avoiding PNG encode -> SVG build -> usvg parse -> PNG decode.
    if filter.defs.is_empty() {
        if let Some(parsed) = parse_css_canvas_filter(&filter.value) {
            let mut scene = Scene::new();
            let device_rect = kurbo::Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
            let rect = if is_identity { device_rect } else { inv.transform_rect_bbox(device_rect) };
            anyrender::PaintScene::push_layer(
                &mut scene,
                peniko::Fill::NonZero,
                peniko::Mix::Normal,
                1.0,
                t,
                &rect,
                Some(Arc::new(parsed)),
                None,
            );
            let brush = peniko::ImageBrush::new(peniko::ImageData {
                data: peniko::Blob::new(Arc::new(source.data_as_u8_slice().to_vec())),
                format: peniko::ImageFormat::Rgba8,
                width: w,
                height: h,
                alpha_type: peniko::ImageAlphaType::AlphaPremultiplied,
            });
            anyrender::PaintScene::draw_image(&mut scene, brush.as_ref(), inv);
            anyrender::PaintScene::pop_layer(&mut scene);
            let mut rgba = Vec::new();
            with_pooled_cpu_renderer(w, h, None, |renderer| {
                anyrender::ImageRenderer::render_to_vec(
                    renderer,
                    |p| p.append_scene(scene, kurbo::Affine::IDENTITY),
                    &mut rgba,
                );
            });
            return pyro_canvas::pixmap_from_premultiplied(rgba, w, h);
        }
    }
    let mut straight = source.data_as_u8_slice().to_vec();
    pyro_canvas::unpremultiply(&mut straight);
    let png = blitz_dom::util::SvgResource::new(pyro_canvas::codec::encode(&straight, w, h, pyro_canvas::Encoding::Png)?, false, &filter.page)?;
    let resources = blitz_dom::util::SvgResources::default();
    resources.write().ok()?.insert("pyro-canvas-source".into(), Arc::new(png));
    let attr = |s: &str| s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    let body = if is_identity {
        format!(
            "<image width=\"{w}\" height=\"{h}\" href=\"pyro-canvas-source\" filter=\"{}\"/>",
            attr(&filter.value),
        )
    } else {
        let [a, b, c, d, e, f] = t.as_coeffs();
        let [ia, ib, ic, id, ie, if_] = inv.as_coeffs();
        format!(
            "<g transform=\"matrix({a} {b} {c} {d} {e} {f})\" filter=\"{}\">\
             <image width=\"{w}\" height=\"{h}\" href=\"pyro-canvas-source\" transform=\"matrix({ia} {ib} {ic} {id} {ie} {if_})\"/></g>",
            attr(&filter.value),
        )
    };
    let source = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\"><defs>{}</defs>{body}</svg>",
        filter.defs,
    );
    let svg = blitz_dom::util::parse_svg_resources(source.as_bytes(), Some(&resources), &filter.page).ok()?;
    let mut scene = Scene::new();
    anyrender_svg::render_svg_tree(&mut scene, &svg.tree, kurbo::Affine::IDENTITY);
    let mut rgba = Vec::new();
    with_pooled_cpu_renderer(w, h, None, |renderer| {
        anyrender::ImageRenderer::render_to_vec(renderer, |p| p.append_scene(scene, kurbo::Affine::IDENTITY), &mut rgba);
    });
    pyro_canvas::pixmap_from_premultiplied(rgba, w, h)
}

impl Renderer {
    pub fn new() -> Self {
        register_hooks();
        Self {
            font_ctx: None,
            extra_fonts: Vec::new(),
            blob_hashes: rustc_hash::FxHashMap::default(),
            cpu: None,
            cpu_threaded: None,
            #[cfg(feature = "gpu")]
            gpu: None,
            resources: net::ResourceCache::default(),
            mirrors: PageMap::default(),
            classic_scrollbars: PageMap::default(),
            animations: PageMap::default(),
            timeline_scroll: PageMap::default(),
            pointer: PageMap::default(),
            focused_scroll_group: PageMap::default(),
            canvas_placeholders: PageMap::default(),
            cv_selection_changed: Default::default(),
            pending_interaction: PageMap::default(),
            scroll_directions: PageMap::default(),
            snapped: PageMap::default(),
            scroll_targets: PageMap::default(),
            stuck: PageMap::default(),
            pdf_cache: pdf::PdfCache::default(),
            sprites: HashMap::new(),
            svg_images: HashMap::new(),
            fetch_timeout: Duration::from_secs(10),
            first_layout_wait: Duration::from_secs(3),
            hyphen_digit_breaks: hyphen_digit_breaks(),
            text_antialiasing: text_antialiasing(),
            scratch_rgba: Vec::new(),
            cached_fb: None,
            live_fb: None,
            cpu_dirty: None,
            dirty_rgba: Vec::new(),
            defer_failed_subresources: false,
            subpixel_text_positioning: std::env::var_os("PYRO_SUBPIXEL_TEXT_POSITIONING").is_none_or(|mode| mode != "off"),
        }
    }

    /// Registers font bytes (TTF/OTF) for every later render, e.g. a font a
    /// test suite pins so baselines do not depend on the machine's fonts.
    pub fn register_font(&mut self, bytes: Vec<u8>) {
        let blob = Blob::new(Arc::new(bytes));
        if let Some(ctx) = self.font_ctx.as_mut() {
            ctx.collection.register_fonts(blob.clone(), None);
        }
        self.extra_fonts.push(blob);
    }

    fn ensure_fonts(&mut self) -> FontContext {
        if self.font_ctx.is_none() {
            let mut ctx = process_fonts();
            for blob in &self.extra_fonts {
                ctx.collection.register_fonts(blob.clone(), None);
            }
            self.font_ctx = Some(ctx);
        }
        self.font_ctx.as_ref().unwrap().clone()
    }

    fn style_only_fonts(&self) -> FontContext {
        use parley::fontique::{Collection, CollectionOptions, SourceCache};
        let mut ctx = FontContext {
            source_cache: SourceCache::new_shared(),
            collection: Collection::new(CollectionOptions { shared: false, system_fonts: false }),
        };
        for blob in &self.extra_fonts {
            ctx.collection.register_fonts(blob.clone(), None);
        }
        ctx
    }

    fn ensure_mirror_fonts(&mut self, page: u64) {
        if self.mirrors.get(&page).is_some_and(|m| !m.has_system_fonts) {
            let fonts = self.ensure_fonts();
            if let Some(m) = self.mirrors.get_mut(&page) {
                m.doc.replace_font_ctx(fonts);
                m.has_system_fonts = true;
            }
        }
    }

    /// Enables incremental sub-resource retry on mirrored documents so arriving
    /// images/fonts can be delivered via [`Renderer::retry_pending_resources`]
    /// instead of rebuilding the entire document.
    pub fn set_defer_failed_subresources(&mut self, defer: bool) {
        self.defer_failed_subresources = defer;
    }

    /// Re-checks deferred image/font fetches for `page` against `fetcher`,
    /// delivering any newly arrived resources directly into the existing
    /// `BaseDocument`. Returns `true` if handled incrementally (no rebuild
    /// needed), or `false` if the caller should fall back to `forget_document`.
    pub fn retry_pending_resources(&mut self, page: u64, fetcher: &Arc<dyn Fetcher>) -> bool {
        let Some(m) = self.mirrors.get_mut(&page) else {
            return false;
        };
        if !m.bridge.retry_pending(fetcher) {
            return false;
        }
        m.doc.handle_messages();
        self.invalidate_fb(page);
        true
    }

    /// Drops the persistent document of `page` (closed, or gone) and what was told for it.
    pub fn forget(&mut self, page: u64) {
        self.forget_document(page);
        self.classic_scrollbars.remove(&page);
        self.timeline_scroll.remove(&page);
        self.pointer.remove(&page);
        self.focused_scroll_group.remove(&page);
        self.cv_selection_changed.remove(&page);
        self.scroll_directions.remove(&page);
        self.snapped.remove(&page);
        self.scroll_targets.remove(&page);
        self.stuck.remove(&page);
        if self.live_fb.as_ref().is_some_and(|fb| fb.page == page) {
            self.live_fb = None;
        }
        // Auto-trim transient raster buffers and CPU renderers when all pages
        // on this thread have closed so RSS does not ratchet across sequential
        // tests/contexts.
        if self.mirrors.is_empty() {
            self.scratch_rgba = Vec::new();
            self.dirty_rgba = Vec::new();
            self.cached_fb = None;
            if self.live_fb.is_none() {
                self.cpu_dirty = None;
            }
            self.cpu = None;
            self.cpu_threaded = None;
            self.cpu_dirty = None;
        }
    }

    fn invalidate_fb(&mut self, page: u64) {
        // Whatever invalidates the framebuffer, the fast changes judged since the last paint
        // no longer describe the document (`sync_dom_fast` records its own after this).
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.pending_tile = mirror::PendingTile::Poisoned;
        }
        if self.cached_fb.as_ref().is_some_and(|fb| fb.page == page) {
            self.cached_fb = None;
        }
        if self.live_fb.as_ref().is_some_and(|fb| fb.page == page) {
            self.live_fb = None;
        }
    }

    /// Drops transient framebuffer and scratch caches when the render thread
    /// goes idle so idle pages release their ~4–7 MB buffers without hurting
    /// active capture latency.
    pub fn trim_idle_caches(&mut self) {
        self.live_fb = None;
        self.cached_fb = None;
        self.scratch_rgba = Vec::new();
        self.dirty_rgba = Vec::new();
        self.cpu_dirty = None;
    }

    /// Drops the persistent document of a page that lives on: its next sync builds it again (a
    /// sub-resource arrived, a sync panicked). The page's scroll offsets stay, for that document.
    pub fn forget_document(&mut self, page: u64) {
        self.invalidate_fb(page);
        self.mirrors.remove(&page);
        self.animations.remove(&page);
        self.pending_interaction.remove(&page);
        if let Some(scroll) = self.timeline_scroll.get_mut(&page) {
            scroll.applied = false;
        }
    }

    /// Samples `frame` into `page`'s persistent document at its next sync or
    /// render (made now if the document exists): the animated values of every
    /// animated element, keyed as the page's tree. Elements left out lose
    /// theirs.
    pub fn set_animations(&mut self, page: u64, frame: Arc<AnimationFrame>) {
        // An empty frame over a document with no animated values (and none pending) changes
        // nothing (`apply_animations` returns at once): the framebuffer stays what it was, as
        // does the dirty tile's bookkeeping. Every sync of a page brings such a frame.
        if frame.is_empty()
            && self.animations.get(&page).is_none()
            && self.mirrors.get(&page).is_some_and(|m| !m.doc.has_sampled_animations())
        {
            return;
        }
        self.invalidate_fb(page);
        self.animations.insert(page, frame);
    }

    /// Hands `page`'s pending animated values to its document, which restyles
    /// the elements whose values changed at its next resolve.
    /// The page's scroll offsets for its scroll-driven animations (`BaseDocument::set_timeline_scroll`),
    /// applied at its next sync or render.
    /// pyro: the column boxes of the multi-column container `key` (its border box's coordinates:
    /// x, y, width, height), spanners left out; empty for any other element.
    pub fn column_boxes(&self, page: u64, key: u64) -> Vec<[f64; 4]> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        let Some(id) = m.node(key) else { return Vec::new() };
        m.doc
            .get_node(id)
            .and_then(|node| node.columns_with_axes())
            .map(|(columns, axes)| {
                columns
                    .fragments
                    .iter()
                    .filter(|f| !f.spanner)
                    .map(|f| {
                        let r = axes.transform_rect_bbox(kurbo::Rect::new(
                            f.x as f64,
                            f.top as f64,
                            (f.x + f.width) as f64,
                            (f.top + f.height) as f64,
                        ));
                        [r.x0, r.y0, r.width(), r.height()]
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// pyro: the keys of the page's scroll containers that snap mandatorily
    /// (blitz-dom `BaseDocument::mandatory_snap_containers`).
    pub fn mandatory_snap_containers(&self, page: u64) -> Vec<u64> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc.mandatory_snap_containers().into_iter().filter_map(|id| m.key_of(id)).collect()
    }

    /// pyro: the keys of the page's elements styled `scroll-initial-target: nearest`, in tree order
    /// (blitz-dom `BaseDocument::initial_scroll_targets`).
    pub fn initial_scroll_targets(&self, page: u64) -> Vec<u64> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc.initial_scroll_targets().into_iter().filter_map(|id| m.key_of(id)).collect()
    }

    /// pyro: the target of the scroll marker at the document point (`x`, `y`) of `page`: its
    /// element's key, or its multi-column container's and the column's index.
    pub fn scroll_marker_at(&mut self, page: u64, x: f64, y: f64) -> Option<(u64, Option<u32>)> {
        self.at_page_scroll(page, |m| {
            let (id, column) = m.doc.scroll_marker_at(x as f32, y as f32)?;
            Some((m.key_of(id)?, column))
        })?
    }

    /// pyro: the key of the originating element of the `::scroll-button()` that the painted hit
    /// test finds at the document point (`x`, `y`) of `page` (blitz-dom
    /// `BaseDocument::scroll_button_owner_at`), what a hit test there answers.
    pub fn scroll_button_owner_at(&mut self, page: u64, x: f64, y: f64) -> Option<u64> {
        self.at_page_scroll(page, |m| {
            let origin = m.doc.scroll_button_owner_at(x as f32, y as f32)?;
            m.key_of(origin)
        })?
    }

    /// pyro: the key of the originating element of an `::interest-button` at document point
    /// `(x, y)` (so indexed hit testing finds it even outside its originator's box).
    pub fn interest_button_owner_at(&self, page: u64, x: f64, y: f64) -> Option<u64> {
        use style::computed_values::{pointer_events::T as PointerEvents, visibility::T as Visibility};
        let m = self.mirrors.get(&page)?;
        let special = m.hit_special_nodes();
        if special.2.is_empty() {
            return None;
        }
        let g = &m.geometry;
        let mut hit = None;
        for &id in &special.2 {
            let Some(node) = m.doc.get_node(id) else { continue };
            let Some(ib) = node.interest_button() else { continue };
            let Some(ib_node) = m.doc.get_node(ib) else { continue };
            let ib_visible = !ib_node.hidden_by_anchor()
                && !geometry::hidden_by_clamp(&m.doc, ib)
                && ib_node.primary_styles().is_some_and(|s| {
                    !s.clone_display().is_none()
                        && s.clone_visibility() == Visibility::Visible
                        && s.clone_pointer_events() != PointerEvents::None
                });
            if ib_visible {
                if let Some(b) = g.element_box(&m.doc, ib) {
                    if (b.width > 0.0 || b.height > 0.0)
                        && x >= b.x
                        && x < b.x + b.width
                        && y >= b.y
                        && y < b.y + b.height
                    {
                        if let Some(key) = m.key_of(id) {
                            hit = Some(key);
                        }
                    }
                }
            }
        }
        hit
    }

    /// pyro: the key of the nearest DOM element owning an outside `::marker` box at document point
    /// `(x, y)` (CSS Pseudo-Elements 4 § 3.2; WPT cssom-view `elementFromPoint-list-001`,
    /// css-pseudo `marker-hit-testing`).
    pub fn list_marker_owner_at(&self, page: u64, x: f64, y: f64) -> Option<u64> {
        let m = self.mirrors.get(&page)?;
        let special = m.hit_special_nodes();
        let markers = &special.3;
        if markers.is_empty() {
            return None;
        }
        let hi = markers.partition_point(|b| b.y0 <= y);
        let mut hit: Option<(u32, u64)> = None;
        for b in markers[..hi].iter().rev() {
            if b.prefix_max_y1 <= y {
                break;
            }
            if y < b.y1 && x >= b.x0 && x < b.x1 {
                if hit.is_none_or(|(ord, _)| b.order > ord) {
                    hit = Some((b.order, b.key));
                }
            }
        }
        hit.map(|(_, key)| key)
    }

    /// pyro: the `::scroll-button()` of the element `owner` that the painted hit test finds at the
    /// client point (`x`, `y`) of `page` (as [`Self::generated_hit`]): the physical direction it
    /// scrolls and whether it is enabled (blitz-dom `BaseDocument::scroll_button_hit`).
    pub fn scroll_button_hit(&mut self, page: u64, owner: u64, x: f64, y: f64) -> Option<((i8, i8), bool)> {
        self.at_page_scroll(page, |mirror| {
            let owner = mirror.node(owner)?;
            let scroll = mirror.doc.viewport_scroll();
            mirror.doc.scroll_button_hit(owner, (x + scroll.x) as f32, (y + scroll.y) as f32)
        })?
    }

    /// pyro: runs `f` on `page`'s mirror at the page's scroll positions as last told
    /// ([`Self::set_timeline_scroll`]: the elements it lists, the others it scrolled before at the
    /// origin, and the viewport's) instead of those of its last capture, which the document keeps
    /// between captures, then puts those back. A hit test between captures (a click after a
    /// script or button scroll) is where the page is, and a button's enabled state is that of
    /// its scroller's current offset.
    /// Nothing runs on a page without scroll pseudo-elements (`None`).
    fn at_page_scroll<R>(&mut self, page: u64, f: impl FnOnce(&mut mirror::Mirror) -> R) -> Option<R> {
        if !self.mirrors.get(&page)?.doc.uses_scroll_markers() {
            return None;
        }
        self.unforce_hidden_contents(page);
        let scroll = self.timeline_scroll.get(&page).map(|s| (s.elements.clone(), s.viewport));
        let m = self.mirrors.get_mut(&page)?;
        let Some((elements, viewport)) = scroll else { return Some(f(m)) };
        let now: Vec<(blitz_dom::NodeId, (f64, f64))> =
            elements.iter().filter_map(|&(key, offset)| Some((m.node(key)?, offset))).collect();
        let ids: Vec<blitz_dom::NodeId> = m.scrolled_nodes().iter().copied().chain(now.iter().map(|&(id, _)| id)).collect();
        let mut saved: Vec<(blitz_dom::NodeId, blitz_dom::Point<f64>)> = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            let Some(node) = m.doc.get_node_mut(id) else { continue };
            let (x, y) = now.iter().find(|&&(n, _)| n == id).map_or((0.0, 0.0), |&(_, offset)| offset);
            let offset = blitz_dom::Point { x, y };
            // (Only changed offsets are written: a write bumps the geometry generation.)
            if *node.scroll_offset() != offset {
                saved.push((id, *node.scroll_offset()));
                *node.scroll_offset_mut() = offset;
            }
        }
        let old_viewport = m.doc.viewport_scroll();
        let viewport = blitz_dom::Point { x: viewport.0, y: viewport.1 };
        if old_viewport != viewport {
            m.doc.set_viewport_scroll(viewport);
        }
        let result = f(m);
        if old_viewport != viewport {
            m.doc.set_viewport_scroll(old_viewport);
        }
        for (id, offset) in saved.into_iter().rev() {
            if let Some(node) = m.doc.get_node_mut(id) {
                *node.scroll_offset_mut() = offset;
            }
        }
        Some(result)
    }

    /// pyro: whether an element of the page's document was ever styled with a `scroll-snap-type`.
    pub fn uses_scroll_snap(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.uses_scroll_snap())
    }

    /// pyro: whether an element of the page's document was ever styled
    /// `scroll-initial-target: nearest`.
    pub fn uses_scroll_initial_target(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.uses_scroll_initial_target())
    }

    /// pyro: whether the page's document has scroll markers or buttons (their states follow the
    /// scroll offsets).
    pub fn uses_scroll_markers(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.uses_scroll_markers())
    }

    pub fn geometry_generation(&self, page: u64) -> u64 {
        self.mirrors.get(&page).map_or(0, |m| m.doc.root_node().tree().geometry_generation())
    }

    pub fn hit_generation(&self, page: u64) -> u64 {
        self.mirrors.get(&page).map_or(0, |m| m.doc.root_node().tree().hit_generation())
    }

    pub fn has_pending_screen_restore(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.pending_screen_viewport.is_some())
    }

    /// pyro: the pointer's client position on `page` (`None`: it left): whether the scroll
    /// pseudo-element boxes it is over may change with it, which the caller syncs for.
    pub fn set_pointer(&mut self, page: u64, point: Option<(f64, f64)>) -> bool {
        let old = match point {
            Some(point) => self.pointer.insert(page, point),
            None => self.pointer.remove(&page),
        };
        old != point && self.uses_scroll_markers(page)
    }

    /// pyro: the scroll container (by key) of `page` whose marker group has the focus, and whether
    /// the focus ring shows (`None`: no marker has the focus), for `:focus` on the active marker;
    /// applied at the next interaction sync.
    pub fn set_focused_scroll_group(&mut self, page: u64, group: Option<(u64, bool)>) {
        match group {
            Some(group) => self.focused_scroll_group.insert(page, group),
            None => self.focused_scroll_group.remove(&page),
        };
    }

    /// pyro: the key of the scroll container whose marker group holds the marker the painted hit
    /// test finds at the document point (`x`, `y`) of `page`.
    pub fn scroll_marker_group_at(&mut self, page: u64, x: f64, y: f64) -> Option<u64> {
        self.at_page_scroll(page, |m| {
            let owner = m.doc.scroll_marker_group_at(x as f32, y as f32)?;
            m.key_of(owner)
        })?
    }

    /// pyro: the targets (element key, and column index of a multi-column container) of the markers
    /// of the group of the scroll container `owner` of `page`, and the index of the active one.
    pub fn scroll_marker_group_targets(&self, page: u64, owner: u64) -> Option<(Vec<Option<(u64, Option<u32>)>>, Option<usize>)> {
        let m = self.mirrors.get(&page)?;
        let (targets, active) = m.doc.scroll_marker_group_targets(m.node(owner)?)?;
        Some((targets.into_iter().map(|t| t.and_then(|(id, column)| Some((m.key_of(id)?, column)))).collect(), active))
    }

    /// pyro: the `::scroll-marker` boxes of `owner`'s group that have `scroll-snap-align` set:
    /// `(target_key, [x, y, width, height], fixed, align, always)`.
    pub fn scroll_marker_snap_areas(&self, page: u64, owner: u64) -> Vec<(u64, [f64; 4], bool, String, bool)> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        let Some(owner_id) = m.node(owner) else { return Vec::new() };
        m.doc
            .scroll_marker_snap_areas(owner_id)
            .into_iter()
            .filter_map(|(marker, target, align, always)| {
                let target_key = m.key_of(target)?;
                let b = m.geometry.element_box(&m.doc, marker)?;
                Some((target_key, [b.x, b.y, b.width, b.height], b.fixed, align, always))
            })
            .collect()
    }

    /// pyro: the `scroll-target-group: auto` links of `page` that currently match `:target-current`
    /// (bit 0), `:target-before` (bit 1), or `:target-after` (bit 2).
    pub fn scroll_target_states(&self, page: u64) -> Vec<(u64, u8)> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc
            .scroll_target_states()
            .into_iter()
            .filter_map(|(id, bits)| Some((m.key_of(id)?, bits)))
            .collect()
    }

    pub fn set_timeline_scroll(&mut self, page: u64, elements: Vec<(u64, (f64, f64))>, viewport: (f64, f64)) -> bool {
        // A document that exists takes them now: the animated values of the next sync are computed
        // (from its scroll timelines) before that sync applies anything.
        let mut all_present = false;
        let invalidated = self.mirrors.get_mut(&page).is_some_and(|m| {
            let mut resolved = 0usize;
            let map = elements
                .iter()
                .filter_map(|&(key, o)| {
                    let id = m.node(key)?;
                    resolved += 1;
                    Some((id, o))
                })
                .collect();
            all_present = resolved == elements.len();
            m.doc.set_timeline_scroll(map, viewport)
        });
        // (Applied again at the next sync when the document didn't exist or lacked a scrolled element.)
        self.timeline_scroll.insert(page, TimelineScroll { elements, viewport, applied: all_present });
        invalidated
    }

    /// pyro: the direction of each scroll container's last scroll on each axis (by key, -1
    /// towards the start, 1 towards the end; `u64::MAX`: the viewport), which
    /// `scroll-state(scrolled)` follows. Whether the document's styles are stale now.
    pub fn set_scroll_directions(&mut self, page: u64, directions: Vec<(u64, (i8, i8))>) -> bool {
        let changed = self.mirrors.get_mut(&page).is_some_and(|m| {
            if directions.iter().any(|&(k, _)| k != u64::MAX && m.node(k).is_none()) {
                m.scroll_meta_dirty = true;
            }
            m.set_scroll_directions(&directions)
        });
        self.scroll_directions.insert(page, directions);
        changed
    }

    /// pyro: the elements that are a scroll container's snap target now (by key, with the axes
    /// (x, y) they are snapped on), which `scroll-state(snapped)` follows. Whether the
    /// document's styles are stale now.
    pub fn set_snapped(&mut self, page: u64, snapped: Vec<(u64, (bool, bool))>) -> bool {
        let changed = self.mirrors.get_mut(&page).is_some_and(|m| {
            if snapped.iter().any(|&(k, _)| m.node(k).is_none()) {
                m.scroll_meta_dirty = true;
            }
            m.set_snapped(&snapped)
        });
        self.snapped.insert(page, snapped);
        changed
    }

    /// pyro: the scroll targets of the page now (by key: each scroll container's, the viewport's
    /// under `u64::MAX`, and its target's), which scroll marker selection follows. Whether the
    /// document's styles are stale now.
    pub fn set_scroll_targets(&mut self, page: u64, targets: Vec<(u64, u64)>) -> bool {
        let changed = self.mirrors.get_mut(&page).is_some_and(|m| {
            if targets.iter().any(|&(s, t)| (s != u64::MAX && m.node(s).is_none()) || m.node(t).is_none()) {
                m.scroll_meta_dirty = true;
            }
            m.set_scroll_targets(&targets)
        });
        self.scroll_targets.insert(page, targets);
        changed
    }

    /// pyro: the sticky boxes of the page held at an edge by their insets now (by key, with the
    /// edges: bit 0 top, 1 right, 2 bottom, 3 left), which `scroll-state(stuck)` follows. Whether
    /// the document's styles are stale now.
    pub fn set_stuck(&mut self, page: u64, stuck: Vec<(u64, u8)>) -> bool {
        let changed = self.mirrors.get_mut(&page).is_some_and(|m| {
            if stuck.iter().any(|&(k, _)| m.node(k).is_none()) {
                m.scroll_meta_dirty = true;
            }
            m.set_stuck(&stuck)
        });
        self.stuck.insert(page, stuck);
        changed
    }

    /// pyro: whether a container of the page's document was queried for `scroll-state()`.
    pub fn uses_scroll_state(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.uses_scroll_state())
    }

    fn apply_animations(&mut self, page: u64) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            if m.scroll_meta_dirty {
                if let Some(directions) = self.scroll_directions.get(&page) {
                    m.set_scroll_directions(directions);
                }
                if let Some(snapped) = self.snapped.get(&page) {
                    m.set_snapped(snapped);
                }
                if let Some(stuck) = self.stuck.get(&page) {
                    m.set_stuck(stuck);
                }
                if let Some(targets) = self.scroll_targets.get(&page) {
                    m.set_scroll_targets(targets);
                }
                m.scroll_meta_dirty = false;
            }
        }
        if let (Some(m), Some(scroll)) = (self.mirrors.get_mut(&page), self.timeline_scroll.get_mut(&page)) {
            if !scroll.applied {
                let map = scroll.elements.iter().filter_map(|&(key, o)| Some((m.node(key)?, o))).collect();
                m.doc.set_timeline_scroll(map, scroll.viewport);
                scroll.applied = true;
            }
        }
        let Some(m) = self.mirrors.get_mut(&page) else { return };
        let Some(frame) = self.animations.remove(&page) else { return };
        if frame.is_empty() && !m.doc.has_sampled_animations() {
            return;
        }
        let effects = frame.iter().filter_map(|(key, effects)| Some((m.node(*key)?, effects.clone()))).collect();
        m.doc.set_sampled_animations(effects);
    }

    /// Pages with a persistent document.
    pub fn mirrored_pages(&self) -> usize {
        self.mirrors.len()
    }

    /// Every box of `page`'s persistent document, one line each (diagnostics).
    #[doc(hidden)]
    pub fn mirrored_layout(&self, page: u64) -> Vec<String> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        let mut out = Vec::new();
        // (A page can remove its document element: nothing is laid out then.)
        let mut stack: Vec<_> = m.doc.try_root_element().map(|root| (root.id, 0usize)).into_iter().collect();
        while let Some((id, depth)) = stack.pop() {
            let node = m.doc.get_node(id).expect("node");
            let line = match node.element_data() {
                Some(e) => {
                    let l = node.final_layout();
                    let class = e.attr(blitz_dom::local_name!("class")).unwrap_or("");
                    let (x, y, w, h) = (l.location.x, l.location.y, l.size.width, l.size.height);
                    format!("<{} {class:?}> {x:.1},{y:.1} {w:.1}x{h:.1}", e.name.local)
                }
                None => format!("{:?}", node.text_content().chars().take(20).collect::<String>()),
            };
            out.push(format!("{}{line}", " ".repeat(depth)));
            for &c in node.children.iter().rev() {
                stack.push((c, depth + 1));
            }
        }
        out
    }

    /// pyro: the image URLs `page`'s persistent document references now
    /// (`BaseDocument::referenced_image_urls`); `None` when it has none.
    pub fn referenced_image_urls(&self, page: u64) -> Option<std::collections::HashSet<String>> {
        self.mirrors.get(&page).map(|m| m.doc.referenced_image_urls())
    }

    /// pyro: the image requests (URL and options) `page`'s persistent document references now.
    pub fn referenced_images(&self, page: u64) -> Option<Vec<(String, FetchOptions)>> {
        self.mirrors.get(&page).map(|m| m.doc.referenced_images())
    }

    /// pyro: `(image_owners_version, stylesheet_generation)` of `page`'s persistent document.
    #[inline]
    pub fn image_owners_stamp(&self, page: u64) -> Option<(u64, u64)> {
        self.mirrors.get(&page).map(|m| m.doc.image_owners_stamp())
    }

    /// [`Self::referenced_images`] without the `<img>` elements' own: those the document's image
    /// loader tracks, which a lazy one does not delay `load` for.
    pub fn referenced_non_element_images(&self, page: u64) -> Option<Vec<(String, FetchOptions)>> {
        self.mirrors.get(&page).map(|m| m.doc.referenced_images_with(false))
    }

    /// The markup of `page`'s persistent document (tests, diagnostics).
    #[doc(hidden)]
    pub fn mirrored_html(&self, page: u64) -> Option<String> {
        self.mirrors.get(&page).map(|m| m.doc.try_root_element().map(|root| root.outer_html()).unwrap_or_default())
    }

    fn config(&mut self, snap: &Snapshot, provider: Arc<dyn blitz_traits::net::NetProvider>, style_only: bool) -> DocumentConfig {
        let font_ctx = if style_only { self.style_only_fonts() } else { self.ensure_fonts() };
        let mut config = DocumentConfig {
            raster_budget: snap.raster_budget.clone(),
            base_url: Some(snap.base_url.clone()),
            document_url: snap.document_url.clone(),
            net_provider: Some(provider),
            viewport: Some(viewport_of(snap)),
            media_environment: snap.media_environment,
            font_ctx: Some(font_ctx),
            style_threading: StyleThreading::Sequential,
            media_type: Some(media_type(snap.print)),
            line_break_override: self.hyphen_digit_breaks.then_some(parley::HYPHEN_DIGIT_LINE_BREAK_OVERRIDE),
            xml_document: snap.xml_document,
            quirks_mode: snap.quirks_mode,
            line_height_quirk: snap.quirks_mode || snap.limited_quirks_mode,
            frame_margin_width: snap.frame_margin_width,
            frame_margin_height: snap.frame_margin_height,
            content_language: snap.content_language.clone(),
            html_parser_provider: Some(Arc::new(SvgImageParser)),
            frames: snap.frames.clone(),
            ..DocumentConfig::default()
        };
        // Documents are resolved at time 0: a CSS transition or animation
        // would stay at its first frame (a drawer sliding in stays off
        // screen). Layout queries, screenshots and PDFs take the end state.
        config.ua_stylesheets.push(NO_TRANSITIONS.clone());
        config.ua_stylesheets.push(FILE_INPUT.clone());
        if !config.xml_document {
            config.ua_stylesheets.push(HTML_ONLY.clone());
            if snap.iso_8859_8 {
                config.ua_stylesheets.push(ISO_8859_8_BIDI.clone());
            }
        }
        config
    }

    /// Whether `page` currently has a persistent Blitz mirror.
    #[inline]
    /// Forgets that `page`'s live framebuffer (on the render thread, not this one) holds its last
    /// viewport paint: the next [`Self::try_paint_live_viewport_dirty`] declines, and a full paint
    /// refills it. For when the render thread dropped it (idle) or another job replaced it.
    pub fn clear_live_fb_meta(&mut self, page: u64) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.live_fb_meta = None;
            m.pending_tile = mirror::PendingTile::Poisoned;
        }
    }

    pub fn has_mirror(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some()
    }

    /// Updates `sheets` on `page`'s mirror and network bridge (used after direct build).
    pub fn set_mirror_sheets(&mut self, page: u64, sheets: HashMap<String, String>) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.bridge.set_sheets(sheets.clone());
            m.sheets = sheets;
        }
    }

    /// Overrides whether `page` lays out with classic scrollbar gutters (`None` uses the process default).
    pub fn set_page_classic_scrollbars(&mut self, page: u64, classic: Option<bool>) {
        self.classic_scrollbars.insert(page, classic);
    }

    fn effective_classic_scrollbars(&self, page: u64) -> bool {
        self.classic_scrollbars.get(&page).copied().flatten().unwrap_or_else(default_classic_scrollbars)
    }

    fn mirror_with_visit(
        &mut self,
        snap: &Snapshot,
        live: &Live,
        fetcher: &Arc<dyn Fetcher>,
        style_only: bool,
        mut visit_fn: Option<&mut dyn FnMut(&mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)) -> HashMap<String, String>>,
    ) -> MirrorStats {
        let classic = self.effective_classic_scrollbars(live.page);
        let mut key = viewport_key(snap);
        key.7 = classic;
        let reason = match self.mirrors.get_mut(&live.page) {
            None => Some(Rebuild::First),
            Some(m)
                if m.scope != snap.resource_scope
                    || m.base_url != snap.base_url
                    || m.document_url != snap.document_url
                    || m.facts.0 != snap.xml_document
                    || m.facts.1 != snap.content_language
                    || m.facts.2 != snap.quirks_mode
                    || m.facts.3 != (snap.quirks_mode || snap.limited_quirks_mode)
                    || m.facts.4 != (!snap.xml_document && snap.iso_8859_8)
                    || m.charset != snap.charset
                    || m.doc.tree().frame_margin_width != snap.frame_margin_width
                    || m.doc.tree().frame_margin_height != snap.frame_margin_height
                    || m.doc.line_break_override().is_some() != self.hyphen_digit_breaks =>
            {
                Some(Rebuild::Document)
            }
            Some(m) => {
                m.bridge.retarget(snap, fetcher.clone());
                if m.viewport != key {
                    m.doc.set_viewport(viewport_of(snap));
                    m.doc.set_media_environment(snap.media_environment);
                    m.doc.set_media_type(media_type(snap.print));
                    m.doc.set_classic_scrollbars(classic);
                    m.viewport = key;
                }
                m.doc.set_navigation_urls(navigation_urls_of(&snap.navigation_urls));
                m.doc.set_frame_table(snap.frames.clone());
                let res = match (&snap.delta, visit_fn.as_deref_mut()) {
                    (Some(ops), _) => m.apply_delta(ops),
                    (None, Some(vf)) => m.apply_from_visit(vf),
                    (None, None) => m.apply(&live.tree, &snap.sheets),
                };
                match res {
                    Ok(mutations) => {
                        if let (Some(m), Some(placeholders)) =
                            (self.mirrors.get_mut(&live.page), self.canvas_placeholders.get(&live.page))
                        {
                            m.apply_canvas_placeholders(placeholders);
                        }
                        return MirrorStats { rebuilt: None, mutations, pages: self.mirrors.len() as u32 };
                    }
                    Err(reason) => Some(reason),
                }
            }
        };
        self.mirrors.remove(&live.page);
        // (The document built now has no scroll offsets yet: `apply_animations` hands them over.)
        if let Some(scroll) = self.timeline_scroll.get_mut(&live.page) {
            scroll.applied = false;
        }
        let bridge = net::Bridge::new_with_defer(snap, fetcher.clone(), net::new_cache(), self.defer_failed_subresources);
        let config = self.config(snap, bridge.provider(), style_only);
        let mutations = live.tree.nodes.len() as u32;
        let built = match visit_fn {
            Some(vf) => mirror::Mirror::build_from_visit(
                vf,
                config,
                bridge,
                snap.resource_scope.clone(),
                snap.sheets.clone(),
                key,
                snap.charset.clone(),
            ),
            None => mirror::Mirror::build(
                live.tree.clone(),
                config,
                bridge,
                snap.resource_scope.clone(),
                snap.sheets.clone(),
                key,
                snap.charset.clone(),
            ),
        };
        match built {
            Ok(mut m) => {
                m.doc.set_classic_scrollbars(classic);
                m.doc.set_navigation_urls(navigation_urls_of(&snap.navigation_urls));
                m.has_system_fonts = !style_only;
                if let Some(placeholders) = self.canvas_placeholders.get(&live.page) {
                    m.apply_canvas_placeholders(placeholders);
                }
                let count = m.doc.tree().len() as u32;
                self.mirrors.insert(live.page, m);
                MirrorStats { rebuilt: reason, mutations: if mutations > 0 { mutations } else { count }, pages: self.mirrors.len() as u32 }
            }
            Err(e) => MirrorStats { rebuilt: Some(e), mutations: 0, pages: self.mirrors.len() as u32 },
        }
    }

    /// Stage 1: the document styled and laid out, sub-resources settled.
    /// Returns it with the node [`Live::clip`] (or [`CLIP_ATTRIBUTE`]) names.
    /// With `selection`, a live document paints [`Snapshot::selection`] until
    /// it is prepared without (a paint takes it off again).
    fn prepare<'a>(
        &'a mut self,
        snap: &Snapshot,
        fetcher: &Arc<dyn Fetcher>,
        fresh: &'a mut Option<(blitz_dom::BaseDocument, net::Bridge)>,
        timings: &mut Timings,
        selection: bool,
    ) -> Result<(&'a mut blitz_dom::BaseDocument, Option<blitz_dom::NodeId>, Vec<transition_frame::Resolved>), RenderError> {
        self.prepare_inner(snap, fetcher, fresh, timings, selection, false)
    }

    fn prepare_inner<'a>(
        &'a mut self,
        snap: &Snapshot,
        fetcher: &Arc<dyn Fetcher>,
        fresh: &'a mut Option<(blitz_dom::BaseDocument, net::Bridge)>,
        timings: &mut Timings,
        selection: bool,
        style_only: bool,
    ) -> Result<(&'a mut blitz_dom::BaseDocument, Option<blitz_dom::NodeId>, Vec<transition_frame::Resolved>), RenderError> {
        self.prepare_with_visit(snap, fetcher, fresh, timings, selection, style_only, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_with_visit<'a>(
        &'a mut self,
        snap: &Snapshot,
        fetcher: &Arc<dyn Fetcher>,
        fresh: &'a mut Option<(blitz_dom::BaseDocument, net::Bridge)>,
        timings: &mut Timings,
        selection: bool,
        style_only: bool,
        visit_fn: Option<&mut dyn FnMut(&mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)) -> HashMap<String, String>>,
    ) -> Result<(&'a mut blitz_dom::BaseDocument, Option<blitz_dom::NodeId>, Vec<transition_frame::Resolved>), RenderError> {
        let started = Instant::now();
        // The focused text control's selection, set once laid out (its editor is made then).
        let mut control = None;
        let mut transitions = Vec::new();
        let mut pseudo_scrolls: Vec<(blitz_dom::NodeId, u8, (f64, f64))> = Vec::new();
        let mut pseudo_paint_worklets: Vec<(blitz_dom::NodeId, u8, blitz_dom::PaintWorkletSlot, Arc<blitz_dom::node::RasterImageData>)> = Vec::new();
        let mut video_cue_nodes: Vec<(blitz_dom::NodeId, &str)> = Vec::new();
        if !snap.video_cues.is_empty() || !snap.frame_video_cues.is_empty() {
            let _ = self.ensure_fonts();
        }
        let (doc, bridge, clip, interest_anchors) = match &snap.live {
            Some(live) => {
                if let Some(m) = self.mirrors.get_mut(&live.page) {
                    restore_screen_viewport(m);
                }
                let stats = self.mirror_with_visit(snap, live, fetcher, style_only, visit_fn);
                if !style_only {
                    self.ensure_mirror_fonts(live.page);
                }
                timings.mirror = Some(stats);
                if stats.mutations > 0 {
                    if let Some(m) = self.mirrors.get_mut(&live.page) {
                        m.scroll_meta_dirty = true;
                    }
                    if let Some(scroll) = self.timeline_scroll.get_mut(&live.page) {
                        scroll.applied = false;
                    }
                }
                if let Some(offsets) = &snap.element_scroll {
                    self.timeline_scroll.insert(
                        live.page,
                        TimelineScroll { elements: offsets.clone(), viewport: (snap.scroll_x, snap.scroll_y), applied: false },
                    );
                }
                if let Some(frame) = &snap.animations {
                    self.animations.insert(live.page, frame.clone());
                }
                self.apply_animations(live.page);
                if style_only
                    && self
                        .mirrors
                        .get(&live.page)
                        .is_some_and(|m| m.doc.has_scroll_driven_animations() || m.doc.uses_scroll_markers())
                {
                    self.ensure_mirror_fonts(live.page);
                }
                if let Some(m) = self.mirrors.get_mut(&live.page) {
                    m.doc.set_frame_animations(snap.frame_animations.iter().cloned().collect());
                    m.doc.set_frame_layout_worklets(snap.frame_layout_worklets.iter().cloned().collect());
                    // pyro: the `content-visibility: auto` state the layout engine determined (which
                    // contents it skips, the remembered sizes), so this document paints what the page's
                    // queries saw.
                    if let Some(state) = &snap.content_visibility {
                        let state = state.iter().filter_map(|&(key, skipped, size)| Some((m.node(key)?, skipped, size))).collect();
                        m.doc.set_content_visibility_state(state);
                    }
                }
                let mut images = mirror::take_svg_image_hrefs();
                if let Some(m) = self.mirrors.get_mut(&live.page) {
                    if !m.pending_svg_images.is_empty() {
                        images.extend(std::mem::take(&mut m.pending_svg_images));
                    }
                    if !images.is_empty() {
                        m.pending_svg_images = svg_use::resolve_images(
                            &mut m.doc,
                            images,
                            &snap.base_url,
                            &snap.resource_scope,
                            &mut self.svg_images,
                            fetcher,
                            self.fetch_timeout,
                        );
                    }
                }
                let mut hrefs = mirror::take_sprite_hrefs();
                if let Some(m) = self.mirrors.get_mut(&live.page) {
                    if !m.pending_sprites.is_empty() {
                        hrefs.extend(std::mem::take(&mut m.pending_sprites));
                    }
                    if !hrefs.is_empty() {
                        m.pending_sprites = svg_use::resolve_sprites(
                            &mut m.doc,
                            hrefs,
                            &snap.base_url,
                            &snap.resource_scope,
                            &mut self.sprites,
                            fetcher,
                            self.fetch_timeout,
                        );
                    }
                }
                if let Some(states) = self.pending_interaction.remove(&live.page) {
                    self.apply_interaction_to_mirror(live.page, states);
                } else if let Some((hovered, focused)) = live.interaction {
                    if let Some(m) = self.mirrors.get_mut(&live.page) {
                        m.doc.set_focus_ring(snap.focus_visible);
                        m.doc.set_active_to(snap.active.and_then(|k| m.node(k)));
                    }
                    // Restyled and laid out by the settle below.
                    self.mark_interaction(live.page, hovered, focused);
                }
                match self.mirrors.get_mut(&live.page) {
                    Some(m) => {
                        m.doc.set_vertical_scroll_disabled(snap.vertical_scroll_disabled);
                        m.doc.set_navigation_urls(navigation_urls_of(&snap.navigation_urls));
                        if let Some(offsets) = &snap.element_scroll {
                            m.set_element_scroll(offsets);
                            // pyro: a `::before` / `::after` box may be made anew by the settle
                            // below: its offset is given again after it.
                            pseudo_scrolls = offsets
                                .iter()
                                .filter(|(key, _)| key >> 62 != 0)
                                .filter_map(|&(key, o)| Some((m.node(key & !(3 << 62))?, (key >> 62) as u8, o)))
                                .collect();
                        }
                        if let Some(offsets) = &snap.sticky_offsets {
                            m.set_sticky_offsets(offsets);
                        }
                        if let Some(targets) = &snap.scroll_targets {
                            m.set_scroll_targets(targets);
                        }
                        m.set_canvases(&snap.canvases);
                        m.set_paint_worklets(&snap.paint_worklets);
                        m.set_layout_worklets(&snap.layout_worklets);
                        // pyro: `::before` / `::after` / `::first-letter` boxes may be created
                        // anew by the settle below; install their paint worklet images again after.
                        for img in &snap.paint_worklets {
                            let tag = (img.key >> 62) as u8;
                            if tag == 0 || img.rgba.len() != img.width as usize * img.height as usize * 4 {
                                continue;
                            }
                            let Some(owner) = m.node(img.key & !(3 << 62)) else { continue };
                            let slot = match img.slot {
                                pyro_dom::geometry::PaintWorkletSlot::Background(i) => blitz_dom::PaintWorkletSlot::Background(i),
                                pyro_dom::geometry::PaintWorkletSlot::BorderImage => blitz_dom::PaintWorkletSlot::BorderImage,
                                pyro_dom::geometry::PaintWorkletSlot::Mask(i) => blitz_dom::PaintWorkletSlot::Mask(i),
                            };
                            let raster = Arc::new(blitz_dom::node::RasterImageData::new(img.width, img.height, img.rgba.clone()));
                            pseudo_paint_worklets.push((owner, tag, slot, raster));
                        }
                        m.set_popover_anchors(&snap.popover_anchors);
                        m.set_canvas_drawn_transforms(&snap.canvas_drawn_transforms);
                        // The selection's text nodes, both in the document.
                        let selection_paint = selection;
                        let selection = snap.selection.filter(|_| selection).and_then(|s| {
                            Some(blitz_dom::DomSelection {
                                start: (m.node(s.start.0)?, s.start.1 as usize),
                                end: (m.node(s.end.0)?, s.end.1 as usize),
                            })
                        });
                        m.doc.set_dom_selection(selection);
                        let replaced = snap
                            .selected_replaced
                            .iter()
                            .filter(|_| selection_paint)
                            .filter_map(|&key| m.node(key))
                            .collect();
                        m.doc.set_selected_replaced(replaced);
                        let caret = snap
                            .caret
                            .filter(|_| selection_paint)
                            .and_then(|(key, offset)| Some((m.node(key)?, offset as usize)));
                        m.doc.set_dom_caret(caret);
                        let target = snap.url_target.and_then(|key| m.node(key));
                        m.doc.set_url_target(target);
                        m.doc.set_visited_urls(&snap.visited_urls);
                        m.doc.set_image_time_ms(snap.image_time_ms);
                        let anim_times = snap
                            .image_anim_times
                            .iter()
                            .filter_map(|&(key, ms)| Some((m.node(key)?, ms)))
                            .collect();
                        m.doc.set_image_anim_times(anim_times);
                        if m.has_vtt_overlays {
                            clear_vtt_overlays(&mut m.doc, 0);
                            m.has_vtt_overlays = false;
                        }
                        for (key, json) in &snap.video_cues {
                            if let Some(node_id) = m.node(*key) {
                                video_cue_nodes.push((node_id, json.as_str()));
                            }
                        }
                        if !video_cue_nodes.is_empty() || !snap.frame_video_cues.is_empty() {
                            m.has_vtt_overlays = true;
                        }
                        // The focused text control's selection.
                        control = snap
                            .control_selection
                            .filter(|_| selection_paint)
                            .and_then(|(key, start, end)| Some((m.node(key)?, start, end)));
                        let highlights = snap
                            .highlights
                            .iter()
                            .filter(|_| selection_paint)
                            .map(|highlight| {
                                let name = match &highlight.name {
                                    Some(name) => blitz_dom::HighlightName::Custom(name.clone()),
                                    None => blitz_dom::HighlightName::TargetText,
                                };
                                let ranges = highlight
                                    .ranges
                                    .iter()
                                    .filter_map(|s| {
                                        Some(blitz_dom::DomSelection {
                                            start: (m.node(s.start.0)?, s.start.1 as usize),
                                            end: (m.node(s.end.0)?, s.end.1 as usize),
                                        })
                                    })
                                    .collect();
                                (name, ranges)
                            })
                            .collect();
                        m.doc.set_dom_highlights(highlights);
                        let highlighted_replaced = snap
                            .highlighted_replaced
                            .iter()
                            .filter(|_| selection_paint)
                            .filter_map(|(name, keys)| {
                                let name = match name {
                                    Some(name) => blitz_dom::HighlightName::Custom(name.clone()),
                                    None => blitz_dom::HighlightName::TargetText,
                                };
                                let nodes: Vec<blitz_dom::NodeId> =
                                    keys.iter().filter_map(|&k| m.node(k)).collect();
                                (!nodes.is_empty()).then_some((name, nodes))
                            })
                            .collect();
                        m.doc.set_highlighted_replaced(highlighted_replaced);
                        let clip = live.clip.and_then(|k| m.node(k));
                        if !snap.transition_frames.is_empty() {
                            for (&origin, styles) in &m.transition_old_styles {
                                m.doc.set_transition_old_styles(origin, styles.clone());
                            }
                            for (&origin, classes) in &m.transition_old_classes {
                                m.doc.set_transition_old_classes(origin, classes.clone());
                            }
                            transition_frame::resolve_document(&snap.transition_frames, m.doc.snapshot_nonce(), |key| m.node(key), &mut transitions);
                        }
                        let interest_anchors = m.interest_popover_anchors.clone();
                        (&mut m.doc, &m.bridge, clip, interest_anchors)
                    }
                    None => return Err(RenderError::BadArea("the page's tree has a repeated key".into())),
                }
            }
            None => {
                let bridge = net::Bridge::new(snap, fetcher.clone(), self.resources.scoped(&snap.resource_scope));
                let doc = blitz_html::HtmlDocument::from_html(&snap.html, self.config(snap, bridge.provider(), style_only));
                let mut doc = doc.into_inner();
                doc.set_url_query_encoder(snap.charset.as_deref().and_then(pyro_dom::Dom::url_query_encoder));
                doc.set_visited_urls(&snap.visited_urls);
                doc.set_navigation_urls(navigation_urls_of(&snap.navigation_urls));
                // pyro: the scrolled elements and stuck sticky boxes, by their engine attributes
                // (with this snapshot's nonce: `engine_nodes`; selectors never see the reserved
                // family). Sticky shifts too: this markup path has no other source of them (the
                // live path's `Snapshot::sticky_offsets` go to the mirror), and the renderer lays
                // sticky boxes out as static; without them a scrolled page's stuck box painted at
                // its static place, unlike Chrome (cycle 8b test
                // `a_markup_snapshot_paints_a_stuck_sticky_box_where_the_page_holds_it`).
                apply_engine_offsets(&mut doc);

                svg_use::resolve(&mut doc, &snap.base_url, fetcher, self.fetch_timeout)
                    .map_err(RenderError::Resource)?;
                let images = svg_use::image_hrefs(&doc);
                if !images.is_empty() {
                    svg_use::resolve_images(
                        &mut doc,
                        images,
                        &snap.base_url,
                        &snap.resource_scope,
                        &mut self.svg_images,
                        fetcher,
                        self.fetch_timeout,
                    );
                }
                if style_only && (doc.has_scroll_driven_animations() || doc.uses_scroll_markers()) {
                    doc.replace_font_ctx(self.ensure_fonts());
                }
                let (doc, bridge) = fresh.insert((doc, bridge));
                doc.set_image_time_ms(snap.image_time_ms);
                let clip = doc.engine_nodes(CLIP_ATTRIBUTE).into_iter().next();
                (doc, &*bridge, clip, Vec::new())
            }
        };
        // `CSS.registerProperty()` registrations (one registered already is left as it is).
        for (name, syntax, inherits, initial) in &snap.registered_properties {
            doc.register_custom_property(name, syntax, *inherits, initial.as_deref());
        }
        let profiling = profiling::on();
        let mirrored = profiling.then(|| started.elapsed());
        let style_only = style_only && !doc.has_scroll_driven_animations() && !doc.uses_scroll_markers();
        let (fetch, passes, resolved_latest) =
            bridge.settle(doc, started + self.fetch_timeout, self.first_layout_wait, style_only);
        timings.layout_passes = passes;
        let resolving = profiling.then(Instant::now);
        if !resolved_latest {
            crate::color_profile::with_document_color_profiles(doc, |doc| match style_only {
                true => doc.resolve_style(0.0),
                false => doc.resolve(0.0),
            });
        }
        if !style_only
            && !interest_anchors.is_empty()
            && doc.refresh_interest_popover_anchors(&interest_anchors)
        {
            crate::color_profile::with_document_color_profiles(doc, |doc| doc.resolve(0.0));
        }
        if let Some((id, start, end)) = control {
            doc.set_text_input_selection(id, start, end);
        }
        for (element, pseudo, (x, y)) in pseudo_scrolls {
            let Some(node) = doc.get_node(element) else { continue };
            let Some(id) = (if pseudo == 1 { node.before() } else { node.after() }) else { continue };
            if let Some(node) = doc.get_node_mut(id) {
                let offset = blitz_dom::Point { x, y };
                if *node.scroll_offset() != offset {
                    *node.scroll_offset_mut() = offset;
                    node.scroll_offset_changed();
                }
            }
        }
        for (owner, tag, slot, raster) in pseudo_paint_worklets {
            let Some(node) = doc.get_node(owner) else { continue };
            let id = match tag {
                1 => node.before(),
                2 => node.after(),
                3 => node.element_data().and_then(|e| e.first_letter),
                _ => None,
            };
            if let Some(id) = id {
                doc.paint_worklet_images.insert((id, slot), raster);
            }
        }
        if let (Some(mirrored), Some(resolving)) = (mirrored, resolving) {
            let resolved = resolving.elapsed();
            sync_profile::record(mirrored, started.elapsed().saturating_sub(mirrored + resolved), resolved);
        }
        timings.fetch = fetch;
        timings.layout = started.elapsed().saturating_sub(fetch);
        if snap.transition_frames.iter().any(|frame| frame.document != doc.snapshot_nonce()) {
            transition_frame::resolve_children(doc, &snap.transition_frames, &mut transitions, &mut 16_384, 0);
        }
        for scope in &transitions {
            timings.transition_old_images += scope.frame.old.iter().filter(|item| item.rgba.is_some()).count();
            timings.transition_live_targets += scope.targets.iter().flatten().count();
        }
        if !video_cue_nodes.is_empty() || !snap.frame_video_cues.is_empty() {
            let dpr = snap.device_scale_factor.clamp(0.1, 16.0) as f32;
            let font_ctx = self.font_ctx.as_ref().expect("fonts initialized").clone();
            if !video_cue_nodes.is_empty() {
                attach_vtt_overlays_for_doc(
                    doc,
                    snap.sheets.values().map(String::as_str),
                    &video_cue_nodes,
                    dpr,
                    snap,
                    &font_ctx,
                    fetcher,
                    &mut self.resources,
                    self.fetch_timeout,
                );
            }
            if !snap.frame_video_cues.is_empty() {
                attach_frame_vtt_overlays(
                    doc,
                    &snap.frames,
                    dpr,
                    snap,
                    &font_ctx,
                    fetcher,
                    &mut self.resources,
                    self.fetch_timeout,
                    0,
                );
            }
        }
        Ok((doc, clip, transitions))
    }

    /// Stages 1 and 2.
    pub fn paint(&mut self, snap: &Snapshot, area: Area, fetcher: &Arc<dyn Fetcher>) -> Result<Painted, RenderError> {
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let mut timings = Timings::default();
        let dpr = snap.device_scale_factor.clamp(0.1, 16.0);
        let (vw, vh) = (snap.width.max(1), snap.height.max(1));
        let physical = |css: f64| (css * dpr).round() as u32;

        let mut fresh = None;
        // pyro: a frame determines `content-visibility: auto` relevance anew: what queries
        // forced to render since the last one is no longer (CSS Contain 2 § 4.1).
        if let Some(live) = &snap.live {
            self.invalidate_fb(live.page);
            if let Some(m) = self.mirrors.get_mut(&live.page) {
                m.doc.clear_content_visibility_forcing();
            }
        }
        let (doc, clip, mut transitions) = self.prepare(snap, fetcher, &mut fresh, &mut timings, true)?;
        doc.commit_anchor_frame();

        let t = Instant::now();
        // A persistent document keeps the scroll of its last capture; only
        // a viewport capture and a clip within the viewport are scrolled.
        let scrolled = matches!(area, Area::Viewport | Area::Clip { beyond_viewport: false, .. });
        if !scrolled {
            doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
        }
        // A document without a document element (a page can remove it) lays out nothing: the
        // capture is the empty canvas. (`root_element()` panicked: WPT
        // dom/nodes/crashtests/documentElement-remove-descendant-query.html.)
        let root = match doc.try_root_element() {
            Some(root) => {
                // The layout size is in CSS px, the scrollable overflow in device
                // px (Blitz scales it): back to CSS px before they are compared.
                let (size, overflow) = (
                    root.final_layout().size,
                    root.scrollable_overflow().scale_from_origin(1.0 / doc.viewport().scale_f64()),
                );
                let clipped = root.primary_styles().is_some_and(|s| {
                    matches!(
                        s.clone_overflow_y(),
                        style::values::computed::Overflow::Hidden | style::values::computed::Overflow::Clip
                    )
                });
                (size.width as f64, if clipped { size.height as f64 } else { (size.height as f64).max(overflow.y1) })
            }
            None => (0.0, 0.0),
        };
        // Where the image starts in the document (CSS px) and its size in device px.
        let (origin, scale, w, h) = match area {
            Area::Viewport => {
                let target_scroll = blitz_dom::Point { x: snap.scroll_x, y: snap.scroll_y };
                if doc.viewport_scroll() != target_scroll {
                    doc.set_viewport_scroll(target_scroll);
                    // Scroll markers and buttons follow the viewport's scroll (`:target-current`).
                    if doc.tracks_scroll_states() {
                        doc.resolve(0.0);
                    }
                }
                ((0.0, 0.0), dpr, physical(vw as f64), physical(vh as f64))
            }
            Area::FullPage => {
                // The viewport's width, as Chromium's `captureBeyondViewport`:
                // the document's scrollable overflow also counts content wider
                // than the scroll containers that clip it (a wide table).
                let height = root.1.max(vh as f64);
                ((0.0, 0.0), dpr, physical(vw as f64), physical(height))
            }
            Area::Clip { x, y, width, height, scale, beyond_viewport } => {
                let s = dpr * scale.clamp(0.01, 16.0);
                // Blitz paints a scrolled document shifted by the scroll.
                let origin = match beyond_viewport {
                    true => (x, y),
                    false => {
                        doc.set_viewport_scroll(blitz_dom::Point { x: snap.scroll_x, y: snap.scroll_y });
                        if doc.tracks_scroll_states() {
                            doc.resolve(0.0);
                        }
                        (x - snap.scroll_x, y - snap.scroll_y)
                    }
                };
                (origin, s, (width * s).round() as u32, (height * s).round() as u32)
            }
            Area::Element => {
                let id = clip.ok_or(RenderError::NoElement)?;
                let node = doc.get_node(id).ok_or(RenderError::NoElement)?;
                let size = node.final_layout().size;
                if size.width <= 0.0 || size.height <= 0.0 {
                    return Err(RenderError::NoElement);
                }
                let bounds = element_bounds(doc, id, dpr).ok_or(RenderError::NoElement)?;
                (
                    (bounds.x0 / dpr, bounds.y0 / dpr),
                    dpr,
                    (bounds.width().round() as u32).max(1),
                    (bounds.height().round() as u32).max(1),
                )
            }
        };
        if w == 0 || h == 0 || w > MAX_WIDTH || h > MAX_HEIGHT {
            return Err(RenderError::BadArea(format!(
                "capture area {w}x{h} device px is empty or larger than {MAX_WIDTH}x{MAX_HEIGHT}"
            )));
        }
        // Blitz paints the document at its own scale; the area's origin and
        // a clip scale are applied as a transform of the recorded scene.
        let mut scene = Scene::new();
        // The canvas of a dark page color scheme (`<meta name=color-scheme content=dark>`) is
        // Chromium's dark Canvas.
        let default = if doc.page_color_scheme_is_dark() { [18, 18, 18, 255] } else { [255; 4] };
        let [r, g, b, a] = snap.background.unwrap_or(default);
        if a > 0 {
            let color = Color::from_rgba8(r, g, b, a);
            scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
        }
        let extent_w = ((origin.0 * dpr) as u32).saturating_add((w as f64 * dpr / scale).ceil() as u32);
        let extent_h = ((origin.1 * dpr) as u32).saturating_add((h as f64 * dpr / scale).ceil() as u32);
        let transform = Affine::scale(scale / dpr) * Affine::translate((-origin.0 * dpr, -origin.1 * dpr));
        if transform == Affine::IDENTITY {
            // Paint directly into `scene` to avoid allocating and copying a second `Scene`
            // on every `Area::Viewport` / `Area::FullPage` frame.
            let bg_cmds = scene.commands.len();
            anyrender_svg::with_text_threshold(threshold, || {
                blitz_paint::with_glyph_grid(transform, subpixel, || {
                    crate::color_profile::with_document_color_profiles(doc, |doc| {
                        transition_frame::apply_transitions(doc, &mut transitions, &mut timings.transition_live_recordings, threshold);
                        doc.flush_text_input_layouts();
                        blitz_paint::paint_scene_for_device(&mut scene, doc, dpr, extent_w, extent_h, 0, 0, transform);
                    });
                });
            });
            for transition in &transitions { transition.clear(doc); }
            doc.set_dom_selection(None);
            doc.set_dom_highlights(Vec::new());
            // pyro: a backdrop filter's output takes the place of its backdrop where the page painted
            // nothing (anyrender_vello_cpu `draw_backdrop`, a source copy): the page goes in a layer
            // over the canvas's base colour, which it cannot clear, as Chromium's base background lies
            // under the page (WPT filter-effects `backdrop-filter-svg-displacement`). Only then: a
            // layer over the whole frame costs every frame.
            let backdrops = scene.commands[bg_cmds..].iter().any(|command| {
                matches!(command, anyrender::recording::RenderCommand::PushLayer(layer) if layer.backdrop_filter.is_some())
            });
            if backdrops {
                let frame = Rect::new(0.0, 0.0, w as f64, h as f64);
                let mut wrapper = Scene::new();
                wrapper.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, Affine::IDENTITY, &frame, None, None);
                let push = wrapper.commands.pop().expect("push layer");
                scene.commands.insert(bg_cmds, push);
                scene.pop_layer();
            }
        } else {
            let bg_cmds = scene.commands.len();
            // (Painting knows where the page lands in the image's pixels: see `paint_scene_for_device`.)
            let clip_rect = Rect::new(
                ((origin.0 * dpr).floor() - 2.0).max(0.0),
                ((origin.1 * dpr).floor() - 2.0).max(0.0),
                (origin.0 * dpr + (w as f64) * (dpr / scale)).ceil() + 2.0,
                (origin.1 * dpr + (h as f64) * (dpr / scale)).ceil() + 2.0,
            );
            let mut xform_scene = TransformPaintScene::new(&mut scene, transform);
            anyrender_svg::with_text_threshold(threshold, || {
                blitz_paint::with_glyph_grid(transform, subpixel, || {
                    crate::color_profile::with_document_color_profiles(doc, |doc| {
                        transition_frame::apply_transitions(doc, &mut transitions, &mut timings.transition_live_recordings, threshold);
                        doc.flush_text_input_layouts();
                        if transitions.is_empty() {
                            blitz_paint::paint_scene_for_device_clipped(
                                &mut xform_scene, doc, dpr, extent_w, extent_h, 0, 0, transform, clip_rect,
                            );
                        } else {
                            blitz_paint::paint_scene_for_device(&mut xform_scene, doc, dpr, extent_w, extent_h, 0, 0, transform);
                        }
                    });
                });
            });
            let backdrops = xform_scene.has_backdrop_filter;
            for transition in &transitions { transition.clear(doc); }
            doc.set_dom_selection(None);
            doc.set_dom_highlights(Vec::new());
            if backdrops {
                let frame = Rect::new(0.0, 0.0, w as f64, h as f64);
                let mut wrapper = Scene::new();
                wrapper.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, Affine::IDENTITY, &frame, None, None);
                let push = wrapper.commands.pop().expect("push layer");
                scene.commands.insert(bg_cmds, push);
                scene.pop_layer();
            }
        }
        let hash = scene_hash(&scene, w, h, &mut self.blob_hashes);
        timings.scene = t.elapsed();
        Ok(Painted { scene, opaque: a == 255, hash, width: w, height: h, timings })
    }

    /// Brings `snap`'s persistent document up to date for layout queries
    /// ([`Renderer::element_box`]): only what changed is applied and relaid
    /// out. `fetch`/`layout` time it.
    pub fn sync_layout(&mut self, snap: &Snapshot, fetcher: &Arc<dyn Fetcher>) -> Result<Timings, RenderError> {
        let live =
            snap.live.as_ref().ok_or_else(|| RenderError::BadArea("layout queries need a live snapshot".into()))?;
        self.invalidate_fb(live.page);
        let mut timings = Timings::default();
        let mut fresh = None;
        // pyro: a new state of the page determines `content-visibility: auto` relevance anew.
        if let Some(m) = self.mirrors.get_mut(&live.page) {
            m.doc.clear_content_visibility_forcing();
        }
        self.prepare(snap, fetcher, &mut fresh, &mut timings, false)?;
        Ok(timings)
    }

    /// Zero-copy [`Self::sync_layout`] using `Dom::visit_render_tree` on initial build/rebuild
    /// without allocating an intermediate `Tree`.
    pub fn sync_layout_direct(
        &mut self,
        snap: &Snapshot,
        fetcher: &Arc<dyn Fetcher>,
        visit_fn: &mut dyn FnMut(&mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)) -> HashMap<String, String>,
    ) -> Result<Timings, RenderError> {
        let live =
            snap.live.as_ref().ok_or_else(|| RenderError::BadArea("layout queries need a live snapshot".into()))?;
        self.invalidate_fb(live.page);
        let mut timings = Timings::default();
        let mut fresh = None;
        if let Some(m) = self.mirrors.get_mut(&live.page) {
            m.doc.clear_content_visibility_forcing();
        }
        self.prepare_with_visit(snap, fetcher, &mut fresh, &mut timings, false, false, Some(visit_fn))?;
        Ok(timings)
    }

    /// Zero-copy [`Self::sync_style`] using `Dom::visit_render_tree` on initial build/rebuild
    /// without allocating an intermediate `Tree`.
    pub fn sync_style_direct(
        &mut self,
        snap: &Snapshot,
        fetcher: &Arc<dyn Fetcher>,
        visit_fn: &mut dyn FnMut(&mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)) -> HashMap<String, String>,
    ) -> Result<Timings, RenderError> {
        let live =
            snap.live.as_ref().ok_or_else(|| RenderError::BadArea("style queries need a live snapshot".into()))?;
        self.invalidate_fb(live.page);
        let mut timings = Timings::default();
        let mut fresh = None;
        if let Some(m) = self.mirrors.get_mut(&live.page) {
            m.doc.clear_content_visibility_forcing();
        }
        self.prepare_with_visit(snap, fetcher, &mut fresh, &mut timings, false, true, Some(visit_fn))?;
        Ok(timings)
    }

    /// Style-only Tier 1 sync: builds/updates the mirror with an empty
    /// `FontContext` (skipping macOS/system font enumeration) and runs Stylo
    /// cascade only (`resolve_style`), deferring `FontContext` + Parley + Taffy
    /// until the first geometry/layout/paint query.
    pub fn sync_style(&mut self, snap: &Snapshot, fetcher: &Arc<dyn Fetcher>) -> Result<Timings, RenderError> {
        let live =
            snap.live.as_ref().ok_or_else(|| RenderError::BadArea("style queries need a live snapshot".into()))?;
        self.invalidate_fb(live.page);
        let mut timings = Timings::default();
        let mut fresh = None;
        if let Some(m) = self.mirrors.get_mut(&live.page) {
            m.doc.clear_content_visibility_forcing();
        }
        self.prepare_inner(snap, fetcher, &mut fresh, &mut timings, false, true)?;
        Ok(timings)
    }

    /// [`Renderer::sync_layout`] from the changes since the page's last tree
    /// or delta (pyro-dom's change journal) instead of the whole tree. `Err`
    /// (nothing applied) when the page has no document at this viewport or
    /// the delta does not fit it: sync the whole tree instead. The returned
    /// [`Timings::layout`] is measured only while [`profiling`] is on.
    /// pyro: `page`'s frame table now ([`Snapshot::frames`]), for a [`Renderer::sync_delta`]
    /// that follows.
    pub fn set_frame_table(&mut self, page: u64, frames: blitz_dom::FrameTable) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.bridge.set_frames(&frames);
            m.doc.set_frame_table(frames);
        }
    }

    pub fn sync_dom_fast(
        &mut self,
        page: u64,
        changes: &[pyro_dom::snapshot::FastDomChange<'_>],
        viewport: (u32, u32, f64, bool, bool),
        style_only: bool,
        anchors: &[(u64, u64)],
    ) -> Result<Timings, RenderError> {
        let prev_pending = self.mirrors.get(&page).map(|m| m.pending_tile);
        self.invalidate_fb(page);
        let started = Instant::now();
        let mut timings = Timings::default();
        let m = self.mirrors.get_mut(&page).ok_or(RenderError::NoElement)?;
        let vp_changed = update_mirror_viewport(m, viewport);
        // The dirty tile of these changes is judged here, around their style and layout: a task's
        // end syncs the document (resources its styles ask for) before the next frame's paint,
        // which then sees the changes only as already applied. Full layout syncs and style-only
        // ones alike; the paint adds what it still resolves.
        let dpr_t = viewport.2.clamp(0.1, 16.0);
        let scroll_t = {
            let at = m.doc.viewport_scroll();
            (at.x, at.y)
        };
        let pending_tracked = match (prev_pending, m.live_fb_meta) {
            (Some(mirror::PendingTile::Clean(_)), Some(meta))
                if !vp_changed
                    && !changes.is_empty()
                    && changes.len() <= 16
                    && meta.scroll_x_bits == scroll_t.0.to_bits()
                    && meta.scroll_y_bits == scroll_t.1.to_bits()
                    && meta.dpr_bits == dpr_t.to_bits() =>
            {
                track_fast_targets(m, changes, dpr_t, scroll_t).map(|(tracked, mutated)| {
                    let styles = collect_dirty_tracked_styles(&m.doc, &mutated);
                    (tracked, mutated, styles, blitz_restyles())
                })
            }
            _ => None,
        };
        let mut fast_style_tracked: Option<(u64, Vec<blitz_dom::NodeId>, DirtyTrackedStyles)> = None;
        if !vp_changed
            && style_only
            && m.live_fb_meta.is_some()
            && !changes.is_empty()
            && changes.len() <= 16
        {
            let mut mutated_els = Vec::new();
            for change in changes {
                if let pyro_dom::snapshot::FastDomChange::PlainElementAttrs { key, .. } = *change {
                    if let Some(el_id) = m.node(key) {
                        if !mutated_els.contains(&el_id) {
                            mutated_els.push(el_id);
                        }
                    }
                }
            }
            let tracked_styles = collect_dirty_tracked_styles(&m.doc, &mutated_els);
            fast_style_tracked = Some((blitz_restyles(), mutated_els, tracked_styles));
        }
        m.apply_fast_dom_changes(changes)
            .map_err(|_| RenderError::BadArea("fast dom changes do not fit the document".into()))?;
        m.set_popover_anchors(anchors);
        m.doc.clear_content_visibility_forcing();
        self.apply_animations(page);
        let mut interaction_changed = false;
        if let Some(states) = self.pending_interaction.remove(&page) {
            if self.apply_interaction_to_mirror(page, states) {
                fast_style_tracked = None;
                interaction_changed = true;
            }
        }
        let need_layout = !style_only
            || self
                .mirrors
                .get(&page)
                .is_some_and(|m| m.doc.has_scroll_driven_animations() || m.doc.uses_scroll_markers());
        if need_layout {
            self.ensure_mirror_fonts(page);
        }
        let m = self.mirrors.get_mut(&page).ok_or(RenderError::NoElement)?;
        let profiling = profiling::on();
        let mirrored = profiling.then(|| started.elapsed());
        let mirror::Mirror { doc, bridge, interest_popover_anchors, last_fast_style_only_safe, .. } = m;
        let style_only = !need_layout;
        let (fetch, passes, resolved_latest) =
            bridge.settle(doc, started + self.fetch_timeout, self.first_layout_wait, style_only);
        let resolving = profiling.then(Instant::now);
        if !resolved_latest {
            crate::color_profile::with_document_color_profiles(doc, |doc| match style_only {
                true => doc.resolve_style(0.0),
                false => doc.resolve(0.0),
            });
        }
        if !style_only
            && !interest_popover_anchors.is_empty()
            && doc.refresh_interest_popover_anchors(interest_popover_anchors)
        {
            crate::color_profile::with_document_color_profiles(doc, |doc| doc.resolve(0.0));
        }
        *last_fast_style_only_safe = if style_only {
            if let Some((pre_restyles, mutated_els, tracked_styles)) = fast_style_tracked {
                let restyle_delta = blitz_restyles().saturating_sub(pre_restyles);
                fast_subtree_styles_safe(doc, &tracked_styles, &mutated_els, restyle_delta)
            } else {
                false
            }
        } else {
            false
        };
        timings.layout_passes = passes;
        timings.fetch = fetch;
        if let (Some(mirrored), Some(resolving)) = (mirrored, resolving) {
            let resolved = resolving.elapsed();
            let total = started.elapsed();
            sync_profile::record(mirrored, total.saturating_sub(mirrored + resolved), resolved);
            timings.layout = total.saturating_sub(fetch);
        }
        if let (Some(mirror::PendingTile::Clean(before)), Some((tracked, mutated, styles, pre_restyles))) =
            (prev_pending, pending_tracked)
        {
            if let Some(m) = self.mirrors.get_mut(&page) {
                let delta = blitz_restyles().saturating_sub(pre_restyles);
                let judged = fast_subtree_styles_safe(&m.doc, &styles, &mutated, delta)
                    .then(|| verify_fast_targets(m, &tracked, dpr_t, scroll_t))
                    .flatten();
                m.pending_tile = match judged {
                    Some(now) => mirror::PendingTile::Clean(match (before, now) {
                        (Some(a), Some(b)) => Some(a.union(b)),
                        (a, b) => a.or(b),
                    }),
                    None => mirror::PendingTile::Poisoned,
                };
            }
        } else if let (true, false, false, Some(prev)) =
            (changes.is_empty(), vp_changed, interaction_changed, prev_pending)
        {
            // (No changes, for a style, layout or anchor pass, leave the fast changes judged since
            // the last paint as they were, as an empty `sync_delta` does.)
            if let Some(m) = self.mirrors.get_mut(&page) {
                m.pending_tile = prev;
            }
        }
        Ok(timings)
    }

    pub fn sync_delta(
        &mut self,
        page: u64,
        ops: &[DeltaOp],
        viewport: (u32, u32, f64, bool, bool),
        style_only: bool,
    ) -> Result<Timings, RenderError> {
        self.sync_delta_with_anchors(page, ops, viewport, style_only, &[])
    }

    pub fn sync_delta_with_anchors(
        &mut self,
        page: u64,
        ops: &[DeltaOp],
        viewport: (u32, u32, f64, bool, bool),
        style_only: bool,
        anchors: &[(u64, u64)],
    ) -> Result<Timings, RenderError> {
        // (A delta of nothing, for a style or interaction pass, leaves the fast changes judged
        // since the last paint as they were.)
        let prev_pending = self.mirrors.get(&page).map(|m| m.pending_tile);
        self.invalidate_fb(page);
        let started = Instant::now();
        let mut timings = Timings::default();
        let m = self.mirrors.get_mut(&page).ok_or(RenderError::NoElement)?;
        update_mirror_viewport(m, viewport);
        m.last_fast_style_only_safe = false;
        m.apply_delta(ops).map_err(|_| RenderError::BadArea("the delta does not fit the document".into()))?;
        m.set_popover_anchors(anchors);
        // pyro: a new state of the page determines `content-visibility: auto` relevance anew.
        m.doc.clear_content_visibility_forcing();
        let added_nodes = ops.iter().any(|op| matches!(op, DeltaOp::Children { nodes, .. } if !nodes.is_empty()));
        if added_nodes {
            m.scroll_meta_dirty = true;
            if let Some(scroll) = self.timeline_scroll.get_mut(&page) {
                scroll.applied = false;
            }
        }
        self.apply_animations(page);
        // (An interaction that changed something poisons the pending tile: kept so below.)
        let interaction_changed =
            self.pending_interaction.remove(&page).is_some_and(|states| self.apply_interaction_to_mirror(page, states));
        // (Scroll-driven animations' values follow the layout: a style read lays the document out
        // too, else a new view timeline subject samples the last layout, which lacks it. So do the
        // active scroll marker's and the buttons' states.)
        let need_layout = !style_only
            || self
                .mirrors
                .get(&page)
                .is_some_and(|m| m.doc.has_scroll_driven_animations() || m.doc.uses_scroll_markers());
        if need_layout {
            self.ensure_mirror_fonts(page);
        }
        let m = self.mirrors.get_mut(&page).ok_or(RenderError::NoElement)?;
        let profiling = profiling::on();
        let mirrored = profiling.then(|| started.elapsed());
        let mirror::Mirror { doc, bridge, interest_popover_anchors, .. } = m;
        let style_only = !need_layout;
        let (fetch, passes, resolved_latest) =
            bridge.settle(doc, started + self.fetch_timeout, self.first_layout_wait, style_only);
        let resolving = profiling.then(Instant::now);
        if !resolved_latest {
            crate::color_profile::with_document_color_profiles(doc, |doc| match style_only {
                true => doc.resolve_style(0.0),
                false => doc.resolve(0.0),
            });
        }
        if !style_only
            && !interest_popover_anchors.is_empty()
            && doc.refresh_interest_popover_anchors(interest_popover_anchors)
        {
            crate::color_profile::with_document_color_profiles(doc, |doc| doc.resolve(0.0));
        }
        timings.layout_passes = passes;
        timings.fetch = fetch;
        // Diagnostics only (`Pyro.geometryStats`): zero while profiling is off.
        if let (Some(mirrored), Some(resolving)) = (mirrored, resolving) {
            let resolved = resolving.elapsed();
            let total = started.elapsed();
            sync_profile::record(mirrored, total.saturating_sub(mirrored + resolved), resolved);
            timings.layout = total.saturating_sub(fetch);
        }
        if let (true, false, Some(prev)) = (ops.is_empty(), interaction_changed, prev_pending) {
            if let Some(m) = self.mirrors.get_mut(&page) {
                m.pending_tile = prev;
            }
        }
        Ok(timings)
    }

    /// Puts `:hover` on the element keyed `hovered` and focus on `focused`
    /// in `page`'s persistent document (the page's pointer and focus, which
    /// a node list does not carry), restyling and relaying out what that
    /// changes.
    pub fn set_interaction(&mut self, page: u64, hovered: Option<u64>, focused: Option<u64>, style_only: bool) {
        self.invalidate_fb(page);
        let changed = self.mark_interaction(page, hovered, focused);
        self.settle_interaction(page, changed, style_only);
    }

    /// [`Renderer::set_interaction`] with `:active` on the element keyed
    /// `active` (and its ancestors) and whether the focused element matches
    /// `:focus-visible`.
    /// pyro: whether `page`'s document has a `content-visibility: auto` element, whose relevance
    /// follows the selection (`BaseDocument::has_content_visibility_auto`).
    pub fn has_content_visibility_auto(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.has_content_visibility_auto())
    }

    /// pyro: whether `page`'s document has anchor positioning in use (`BaseDocument::has_anchor_sources`).
    pub fn has_anchor_sources(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.has_anchor_sources())
    }

    /// pyro: the nodes (by key) the selection of `page` spans, first and last in tree order: the
    /// `content-visibility: auto` elements holding any of them are relevant to the user
    /// (`BaseDocument::set_cv_selection`); applied by the next [`Self::set_interaction_states`].
    pub fn set_content_visibility_selection(&mut self, page: u64, selection: Option<(u64, u64)>) {
        let Some(m) = self.mirrors.get_mut(&page) else { return };
        let nodes = selection.and_then(|(first, last)| Some((m.node(first)?, m.node(last)?)));
        if m.doc.set_cv_selection(nodes) {
            self.cv_selection_changed.insert(page);
        }
    }

    /// Stages interaction state to be applied inside the next sync pass before
    /// `doc.resolve`, avoiding a duplicate resolve per geometry step.
    pub fn stage_interaction_states(&mut self, page: u64, states: InteractionStates) {
        self.pending_interaction.insert(page, states);
    }

    /// Removes and returns any staged interaction state that was not consumed
    /// by a sync pass (e.g. if a snapshot bailed early).
    pub fn take_staged_interaction(&mut self, page: u64) -> Option<InteractionStates> {
        self.pending_interaction.remove(&page)
    }

    fn apply_interaction_fields(
        &mut self,
        page: u64,
        hovered: Option<u64>,
        focused: Option<u64>,
        active: Option<u64>,
        focus_visible: bool,
        vertical_scroll_disabled: bool,
        navigation_urls: &(Option<String>, Option<String>, Option<String>),
    ) -> bool {
        // The ring first, so a newly focused node gets it as it is focused.
        let changed = match self.mirrors.get_mut(&page) {
            Some(m) => {
                let active = active.and_then(|k| m.node(k));
                let ring = m.doc.set_focus_ring(focus_visible);
                let vscroll = m.doc.set_vertical_scroll_disabled(vertical_scroll_disabled);
                let nav = m.doc.set_navigation_urls(navigation_urls_of(navigation_urls));
                m.doc.set_active_to(active) || ring || vscroll || nav
            }
            None => false,
        };
        let changed = self.mark_interaction(page, hovered, focused) || changed;
        // (The selection moved relevance: laid out again, as a focus does.)
        let changed = self.cv_selection_changed.remove(&page) || changed;
        if changed {
            // (Hover, focus and the like restyle outside the fast changes' elements.)
            if let Some(m) = self.mirrors.get_mut(&page) {
                m.pending_tile = mirror::PendingTile::Poisoned;
            }
        }
        changed
    }

    fn apply_interaction_to_mirror(&mut self, page: u64, states: InteractionStates) -> bool {
        self.set_focused_scroll_group(page, states.marker_group);
        self.set_content_visibility_selection(page, states.cv_selection);
        let changed = self.apply_interaction_fields(
            page,
            states.hovered,
            states.focused,
            states.active,
            states.focus_visible,
            states.vertical_scroll_disabled,
            &states.navigation_urls,
        );
        if changed {
            if let Some(m) = self.mirrors.get_mut(&page) {
                m.undisplayed.get_mut().clear();
            }
        }
        changed
    }

    pub fn set_interaction_states(
        &mut self,
        page: u64,
        hovered: Option<u64>,
        focused: Option<u64>,
        active: Option<u64>,
        focus_visible: bool,
        vertical_scroll_disabled: bool,
        navigation_urls: (Option<String>, Option<String>, Option<String>),
        style_only: bool,
    ) {
        let changed = self.apply_interaction_fields(
            page,
            hovered,
            focused,
            active,
            focus_visible,
            vertical_scroll_disabled,
            &navigation_urls,
        );
        self.settle_interaction(page, changed, style_only);
    }

    fn settle_interaction(&mut self, page: u64, changed: bool, style_only: bool) {
        let (changed, style_only) = {
            let Some(m) = self.mirrors.get_mut(&page) else { return };
            // Called on every geometry read: without news a pass would change nothing.
            let changed = changed || m.doc.needs_resolve();
            // (As in `sync_delta`: scroll-driven animations need the layout.)
            let style_only = style_only && !m.doc.has_scroll_driven_animations() && !m.doc.uses_scroll_markers();
            (changed, style_only)
        };
        if changed && !style_only {
            self.ensure_mirror_fonts(page);
        }
        let Some(m) = self.mirrors.get_mut(&page) else { return };
        if changed {
            // Hover, focus or active moved, or something waits to restyle.
            m.undisplayed.get_mut().clear();
        }
        if changed && style_only {
            m.doc.resolve_style(0.0);
        } else if changed {
            m.doc.resolve(0.0);
        }
    }

    /// [`Renderer::set_interaction`] without the restyle: whether anything changed.
    fn mark_interaction(&mut self, page: u64, hovered: Option<u64>, focused: Option<u64>) -> bool {
        // pyro: the pointer over a scroll pseudo-element's box hovers it and its originating element.
        let uses_scroll_markers = self.mirrors.get(&page).is_some_and(|m| m.doc.uses_scroll_markers());
        let pseudo_hover = if uses_scroll_markers {
            let pointer = self.pointer.get(&page).copied();
            self.at_page_scroll(page, |m| {
                let scroll = m.doc.viewport_scroll();
                m.doc.hover_scroll_pseudos(pointer.map(|(x, y)| ((x + scroll.x) as f32, (y + scroll.y) as f32)))
            })
        } else {
            None
        };
        let group = self.focused_scroll_group.get(&page).copied();
        let Some(m) = self.mirrors.get_mut(&page) else { return false };
        let hover = hovered.and_then(|k| m.node(k));
        let focus = focused.and_then(|k| m.node(k));
        let (mut pseudo_changed, pseudo_origin) = pseudo_hover.unwrap_or((false, None));
        // (The focused marker group of the scroll container, if it still has a box.)
        let group = group.and_then(|(key, ring)| Some((m.node(key)?, ring)));
        pseudo_changed |= m.doc.set_focused_scroll_group(group);
        let hover = pseudo_origin.or(hover);
        let mut changed = m.doc.set_hover_node(hover) || pseudo_changed;
        if m.doc.focused_node() != focus {
            match focus {
                Some(id) => {
                    m.doc.set_focus_to(id);
                }
                None => m.doc.clear_focus(),
            }
            changed = true;
        }
        changed
    }

    /// Validate names in a transition scope. The second result counts nodes examined.
    pub fn view_transition_names(&self, page: u64, root: u64) -> (bool, usize) {
        self.collect_transition_boxes(page, root, |_, _, _| true)
    }

    fn collect_transition_boxes(&self, page: u64, root: u64, mut accept: impl FnMut(blitz_dom::NodeId, u64, &str) -> bool) -> (bool, usize) {
        use style::dom::TElement;
        const MAX_NODES: usize = 16_384;
        const MAX_NAMES: usize = 256;
        let Some(mirror) = self.mirrors.get(&page) else { return (false, 0) };
        let Some(root) = mirror.node(root) else { return (false, 0) };
        let root_scope = mirror.doc.get_node(root).and_then(|n| n.containing_shadow().map(|s| s.id));
        let mut pending = vec![root];
        let mut names = std::collections::HashSet::new();
        let mut collected: Vec<(blitz_dom::NodeId, u64, style::Atom)> = Vec::new();
        let mut count = 0;
        let mut visited = 0;
        while let Some(id) = pending.pop() {
            visited += 1;
            let Some(node) = mirror.doc.get_node(id) else { continue };
            let Some(style) = node.primary_styles() else { continue };
            let display = style.clone_display();
            if display.is_none() { continue }
            if id != root && *style.get_view_transition_scope() == style::values::computed::ViewTransitionScope::All { continue }
            let vtn = style.get_view_transition_name();
            let name = vtn.value.as_atom();
            // CSS View Transitions 1: `view-transition-name` is tree-scoped, and elements with
            // `visibility: hidden` still have a layout box and participate in the transition.
            let in_scope = vtn.scope.get_shadow_root_for_scoped(node).map(|s| s.id) == root_scope;
            if !display.is_contents() && &**name != "none" && in_scope && !is_fragmented_in_multicol(&mirror.doc, id) {
                count += 1;
                let Some(key) = mirror.key_of(id) else { return (false, visited) };
                let resolved_name = if &**name == "auto" {
                    let elem_id = (node.containing_shadow().map(|s| s.id) == root_scope)
                        .then(|| node.element_data().and_then(|e| e.id.as_deref()).filter(|s| !s.is_empty()))
                        .flatten();
                    match elem_id {
                        Some(eid) => style::Atom::from(format!("-ua-vt-id-{eid}")),
                        None => style::Atom::from(format!("-ua-vt-{key}")),
                    }
                } else {
                    name.clone()
                };
                if count > MAX_NAMES || (&*resolved_name != "match-element" && !names.insert(resolved_name.clone())) {
                    return (false, visited);
                }
                collected.push((id, key, resolved_name));
            }
            // pyro: CSS View Transitions 1: a top-layer element's `::backdrop` pseudo-element
            // can also have a `view-transition-name` and participate in the transition
            // (WPT `dialog-in-top-layer-during-transition-old`, `-new`).
            if mirror.doc.is_in_top_layer(id) {
                if let Some(bstyle) = mirror.doc.backdrop_style(id) {
                    let bdisplay = bstyle.clone_display();
                    if !bdisplay.is_none() && !bdisplay.is_contents() {
                        let bvtn = bstyle.get_view_transition_name();
                        let bname = bvtn.value.as_atom();
                        let b_in_scope = bvtn.scope.get_shadow_root_for_scoped(node).map(|s| s.id) == root_scope;
                        if &**bname != "none" && b_in_scope {
                            count += 1;
                            let Some(key) = mirror.key_of(id) else { return (false, visited) };
                            let resolved_bname = if &**bname == "auto" {
                                style::Atom::from(format!("-ua-vt-{}", key | BACKDROP_KEY_BIT))
                            } else {
                                bname.clone()
                            };
                            if count > MAX_NAMES || (&*resolved_bname != "match-element" && !names.insert(resolved_bname.clone())) {
                                return (false, visited);
                            }
                            collected.push((id, key | BACKDROP_KEY_BIT, resolved_bname));
                        }
                    }
                }
            }
            if !mirror.doc.content_visibility_skipped(id, false) {
                if node.children.len() > MAX_NODES - visited - pending.len() { return (false, visited) }
                pending.extend(node.children.iter().rev().copied());
            }
        }
        // CSS View Transitions 1: named elements generate pseudo-elements in paint order.
        if collected.len() > 1 {
            let mut rank = HashMap::new();
            let mut stack = vec![root];
            let mut order = 0usize;
            while let Some(id) = stack.pop() {
                if rank.insert(id, order).is_some() { continue }
                order += 1;
                if order > MAX_NODES { break }
                if let Some(node) = mirror.doc.get_node(id) {
                    if let Some(children) = node.paint_children.borrow().as_ref() {
                        stack.extend(children.iter().rev().copied());
                    }
                }
            }
            collected.sort_by_key(|(id, key, _)| (if *id == root { 0 } else { 1 }, rank.get(id).copied().unwrap_or(usize::MAX), if (*key & BACKDROP_KEY_BIT) != 0 { 0 } else { 1 }));
        }
        for (id, key, name) in &collected {
            if !accept(*id, *key, name) { return (false, visited); }
        }
        (true, visited)
    }

    pub fn capture_transition_boxes(&mut self, page: u64, root: u64, old: bool, remaining_pixels: u64) -> Option<Vec<TransitionBox>> {
        self.capture_transition_budgeted(page, root, old, remaining_pixels, &mut (1 << 18), &mut 0)
    }

    fn build_transition_participants(&self, mirror: &mirror::Mirror, old: &[TransitionBox], new: &[TransitionBox]) -> Option<Vec<blitz_dom::view_transition::Participant>> {
        use blitz_dom::view_transition::{Geometry, Participant};
        let mut indices = HashMap::new();
        let mut groups = Vec::<Participant>::new();
        for (items, before) in [(old, true), (new, false)] {
            for item in items {
                if item.name.len() > 1024 { return None; }
                let auto = item.name == "match-element";
                let index = *indices.entry((item.name.as_str(), auto.then_some(item.key))).or_insert_with(|| {
                    let index = groups.len();
                    groups.push(Participant {
                        name: if auto { format!("-ua-vt-{}", item.key) } else { item.name.clone() },
                        target: None,
                        target_is_backdrop: false,
                        old: None,
                        new: None,
                        containing_group: None,
                        children_border: String::new(),
                        old_children_border: String::new(),
                        children_border_insets: [0.0, 0.0],
                    });
                    index
                });
                let group = &mut groups[index];
                let geometry = Some(Geometry { size: item.size, transform: item.transform, transform_3d: item.transform_3d });
                if before {
                    group.old = geometry;
                    if group.containing_group.is_none() {
                        group.containing_group = item.containing_group.clone();
                    }
                    if group.children_border.is_empty() && !item.children_border.is_empty() {
                        group.children_border = item.children_border.clone();
                        group.old_children_border = item.children_border.clone();
                        group.children_border_insets = item.children_border_insets;
                    }
                } else {
                    let is_bd = (item.key & BACKDROP_KEY_BIT) != 0;
                    group.target = mirror.node(item.key & !BACKDROP_KEY_BIT);
                    group.target_is_backdrop = is_bd;
                    group.new = geometry;
                    group.containing_group = item.containing_group.clone();
                    if !item.children_border.is_empty() {
                        group.children_border = item.children_border.clone();
                        group.children_border_insets = item.children_border_insets;
                    }
                }
            }
        }
        Some(groups)
    }

    pub fn set_transition_boxes(&mut self, page: u64, root: u64, old: &[TransitionBox], new: &[TransitionBox]) -> Option<usize> {
        if old.len() > 256 || new.len() > 256 { return None; }
        let mirror = self.mirrors.get(&page)?;
        let origin = mirror.node(root)?;
        let groups = self.build_transition_participants(mirror, old, new)?;
        let mirror = self.mirrors.get_mut(&page)?;
        mirror.doc.create_transition_tree(origin, &groups)
    }

    /// pyro: the `@view-transition` rule of `page`'s document (`BaseDocument::view_transition_rule`).
    pub fn view_transition_rule(&self, page: u64) -> Option<(bool, Vec<String>)> {
        self.mirrors.get(&page)?.doc.view_transition_rule()
    }

    /// pyro: whether element `key` of `page` can take layout containment, as the scope of an
    /// element-scoped view transition must (`BaseDocument::layout_containment_eligible`; `None`:
    /// no such element).
    pub fn layout_containment_eligible(&self, page: u64, key: u64) -> Option<bool> {
        let mirror = self.mirrors.get(&page)?;
        Some(mirror.doc.layout_containment_eligible(mirror.node(key)?))
    }

    pub fn set_transition_samples(&mut self, page: u64, root: u64, values: &[(usize,usize,f64)]) -> bool {
        self.mirrors.get_mut(&page).and_then(|mirror| Some(mirror.doc.set_transition_samples(mirror.node(root)?,values))).unwrap_or(false)
    }

    pub fn set_transition_scripted(&mut self, page: u64, root: u64, values: &[(String, String)]) -> bool {
        self.mirrors.get_mut(&page).and_then(|mirror| Some(mirror.doc.set_transition_scripted(mirror.node(root)?, values))).unwrap_or(false)
    }

    pub fn transition_animation_styles(&self, page: u64, root: u64) -> Option<Vec<(usize,String, style::servo_arc::Arc<style::properties::ComputedValues>)>> {
        if self.element_displayed(page, root) == Some(false) { return None; }
        let mirror = self.mirrors.get(&page)?;
        mirror.doc.transition_animation_styles(mirror.node(root)?)
    }

    pub fn clear_transition_boxes(&mut self, page: u64, root: u64) {
        if let Some(mirror) = self.mirrors.get_mut(&page) {
            if let Some(origin) = mirror.node(root) {
                mirror.transition_old_styles.remove(&origin);
                mirror.transition_old_classes.remove(&origin);
                mirror.doc.clear_transition_tree(origin);
            }
        }
    }

    pub fn update_transition_new_boxes(&mut self, page: u64, root: u64, old: &[TransitionBox], new: &[TransitionBox]) -> bool {
        if old.len() > 256 || new.len() > 256 { return false; }
        let Some(mirror) = self.mirrors.get(&page) else { return false };
        let Some(origin) = mirror.node(root) else { return false };
        let Some(groups) = self.build_transition_participants(mirror, old, new) else { return false };
        let Some(mirror) = self.mirrors.get_mut(&page) else { return false };
        mirror.doc.update_transition_participants(origin, &groups)
    }

    pub fn capture_paused_scope(
        &mut self,
        page: u64,
        root: u64,
        remaining_pixels: u64,
        work: &mut u64,
        recordings: &mut usize,
    ) -> Option<Option<TransitionBox>> {
        if *work == 0 || remaining_pixels == 0 { return None; }
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let mirror = self.mirrors.get_mut(&page)?;
        if mirror.doc.tree().len() > 16_384 { return None; }
        let document_root = mirror.doc.try_root_element().map(|node| node.id);
        let Some(scope_id) = mirror.node(root).filter(|id| Some(*id) != document_root) else {
            return Some(None);
        };
        let mut saved = Vec::new();
        if let Some(scroll) = self.timeline_scroll.get(&page) {
            *work = work.checked_sub(2 * scroll.elements.len() as u64)?;
            for &(key, (x, y)) in &scroll.elements {
                if let Some(node) = mirror.node(key).and_then(|id| mirror.doc.get_node_mut(id)) {
                    saved.push((node.id, *node.scroll_offset()));
                    *node.scroll_offset_mut() = blitz_dom::Point { x, y };
                }
            }
        }
        let result = (|| {
            let doc = &mut self.mirrors.get_mut(&page)?.doc;
            doc.ensure_paint_tree();
            doc.ensure_inline_svgs();
            let doc = &self.mirrors.get(&page)?.doc;
            let scale = doc.viewport().scale_f64();
            let viewport_size = {
                let (w, h) = doc.viewport().window_size;
                (f64::from(w), f64::from(h))
            };
            let node = doc.get_node(scope_id)?;
            let l = node.final_layout();
            let size = (l.size.width as f64 * scale, l.size.height as f64 * scale);
            let xform = Affine::translate((-(l.border.left as f64) * scale, -(l.border.top as f64) * scale)).as_coeffs();
            let phase = transition_phase(xform);
            let mut remaining = remaining_pixels.min(SVG_CANVAS_MAX_PIXELS as u64);
            let doc = &mut self.mirrors.get_mut(&page)?.doc;
            let mut captured = None;
            anyrender_svg::with_text_threshold(threshold, || blitz_paint::with_glyph_grid(Affine::IDENTITY, subpixel, || {
                blitz_paint::record_transition_boxes(doc, &[scope_id], &[false], &[phase], &[xform], &[None], recordings, work, |_, _, scene, ink| {
                    let ink = clamp_transition_ink(ink, phase, xform, viewport_size);
                    if !ink.is_finite() { return None; }
                    let (ink_w, ink_h) = (ink.width(), ink.height());
                    let (base_w, base_h) = (ink_w as u32, ink_h as u32);
                    let image = if base_w > 0 && base_h > 0 {
                        let px = u64::from(base_w).checked_mul(u64::from(base_h))?;
                        remaining = remaining.checked_sub(px)?;
                        if !pyro_raster::capture::surface(base_w.into(), base_h.into(), 2) { return None; }
                        let mut renderer = VelloCpuImageRenderer::with_threads(base_w, base_h, 0);
                        renderer.set_text_aliasing_threshold(threshold);
                        let mut data = Vec::new();
                        renderer.render_to_vec(|out| out.append_scene(scene, Affine::translate((-ink.x0, -ink.y0))), &mut data);
                        Some(RgbaImage { width: base_w, height: base_h, data })
                    } else {
                        None
                    };
                    captured = Some(TransitionBox {
                        key: root,
                        name: String::from("-ua-vt-paused-scope"),
                        size,
                        transform: xform,
                        transform_3d: None,
                        ink: [ink.x0 - phase.0, ink.y0 - phase.1, ink.x1 - phase.0, ink.y1 - phase.1],
                        image,
                        group_styles: String::new(),
                        group_classes: Vec::new(),
                        containing_group: None,
                        children_border: String::new(),
                        children_border_insets: [0.0, 0.0],
                    });
                    Some(())
                })
            }))?;
            Some(captured)
        })();
        if let Some(mirror) = self.mirrors.get_mut(&page) {
            for (id, offset) in saved.into_iter().rev() {
                if let Some(node) = mirror.doc.get_node_mut(id) { *node.scroll_offset_mut() = offset; }
            }
        }
        result
    }

    pub fn capture_transition_budgeted(&mut self, page: u64, root: u64, old: bool, remaining_pixels: u64, work: &mut u64, recordings: &mut usize) -> Option<Vec<TransitionBox>> {
        self.capture_transition_budgeted_with_frames(page, root, old, remaining_pixels, work, recordings, &[])
    }

    pub fn capture_transition_budgeted_with_frames(
        &mut self,
        page: u64,
        root: u64,
        old: bool,
        remaining_pixels: u64,
        work: &mut u64,
        recordings: &mut usize,
        child_transitions: &[pyro_dom::geometry::TransitionFrame],
    ) -> Option<Vec<TransitionBox>> {
        if *work == 0 || (old && remaining_pixels == 0) { return None; }
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let mirror = self.mirrors.get_mut(&page)?;
        if mirror.doc.tree().len() > 16_384 { return None; }
        let mut saved = Vec::new();
        let mut saved_viewport = None;
        if let Some(scroll) = self.timeline_scroll.get(&page) {
            *work = work.checked_sub(2 * scroll.elements.len() as u64)?;
            saved_viewport = Some(mirror.doc.viewport_scroll());
            let vp = blitz_dom::Point { x: scroll.viewport.0, y: scroll.viewport.1 };
            mirror.doc.set_viewport_scroll(vp);
            for &(key,(x,y)) in &scroll.elements {
                if let Some(node) = mirror.node(key).and_then(|id|mirror.doc.get_node_mut(id)) {
                    saved.push((node.id, *node.scroll_offset()));
                    *node.scroll_offset_mut() = blitz_dom::Point { x,y };
                }
            }
        }
        let mut resolved = Vec::new();
        if old && !child_transitions.is_empty() {
            transition_frame::resolve_children(&mirror.doc, child_transitions, &mut resolved, &mut 16_384, 0);
            if !resolved.is_empty() {
                let mut allowance = pyro_dom::geometry::TransitionAllowance {
                    pixels: remaining_pixels.min(SVG_CANVAS_MAX_PIXELS as u64),
                    work: *work,
                };
                anyrender_svg::with_text_threshold(threshold, || {
                    blitz_paint::with_glyph_grid(Affine::IDENTITY, subpixel, || {
                        transition_frame::apply_transitions_with_allowance(&mut mirror.doc, &mut resolved, &mut allowance, recordings, threshold);
                    });
                });
                *work = allowance.work;
            }
        }
        let result = self.capture_scrolled_transition(page, root, old, remaining_pixels, work, recordings);
        let mirror = self.mirrors.get_mut(&page)?;
        for transition in &resolved {
            transition.clear(&mut mirror.doc);
        }
        for (id, offset) in saved.into_iter().rev() {
            if let Some(node) = mirror.doc.get_node_mut(id) { *node.scroll_offset_mut() = offset; }
        }
        if let Some(viewport) = saved_viewport {
            mirror.doc.set_viewport_scroll(viewport);
        }
        result
    }

    fn capture_scrolled_transition(&mut self, page: u64, root: u64, old: bool, remaining_pixels: u64, work: &mut u64, recordings: &mut usize) -> Option<Vec<TransitionBox>> {
        let mut ids = Vec::new();
        let mut is_backdrops = Vec::new();
        let mut inline_rects = Vec::new();
        let mut boxes = Vec::new();
        let doc = &mut self.mirrors.get_mut(&page)?.doc;
        doc.ensure_paint_tree();
        doc.ensure_inline_svgs();
        let mirror = self.mirrors.get(&page)?;
        let doc = &mirror.doc;
        let geom = geometry::Geometry::default();
        let scale = doc.viewport().scale_f64();
        let mut remaining = remaining_pixels.min(SVG_CANVAS_MAX_PIXELS as u64);
        if *work == 0 || (old && remaining == 0) { return None; }
        let document_root = doc.try_root_element().map(|node| node.id);
        let (viewport_width, viewport_height) = doc.viewport().window_size;
        let viewport_size = (f64::from(viewport_width), f64::from(viewport_height));
        let scope = mirror.node(root).filter(|id| Some(*id) != document_root);
        *work = work.checked_sub(doc.tree().len() as u64)?;
        // The old state's group styles and classes by participant name (`BaseDocument::set_transition_old_styles`).
        let mut group_styles: Vec<(String, String)> = Vec::new();
        let mut group_classes: Vec<(String, Vec<style::Atom>)> = Vec::new();
        let (valid, _) = self.collect_transition_boxes(page, root, |id, key, name| {
            if name.len() > 1024 { return false; }
            let Some(node) = doc.get_node(id) else { return false; };
            let is_backdrop = (key & BACKDROP_KEY_BIT) != 0;
            if is_backdrop {
                let Some((bx, by, bw, bh)) = doc.backdrop_css_rect(id) else { return true; };
                let transform = Affine::translate((bx * scale, by * scale));
                let size = (bw * scale, bh * scale);
                boxes.push(TransitionBox {
                    key,
                    name: name.to_owned(),
                    size,
                    transform: transform.as_coeffs(),
                    transform_3d: None,
                    ink: [0.0, 0.0, size.0, size.1],
                    image: None,
                    group_styles: String::new(),
                    group_classes: Vec::new(),
                    containing_group: None,
                    children_border: String::new(),
                    children_border_insets: [0.0, 0.0],
                });
                ids.push(id);
                is_backdrops.push(true);
                inline_rects.push(None);
                return true;
            }
            let size = node.final_layout().size;
            let inline_rect = geom.transition_inline_rect(doc, id, document_root);
            let mut transform = Affine::IDENTITY;
            let m4_mul = |a: [f64; 16], b: [f64; 16]| -> [f64; 16] {
                let mut out = [0.0; 16];
                for r in 0..4 {
                    for c in 0..4 {
                        out[r * 4 + c] = (0..4).map(|k| a[r * 4 + k] * b[k * 4 + c]).sum();
                    }
                }
                out
            };
            let m4_affine = |aff: Affine| -> [f64; 16] {
                let [a, b, c, d, e, f] = aff.as_coeffs();
                [a, b, 0.0, 0.0, c, d, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, e, f, 0.0, 1.0]
            };
            let m4_flatten_z = |mut m: [f64; 16]| -> [f64; 16] {
                m[2] = 0.0; m[6] = 0.0; m[8] = 0.0; m[9] = 0.0; m[10] = 1.0; m[11] = 0.0; m[14] = 0.0;
                m
            };
            let mut m4 = match inline_rect {
                Some((r, _)) => m4_affine(Affine::translate((r.x0 * scale, r.y0 * scale))),
                None => m4_affine(Affine::IDENTITY),
            };
            let mut has_3d = false;
            let local_root = inline_rect.and_then(|(_, r)| r);
            let mut current = match inline_rect {
                Some((r, Some(root_id))) => {
                    transform = Affine::translate((r.x0 * scale, r.y0 * scale));
                    Some(root_id)
                }
                Some((r, None)) => {
                    transform = Affine::translate((r.x0 * scale, r.y0 * scale));
                    None
                }
                None => Some(id),
            };
            while let Some(ancestor) = current.and_then(|id| doc.get_node(id)) {
                if Some(ancestor.id) == scope { break; }
                let Some(left) = work.checked_sub(1) else { return false; };
                *work = left;
                let location = ancestor.final_layout().location;
                let scroll = ancestor.scroll_offset();
                let offset = if ancestor.id == id || Some(ancestor.id) == local_root {
                    Affine::IDENTITY
                } else {
                    Affine::translate((-scroll.x * scale, -scroll.y * scale))
                };
                if let Some(plane) = ancestor.plane_3d().filter(|p| p.root == ancestor.id || scope.is_none()) {
                    if let Some(root_node) = doc.get_node(plane.root) {
                        has_3d = true;
                        let mut p = plane.matrix.to_array();
                        for c in 0..3 { p[12 + c] *= scale; }
                        for r in 0..3 { p[r * 4 + 3] /= scale; }
                        m4 = m4_mul(m4, m4_affine(offset));
                        m4 = m4_mul(m4, p);
                        m4 = m4_flatten_z(m4);
                        let rloc = root_node.final_layout().location;
                        m4 = m4_mul(m4, m4_affine(Affine::translate((rloc.x as f64 * scale, rloc.y as f64 * scale))));
                        transform = Affine::translate((location.x as f64 * scale, location.y as f64 * scale)) * ancestor.transform().as_deref().copied().unwrap_or_default() * offset * transform;
                        current = root_node.containing_block();
                        continue;
                    }
                }
                let own_aff = ancestor.transform().as_deref().copied().unwrap_or_default();
                let loc_aff = Affine::translate((location.x as f64 * scale, location.y as f64 * scale));
                m4 = m4_mul(m4, m4_affine(loc_aff * own_aff * offset));
                transform = loc_aff * own_aff * offset * transform;
                current = ancestor.containing_block();
            }
            let scroll = doc.viewport_scroll();
            if let Some(scope_id) = scope {
                if id != scope_id {
                    if let Some(scope_node) = doc.get_node(scope_id) {
                        let border = scope_node.final_layout().border;
                        let s_scroll = scope_node.scroll_offset();
                        let t = Affine::translate((
                            -(border.left as f64 + s_scroll.x) * scale,
                            -(border.top as f64 + s_scroll.y) * scale,
                        ));
                        m4 = m4_mul(m4, m4_affine(t));
                        transform = t * transform;
                    }
                } else {
                    let border = node.final_layout().border;
                    let t = Affine::translate((-(border.left as f64) * scale, -(border.top as f64) * scale));
                    m4 = m4_affine(t);
                    transform = t;
                }
            } else {
                let mut viewport_fixed = false;
                let mut cur = Some(id);
                while let Some(n) = cur.and_then(|nid| doc.get_node(nid)) {
                    if let Some(s) = n.primary_styles() {
                        if viewport_fixed {
                            let b = s.get_box();
                            let e = s.get_effects();
                            let c = b.used_containment();
                            if !b.transform.0.is_empty()
                                || !e.filter.0.is_empty()
                                || !e.backdrop_filter.0.is_empty()
                                || !matches!(b.perspective, style::values::computed::Perspective::None)
                                || c.contains(style::values::specified::box_::Contain::PAINT)
                                || c.contains(style::values::specified::box_::Contain::LAYOUT)
                            {
                                viewport_fixed = false;
                                break;
                            }
                        } else if s.clone_position() == style::values::computed::PositionProperty::Fixed {
                            viewport_fixed = true;
                        }
                    }
                    cur = n.parent;
                }
                if !viewport_fixed && Some(id) != document_root {
                    let (x, y) = self.timeline_scroll.get(&page).map_or((scroll.x, scroll.y), |state| state.viewport);
                    let t = Affine::translate((-x * scale, -y * scale));
                    m4 = m4_mul(m4, m4_affine(t));
                    transform = t * transform;
                }
            }
            if !transform.is_finite() || (has_3d && !m4.iter().all(|v| v.is_finite())) { return false; }
            let size = if Some(id) == document_root {
                viewport_size
            } else if let Some((r, _)) = inline_rect {
                (r.width() * scale, r.height() * scale)
            } else {
                (size.width as f64 * scale, size.height as f64 * scale)
            };
            let (box_styles, box_classes) = if old {
                let effective = if name == "match-element" { format!("-ua-vt-{key}") } else { name.to_owned() };
                let decls = doc.group_style_declarations(id);
                group_styles.push((effective.clone(), decls.clone()));
                let mut cls_strings = Vec::new();
                let root_scope = scope.and_then(|sid| doc.get_node(sid)).and_then(|n| style::dom::TElement::containing_shadow(&n).map(|s| s.id));
                if let Some(classes) = node.primary_styles().and_then(|s| {
                    let vtc = s.get_view_transition_class();
                    (vtc.scope.get_shadow_root_for_scoped(node).map(|sr| sr.id) == root_scope).then(|| {
                        vtc.value
                            .iter()
                            .take(33)
                            .map(|item| item.0.clone())
                            .collect::<Vec<_>>()
                    })
                }) {
                    if !classes.is_empty() {
                        cls_strings = classes.iter().map(|c| c.to_string()).collect();
                        group_classes.push((effective, classes));
                    }
                }
                (decls, cls_strings)
            } else {
                (String::new(), Vec::new())
            };
            let (mut children_border, children_border_insets) = doc.children_border_declarations(id);
            // pyro: CSS View Transitions 2 (scoped auto-nesting): when the scope element clips
            // overflow, its `::view-transition-group-children` clips nested participants too.
            if scope == Some(id) {
                for prop in ["overflow-x", "overflow-y"] {
                    let val = doc.resolved_style_value(id, prop);
                    if matches!(val.as_str(), "hidden" | "clip" | "scroll" | "auto") {
                        children_border.push_str(prop);
                        children_border.push_str(":clip;");
                    }
                }
            }
            boxes.push(TransitionBox {
                key,
                name: name.to_owned(),
                size,
                transform: transform.as_coeffs(),
                transform_3d: has_3d.then_some(m4),
                ink: [0.0, 0.0, size.0, size.1],
                image: None,
                group_styles: box_styles,
                group_classes: box_classes,
                containing_group: None,
                children_border,
                children_border_insets,
            });
            ids.push(id);
            is_backdrops.push(false);
            inline_rects.push(inline_rect);
            true
        });
        if !valid { return None; }
        // pyro: CSS View Transitions 2: compute each participant's containing group name from
        // `view-transition-group` (`normal` | `contain` | `nearest` | `<custom-ident>`).
        if ids.len() > 1 {
            use style::values::computed::ViewTransitionGroup;
            let mut by_node: rustc_hash::FxHashMap<blitz_dom::NodeId, (String, ViewTransitionGroup)> = rustc_hash::FxHashMap::default();
            for (&id, bx) in ids.iter().zip(&boxes) {
                let effective = if bx.name == "match-element" { format!("-ua-vt-{}", bx.key) } else { bx.name.clone() };
                let vtg = doc
                    .get_node(id)
                    .and_then(|n| n.primary_styles())
                    .map(|s| s.get_ui().view_transition_group.clone())
                    .unwrap_or_default();
                by_node.insert(id, (effective, vtg));
            }
            for (&id, bx) in ids.iter().zip(&mut boxes) {
                let vtg = by_node.get(&id).map(|(_, g)| g.clone()).unwrap_or_default();
                let mut cur = doc.get_node(id).and_then(|n| n.parent);
                let mut found = None;
                while let Some(anc) = cur {
                    if let Some((anc_name, anc_vtg)) = by_node.get(&anc) {
                        let matched = match &vtg {
                            ViewTransitionGroup::Nearest => true,
                            ViewTransitionGroup::CustomIdent(ident) => anc_name.as_str() == &*ident.0,
                            ViewTransitionGroup::Normal | ViewTransitionGroup::Contain => {
                                !matches!(anc_vtg, ViewTransitionGroup::Normal)
                            }
                        };
                        if matched {
                            found = Some(anc_name.clone());
                            break;
                        }
                    }
                    if scope.is_some_and(|s| s == anc) {
                        break;
                    }
                    cur = doc.get_node(anc).and_then(|n| n.parent);
                }
                bx.containing_group = found;
            }
        }
        if old && !ids.is_empty() {
            let initial_work = *work;
            let initial_pixels = remaining;
            charge_transition_tree(doc, 1, &mut 16_384, work, &mut remaining)?;
            let repeats = ids.len() as u64 - 1;
            *work = work.checked_sub((initial_work - *work).checked_mul(repeats)?)?;
            remaining = remaining.checked_sub((initial_pixels - remaining).checked_mul(repeats)?)?;
            let minimum_area = |item: &TransitionBox| {
                let (width, height) = item.size;
                if !width.is_finite() || !height.is_finite() || width < 0.0 || height < 0.0 { return None; }
                (width.ceil() as u64).checked_mul(height.ceil() as u64)
            };
            let reserved = boxes.iter().try_fold(0u64, |sum, item| sum.checked_add(minimum_area(item)?))?;
            remaining = remaining.checked_sub(reserved)?;
            let phases: Vec<_> = boxes.iter().map(|item| transition_phase(item.transform)).collect();
            let transforms: Vec<_> = boxes.iter().map(|item| item.transform).collect();
            let mut records = boxes.iter_mut().zip(&phases);
            let doc = &mut self.mirrors.get_mut(&page)?.doc;
            let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
            anyrender_svg::with_text_threshold(threshold, || blitz_paint::with_glyph_grid(Affine::IDENTITY,self.subpixel_text_positioning, || blitz_paint::record_transition_boxes(doc, &ids, &is_backdrops, &phases, &transforms, &inline_rects, recordings, work, |id, is_bd, scene, ink| {
                let (record, phase) = records.next()?;
                let minimum = minimum_area(record)?;
                remaining += minimum;
                let ink = if !is_bd && Some(id) == document_root {
                    let [_, _, _, _, left, top] = record.transform;
                    kurbo::Rect::new(-left, -top, viewport_size.0 - left, viewport_size.1 - top)
                } else { clamp_transition_ink(ink, *phase, record.transform, viewport_size) };
                record.ink = [ink.x0-phase.0, ink.y0-phase.1, ink.x1-phase.0, ink.y1-phase.1];
                if !ink.is_finite() { return None; }
                let (ink_w, ink_h) = (ink.width(), ink.height());
                let (base_w, base_h) = (ink_w as u32, ink_h as u32);
                if base_w == 0 || base_h == 0 { return Some(()); }
                // pyro: rasterize transformed participants at their transform scale (clamped to
                // 4x and within the pixel budget) so scaled-up snapshots stay crisp
                // (WPT `content-with-transform-old-image`, `object-view-box-old-image`).
                let [a, b, c, d, _, _] = record.transform;
                let (sx, sy) = (a.hypot(b).clamp(1.0, 4.0), c.hypot(d).clamp(1.0, 4.0));
                let scaled = (sx - 1.0).abs() > 1e-3 || (sy - 1.0).abs() > 1e-3;
                let (mut width, mut height) = if scaled {
                    ((ink_w * sx).round().max(1.0) as u32, (ink_h * sy).round().max(1.0) as u32)
                } else {
                    (base_w, base_h)
                };
                if !pyro_canvas::valid_size(width, height)
                    || u64::from(width) * u64::from(height) > remaining
                {
                    (width, height) = (base_w, base_h);
                }
                if !pyro_canvas::valid_size(width, height) { return None; }
                remaining = remaining.checked_sub(u64::from(width) * u64::from(height))?;
                if !pyro_raster::capture::surface(width.into(), height.into(), 2) { return None; }
                let mut renderer = VelloCpuImageRenderer::with_threads(width, height, 0);
                renderer.set_text_aliasing_threshold(threshold);
                let mut data = Vec::new();
                let raster_xform = if width != base_w || height != base_h {
                    Affine::scale_non_uniform(f64::from(width) / ink_w, f64::from(height) / ink_h)
                        * Affine::translate((-ink.x0, -ink.y0))
                } else {
                    Affine::translate((-ink.x0, -ink.y0))
                };
                renderer.render_to_vec(|out| out.append_scene(scene, raster_xform), &mut data);
                record.image = Some(RgbaImage { width, height, data });
                Some(())
            })))?;
        }
        if old {
            if let Some(mirror) = self.mirrors.get_mut(&page) {
                if let Some(origin) = mirror.node(root) {
                    mirror.transition_old_styles.insert(origin, group_styles.clone());
                    mirror.transition_old_classes.insert(origin, group_classes.clone());
                    mirror.doc.set_transition_old_styles(origin, group_styles);
                    mirror.doc.set_transition_old_classes(origin, group_classes);
                }
            }
        }
        Some(boxes)
    }

    /// The resolved value of `property` of the element keyed `key` in `page`'s persistent document as of
    /// the last sync (Blink's `getComputedStyle` value: used track sizes, a subgrid's line names; blitz-dom's
    /// `resolved_style_value`). `None`: not mirrored.
    pub fn resolved_style_value(&self, page: u64, key: u64, property: &str) -> Option<String> {
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        Some(m.doc.resolved_style_value(id, property))
    }

    pub fn anchor_scroll_shift(&self, page: u64, key: u64, scroll: &dyn Fn(Option<u64>) -> (f64, f64), sticky: &dyn Fn(u64) -> (f64, f64)) -> Option<(f64, f64)> {
        let mirror = self.mirrors.get(&page)?;
        if !mirror.doc.has_anchor_sources() { return None; }
        let mut node = mirror.doc.get_node(mirror.node(key)?)?;
        let mut shift = (0.0, 0.0);
        for _ in 0..node.tree().len() {
            let live = node.live_anchor_scroll_offset(|id| {
                let value = match id { Some(id) => mirror.key_of(id).map(|key| scroll(Some(key))).unwrap_or_default(), None => scroll(None) };
                blitz_dom::Point { x: value.0, y: value.1 }
            }, |id| {
                let (x,y) = mirror.key_of(id).map(sticky).unwrap_or_default();
                blitz_dom::Point { x,y }
            });
            let applied = node.anchor_scroll_offset();
            shift.0 += live.x - applied.x;
            shift.1 += live.y - applied.y;
            let Some(parent) = node.containing_block().and_then(|id| mirror.doc.get_node(id)) else { break };
            node = parent;
        }
        Some(shift)
    }

    /// Resolves a sampled transform against the mirrored element's layout,
    /// leaving the mirror's own style unchanged.
    pub fn resolved_transform_value(
        &self,
        page: u64,
        key: u64,
        property: &str,
        style: &style::properties::ComputedValues,
    ) -> Option<String> {
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        Some(m.doc.resolved_transform_value(id, property, style))
    }

    /// Transfer the source block's authored text formatting, omitting UA
    /// defaults such as preformatted whitespace and monospace on a pre.
    pub fn authored_editing_style(
        &self, page: u64, key: u64, properties: &[&str], white_space: &str,
    ) -> Option<Vec<(&'static str, String)>> {
        use style::properties::{LonghandId, PropertyDeclaration, PropertyDeclarationId};
        use style::rule_tree::CascadeOrigin;
        let mirror = self.mirrors.get(&page)?;
        let computed = self.element_style(page, key)?;
        let guard = mirror.doc.guard().read();
        let mut result = Vec::new();
        let mut whitespace_parts = [None, None];
        for rule in computed.rules.as_ref()?.self_and_ancestors() {
            let level = rule.cascade_level();
            if level.origin() != CascadeOrigin::Author { continue; }
            let Some(source) = rule.style_source() else { continue };
            for (decl, importance) in source.read(&guard).declaration_importance_iter() {
                if importance.important() != level.is_important() { continue; }
                let PropertyDeclarationId::Longhand(id) = decl.id() else { continue };
                let part = match id {
                    LonghandId::WhiteSpaceCollapse => Some(0),
                    LonghandId::TextWrapMode => Some(1),
                    _ => None,
                };
                if let Some(part) = part {
                    whitespace_parts[part].get_or_insert_with(|| match decl {
                        PropertyDeclaration::CSSWideKeyword(wide) => Some(wide.keyword.to_str()),
                        _ => None,
                    });
                } else if properties.contains(&id.name()) && !result.iter().any(|(name, _)| *name == id.name()) {
                    let mut value = String::new();
                    decl.to_css(&mut value).ok()?;
                    result.push((id.name(), value));
                }
            }
        }
        let whitespace = match whitespace_parts {
            [None, None] => None,
            [Some(Some(a)), Some(Some(b))] if a == b => Some(a),
            _ => Some(white_space),
        };
        if let Some(value) = whitespace {
            result.push(("white-space", value.to_owned()));
        }
        Some(result)
    }

    pub fn svg_geometry_properties(&self, page: u64, key: u64) -> Option<Vec<(&'static str, String)>> {
        use style::properties::{LonghandId, PropertyDeclarationId};
        use style::rule_tree::CascadeOrigin;
        let mirror = self.mirrors.get(&page)?;
        let element = mirror.doc.get_node(mirror.node(key)?)?.element_data()?;
        let computed = self.element_style(page, key)?;
        let guard = element.guard.as_ref()?.read();
        let mut result = Vec::new();
        for rule in computed.rules.as_ref()?.self_and_ancestors() {
            let Some(source) = rule.style_source() else { continue };
            if matches!(rule.cascade_level().origin(), CascadeOrigin::UA | CascadeOrigin::User | CascadeOrigin::PresHints) {
                continue;
            }
            for declaration in source.read(&guard).declarations() {
                let PropertyDeclarationId::Longhand(id) = declaration.id() else { continue };
                let name = match id {
                    LonghandId::X => "x",
                    LonghandId::Y => "y",
                    LonghandId::Cx => "cx",
                    LonghandId::Cy => "cy",
                    LonghandId::R => "r",
                    LonghandId::Rx => "rx",
                    LonghandId::Ry => "ry",
                    LonghandId::Width => "width",
                    LonghandId::Height => "height",
                    LonghandId::D => "d",
                    _ => continue,
                };
                if !result.iter().any(|(n, _)| *n == name) {
                    result.push((name, computed.computed_value_to_string(declaration.id())));
                }
            }
        }
        Some(result)
    }

    pub fn sampled_calc_size(&self, page: u64, key: u64, width: bool, style: &style::properties::ComputedValues) -> Option<f32> {
        let mirror = self.mirrors.get(&page)?;
        mirror.doc.sampled_calc_size(mirror.node(key)?, width, style)
    }

    /// pyro: collects CSS Painting API (`paint()`) invocation requests from `page`'s laid-out
    /// document, along with the computed values for each painter's `inputProperties`.
    pub fn collect_layout_worklets(
        &mut self,
        page: u64,
    ) -> Vec<(u64, blitz_dom::custom_layout::CustomLayoutSnapshot)> {
        let Some(m) = self.mirrors.get_mut(&page) else {
            return Vec::new();
        };
        let mut layout_nodes = Vec::new();
        let mut stack = vec![m.doc.root_node().id];
        while let Some(id) = stack.pop() {
            if let Some(node) = m.doc.get_node(id) {
                stack.extend(node.children.iter().copied());
                if node.primary_styles().is_some_and(|s| {
                    s.get_box().display.inside() == style::values::specified::box_::DisplayInside::Layout
                }) {
                    layout_nodes.push(id);
                }
            }
        }
        if layout_nodes.is_empty() {
            return Vec::new();
        }
        for id in layout_nodes {
            blitz_dom::custom_layout::mark_relayout(&mut m.doc, id);
        }
        m.doc.resolve(0.0);
        m.doc
            .layout_worklet_snapshots
            .iter()
            .filter_map(|(&node_id, snap)| {
                let key = m.key_or_pseudo(node_id)?;
                Some((key, snap.clone()))
            })
            .collect()
    }

    pub fn collect_paint_worklets(
        &self,
        page: u64,
        input_properties: &rustc_hash::FxHashMap<String, Vec<String>>,
    ) -> Vec<pyro_dom::geometry::PaintWorkletRequest> {
        use pyro_dom::geometry::{PaintWorkletPropValue, PaintWorkletRequest, PaintWorkletSlot};
        use style::properties::PropertyId;
        use style::properties_and_values::value::ComputedValueComponent as C;
        use style::values::resolved::{Context, ToResolvedValue};
        use style_traits::ToCss;

        let Some(mirror) = self.mirrors.get(&page) else {
            return Vec::new();
        };
        let dpr = mirror.doc.viewport().scale_f64();
        let geom = geometry::Geometry::default();
        let boxes = blitz_paint::collect_paint_worklets(&mirror.doc, |id| {
            geom.inline_union(&mirror.doc, id).map(|r| (r.width(), r.height()))
        });
        let mut out = Vec::with_capacity(boxes.len());
        for bx in boxes {
            let Some(key) = mirror.key_or_pseudo(bx.node_id) else {
                continue;
            };
            let Some(style) = mirror.doc.get_node(bx.node_id).and_then(|n| n.primary_styles()) else {
                continue;
            };
            let mut properties = Vec::new();
            if let Some(prop_names) = input_properties.get(&bx.name) {
                let custom = style.custom_properties();
                for prop_name in prop_names {
                    if prop_name.starts_with("--") {
                        if let Ok(parsed) = style::custom_properties::parse_name(prop_name) {
                            let atom = style::Atom::from(parsed);
                            let val = custom.inherited.get(&atom).or_else(|| custom.non_inherited.get(&atom));
                            if let Some(v) = val {
                                if let Some(parts) = v.components() {
                                    let context = Context {
                                        style: &style,
                                        for_property: PropertyId::Custom(atom.clone()),
                                        current_longhand: None,
                                    };
                                    let comps = parts
                                        .iter()
                                        .map(|component| {
                                            let kind = match component {
                                                C::CustomIdent(_) => "keyword",
                                                C::Image(_) => "image",
                                                C::TransformFunction(_) => "transform-function",
                                                C::TransformList(_) => "transform",
                                                C::Url(_) | C::Color(_) | C::String(_) => "plain",
                                                C::Length(_)
                                                | C::LengthPercentage(_)
                                                | C::Number(_)
                                                | C::Integer(_)
                                                | C::Percentage(_)
                                                | C::Angle(_)
                                                | C::Time(_)
                                                | C::Resolution(_) => "numeric",
                                            };
                                            let serialized = match component {
                                                C::Image(img)
                                                    if parts.len() == 1
                                                        && !matches!(
                                                            img,
                                                            style::values::generics::image::GenericImage::Url(_)
                                                        ) =>
                                                {
                                                    // pyro: preserve specified color keywords in gradient
                                                    // images (e.g. `linear-gradient(red, red)` for WPT
                                                    // `registered-property-value-007.https.html`) when the
                                                    // winning custom property declaration is unparsed CSS.
                                                    let guard = mirror.doc.guard().read();
                                                    let raw = style.rules.as_ref().and_then(|rules| {
                                                        for rule in rules.self_and_ancestors() {
                                                            let Some(source) = rule.style_source() else { continue };
                                                            for decl in source.read(&guard).declarations() {
                                                                if let style::properties::PropertyDeclaration::Custom(c) = decl {
                                                                    if c.name == atom {
                                                                        return match &c.value {
                                                                            style::properties::CustomDeclarationValue::Unparsed(u)
                                                                                if !u.css.contains("var(") =>
                                                                            {
                                                                                Some(u.css.trim().to_string())
                                                                            }
                                                                            _ => None,
                                                                        };
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        None
                                                    });
                                                    raw.unwrap_or_else(|| component.to_css_string())
                                                }
                                                C::Image(_) => component.to_css_string(),
                                                _ => component.clone().to_resolved_value(&context).to_css_string(),
                                            };
                                            (kind, serialized)
                                        })
                                        .collect();
                                    properties.push((prop_name.clone(), PaintWorkletPropValue::Registered(comps)));
                                } else {
                                    properties.push((prop_name.clone(), PaintWorkletPropValue::Custom(v.to_css_string())));
                                }
                            } else {
                                properties.push((prop_name.clone(), PaintWorkletPropValue::Custom(String::new())));
                            }
                        }
                    } else if let Some(serialized) = pyro_dom::stylo::serialize(&style, prop_name) {
                        properties.push((prop_name.clone(), PaintWorkletPropValue::Standard(serialized)));
                    }
                }
            }
            let slot = match bx.slot {
                blitz_dom::PaintWorkletSlot::Background(i) => PaintWorkletSlot::Background(i),
                blitz_dom::PaintWorkletSlot::BorderImage => PaintWorkletSlot::BorderImage,
                blitz_dom::PaintWorkletSlot::Mask(i) => PaintWorkletSlot::Mask(i),
            };
            out.push(PaintWorkletRequest {
                key,
                slot,
                name: bx.name,
                arguments: bx.arguments,
                width: bx.width,
                height: bx.height,
                dpr,
                properties,
            });
        }
        out
    }

    /// The computed style of the element keyed `key` in `page`'s persistent
    /// document as of the last sync; one under `display: none` (which the
    /// traversal does not style) is resolved now. `None`: not mirrored.
    pub fn element_style(
        &self,
        page: u64,
        key: u64,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        self.element_style_resolved(page, key).map(|(style, _)| style)
    }

    /// Resolve the element's unforced computed style (with `forced-colors` suppressed)
    /// for CSS Typed OM `computedStyleMap()`.
    pub fn element_unforced_style(
        &self,
        page: u64,
        key: u64,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        m.doc.resolve_unforced_style(id)
    }

    /// Whether SVG `<filter>` `key` or any descendant has a `:visited` `flood-color`
    /// or `lighting-color` that differs from its unvisited value.
    pub fn svg_filter_visited_differs(&self, page: u64, key: u64) -> Option<bool> {
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        Some(m.doc.svg_filter_visited_differs(id))
    }

    /// [`Renderer::element_style`], and whether it was resolved on demand
    /// (the element is in a `display: none` subtree, so Stylo kept none):
    /// such a style holds until the document changes.
    pub fn element_style_resolved(
        &self,
        page: u64,
        key: u64,
    ) -> Option<(style::servo_arc::Arc<style::properties::ComputedValues>, bool)> {
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        match m.doc.get_node(id)?.primary_styles() {
            Some(s) => Some(((*s).clone(), false)),
            None => {
                let mut caches = m.undisplayed.try_borrow_mut().ok()?;
                m.doc.resolve_undisplayed_style_cached(id, &mut caches).map(|s| (s, true))
            }
        }
    }

    /// Forgets the `display: none` styles resolved on demand for `page`:
    /// its document is about to change (every sync).
    pub fn clear_undisplayed(&self, page: u64) {
        if let Some(m) = self.mirrors.get(&page) {
            if let Ok(mut caches) = m.undisplayed.try_borrow_mut() {
                caches.clear();
            }
        }
    }

    /// Identify an existing generated hit, only within the nominated DOM owner.
    pub fn generated_hit(&mut self, page: u64, owner: u64, x: f64, y: f64) -> Option<pyro_dom::geometry::GeneratedHit> {
        use pyro_dom::geometry::GeneratedHit::*;
        self.unforce_hidden_contents(page);
        let owner_key = owner;
        let scroll = {
            let mirror = self.mirrors.get_mut(&page)?;
            let scroll = mirror.doc.viewport_scroll();
            let owner_id = mirror.node(owner_key)?;
            if let Some(sel) = mirror.doc.transition_pseudo_hit_selector(owner_id, (x + scroll.x) as f32, (y + scroll.y) as f32) {
                return Some(ViewTransition(sel));
            }
            scroll
        };
        let mirror = self.mirrors.get_mut(&page)?;
        let owner = mirror.node(owner_key)?;
        let origin = mirror.doc.get_node(owner)?;
        let (before, after, picker, interest_button) =
            (origin.before(), origin.after(), origin.picker(), origin.interest_button());
        let buttons = origin.scroll_buttons().unwrap_or([None; 4]);
        let has_scroll_button = buttons.iter().any(Option::is_some);
        let has_scroll_marker = origin.scroll_marker().is_some();
        let has_outside_marker = origin.element_data().is_some_and(|e| {
            e.list_item_data().is_some_and(|item| matches!(item.position, blitz_dom::node::ListItemLayoutPosition::Outside(_)))
        });
        let in_top_layer = mirror.doc.is_in_top_layer(owner);
        if before.is_none()
            && after.is_none()
            && picker.is_none()
            && interest_button.is_none()
            && !has_scroll_button
            && !has_scroll_marker
            && !has_outside_marker
            && !in_top_layer
            && !origin.element_data().is_some_and(|e| e.marker_style.is_some() || e.marker_combined_box.is_some())
        {
            return None;
        }
        let hit = mirror.doc.hit((x + scroll.x) as f32, (y + scroll.y) as f32);
        let mut hit_owner_or_descendant = false;
        if let Some(hit) = hit {
            let mut id = hit.node_id;
            if id == owner {
                hit_owner_or_descendant = true;
            }
            let mut marker = false;
            while id != owner {
                if let Some(node) = mirror.doc.get_node(id) {
                    if let Some((pseudo, pseudo_owner)) = node.scroll_pseudo() {
                        if pseudo_owner == owner && pseudo.is_scroll_marker() {
                            return Some(ScrollMarker);
                        }
                    }
                }
                // Never attribute a hit from another DOM element to this owner.
                if mirror.key_of(id).is_some() {
                    break;
                }
                let Some(node) = mirror.doc.get_node(id) else { break };
                let Some(parent) = node.parent else { break };
                let Some(ancestor) = mirror.doc.get_node(parent) else { break };
                if ancestor.element_data().is_some_and(|e| e.marker_style == Some(id) || e.marker_combined_box == Some(id)) {
                    marker = true;
                }
                if parent == owner {
                    hit_owner_or_descendant = true;
                    if before == Some(id) { return Some(if marker { BeforeMarker } else { Before }); }
                    if after == Some(id) { return Some(if marker { AfterMarker } else { After }); }
                    if picker == Some(id) { return Some(PickerSelect); }
                    if interest_button == Some(id) { return Some(InterestButton); }
                    if let Some(dir) = buttons.iter().position(|&b| b == Some(id)) {
                        return Some(ScrollButton(dir as u8));
                    }
                    if marker {
                        return Some(Marker);
                    }
                    break;
                }
                id = parent;
            }
        }
        if has_outside_marker && self.list_marker_owner_at(page, x + scroll.x, y + scroll.y) == Some(owner_key) {
            return Some(Marker);
        }
        let mirror = self.mirrors.get_mut(&page)?;
        if in_top_layer && !hit_owner_or_descendant {
            let inside_owner = mirror.geometry.element_box(&mirror.doc, owner).is_some_and(|b| {
                let (px, py) = if b.fixed { (x, y) } else { (x + scroll.x, y + scroll.y) };
                px >= b.x && px < b.x + b.width && py >= b.y && py < b.y + b.height
            });
            if !inside_owner {
                if let Some((bx, by, bw, bh)) = mirror.doc.backdrop_css_rect(owner) {
                    if x >= bx && x < bx + bw && y >= by && y < by + bh {
                        return Some(Backdrop);
                    }
                }
            }
        }
        None
    }

    pub fn flex_reading_positions(&self, page: u64, owner: u64) -> Vec<(u64, usize, usize)> {
        let Some(mirror) = self.mirrors.get(&page) else { return Vec::new() };
        let items = mirror.node(owner).and_then(|id| mirror.doc.get_node(id)).and_then(|n| n.flex_reading_positions());
        items.into_iter().flatten().filter_map(|&(item, line, index)| {
            Some((mirror.key_of(blitz_dom::NodeId::from_u64(item.into()))?, line, index))
        }).collect()
    }

    /// Mirror only actual DOM owners; anonymous grid items have no focus target.
    pub fn grid_item_starts(&self, page: u64, owner: u64) -> Vec<(u64, u16, u16)> {
        let Some(mirror) = self.mirrors.get(&page) else { return Vec::new() };
        let items = mirror.node(owner).and_then(|id| mirror.doc.get_node(id)).and_then(|node| node.placed_grid_items());
        items.into_iter().flatten().filter_map(|item| {
            let key = mirror.key_of(blitz_dom::NodeId::from_u64(item.node.into()))?;
            Some((key, item.row_start, item.column_start))
        }).collect()
    }

    /// Placed in-flow `grid-lanes` items with track starts and unfragmented local coordinates.
    pub fn grid_lanes_items(&self, page: u64, owner: u64) -> Vec<pyro_dom::geometry::GridLanesItem> {
        let Some(mirror) = self.mirrors.get(&page) else { return Vec::new() };
        let items = mirror.node(owner).and_then(|id| mirror.doc.get_node(id)).and_then(|node| node.placed_grid_items());
        items.into_iter().flatten().filter_map(|item| {
            let child_id = blitz_dom::NodeId::from_u64(item.node.into());
            let key = mirror.key_of(child_id)?;
            let layout = mirror.doc.get_node(child_id)?.final_layout();
            Some(pyro_dom::geometry::GridLanesItem {
                key,
                row_start: item.row_start,
                column_start: item.column_start,
                x: layout.location.x,
                y: layout.location.y,
                width: layout.size.width,
                height: layout.size.height,
            })
        }).collect()
    }

    /// Vertical inset (CSS px) past a scrolling `<fieldset>`'s top border occupied by its rendered `<legend>`.
    pub fn fieldset_legend_extra(&self, page: u64, owner: u64) -> f64 {
        let Some(mirror) = self.mirrors.get(&page) else { return 0.0 };
        let Some(id) = mirror.node(owner) else { return 0.0 };
        crate::geometry::fieldset_legend_extra(&mirror.doc, id)
    }

    pub fn css_animation_frames(&self, page: u64, key: u64, name: &str) -> Option<Vec<pyro_dom::animation::CssKeyframeStep>> {
        let mirror = self.mirrors.get(&page)?;
        mirror.doc.css_animation_frames(mirror.node(key)?, name)
    }

    pub fn transition_animation_frames(&self, page: u64, root: u64, pseudo: &str, name: &str) -> Option<Vec<pyro_dom::animation::CssKeyframeStep>> {
        let mirror = self.mirrors.get(&page)?;
        mirror.doc.transition_animation_frames(mirror.node(root)?, pseudo, name)
    }

    pub fn sampled_font_style(
        &self, page: u64, key: u64, pseudo: Option<&style::selector_parser::PseudoElement>,
        size: Option<&style::properties::ComputedValues>, line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<pyro_dom::timing::StyleSnapshot> {
        let mirror = self.mirrors.get(&page)?;
        mirror.doc.sampled_font_style(mirror.node(key)?, pseudo, size, line_height, root_size)
    }

    pub fn sampled_transition_style(
        &self,
        page: u64,
        key: u64,
        pseudo: Option<&style::selector_parser::PseudoElement>,
        custom_chain: &[(u64, Option<style::selector_parser::PseudoElement>, Vec<(String, String, bool)>)],
        size: Option<&style::properties::ComputedValues>,
        line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<pyro_dom::timing::StyleSnapshot> {
        let mirror = self.mirrors.get(&page)?;
        let node = mirror.node(key)?;
        let mut resolved_chain = Vec::with_capacity(custom_chain.len());
        for (step_key, step_pseudo, vars) in custom_chain {
            resolved_chain.push((mirror.node(*step_key)?, step_pseudo.clone(), vars.clone()));
        }
        mirror.doc.sampled_transition_style(node, pseudo, &resolved_chain, size, line_height, root_size)
    }

    pub fn cascade_transition_effects(
        &self,
        page: u64,
        key: u64,
        pseudo: Option<&style::selector_parser::PseudoElement>,
        base: &style::properties::ComputedValues,
        effects: &[animation::Effect],
    ) -> Option<pyro_dom::timing::StyleSnapshot> {
        let mirror = self.mirrors.get(&page)?;
        let node = mirror.node(key)?;
        mirror.doc.cascade_transition_effects(node, pseudo, base, effects)
    }

    /// The element or pseudo's timing properties with the renderer's suppression rule omitted.
    pub fn element_timing_style(
        &self, page: u64, key: u64, pseudo: Option<&style::selector_parser::PseudoElement>,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let m = self.mirrors.get(&page)?;
        m.doc.style_without_override(m.node(key)?, pseudo, &NO_TRANSITIONS)
    }

    /// The starting style (`@starting-style`) of the element keyed `key` in `page`'s persistent
    /// document, as of the last sync (`blitz_dom::BaseDocument::starting_style`).
    pub fn element_starting_style(
        &self,
        page: u64,
        key: u64,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let m = self.mirrors.get(&page)?;
        m.doc.starting_style(m.node(key)?)
    }

    /// [`Self::element_starting_style`] of the element's `::before` (`pseudo` 1) or `::after` (2).
    pub fn element_pseudo_starting_style(
        &self,
        page: u64,
        key: u64,
        pseudo: u8,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let m = self.mirrors.get(&page)?;
        m.doc.pseudo_starting_style(m.node(key)?, pseudo)
    }

    /// Whether the element keyed `key` in `page`'s persistent document is
    /// outside every `display: none` subtree of the rendered (flat) tree, as
    /// of the last style sync, read from the styles Stylo keeps on the nodes
    /// instead of deriving a computed style per ancestor.
    ///
    /// Stylo styles an element only when its parent is displayed, and drops
    /// the styles under an element it styles `display: none`; an element
    /// moved under a hidden parent keeps its old styles, which the traversal
    /// does not reach. So the walk goes all the way up: some element on the
    /// way with `display: none` hides it. When none is found but an element
    /// on the way has no styles, the styles cannot tell, and this answers
    /// `None`, as it does for elements that are not mirrored or not in the
    /// document.
    pub fn element_displayed(&self, page: u64, key: u64) -> Option<bool> {
        let m = self.mirrors.get(&page)?;
        let mut id = m.node(key)?;
        let mut unstyled = false;
        let start = id;
        loop {
            let node = m.doc.get_node(id)?;
            if !node.is_element() {
                break;
            }
            if !node.flags.is_in_document() {
                return None;
            }
            // A drop-down select's descendants (its options) generate no
            // boxes, as in Chromium's menu list (their `display` stays), unless its picker is
            // open (a customizable select, whose options are laid out below it).
            if id != start
                && !blitz_dom::is_open_base_select(node)
                && node.data.downcast_element().is_some_and(|el| {
                    &*el.name.local == "select" && !blitz_dom::select_is_listbox(el)
                })
            {
                return Some(false);
            }
            match node.primary_styles() {
                Some(s) if s.clone_display().is_none() => return Some(false),
                Some(_) => {}
                None => unstyled = true,
            }
            match node.parent {
                Some(p) => id = p,
                None => break,
            }
        }
        (!unstyled).then_some(true)
    }

    /// pyro: whether `page`'s document records the elements whose
    /// primary style a restyle replaces
    /// (`BaseDocument::set_track_style_changes`); no page, nothing.
    pub fn set_track_style_changes(&mut self, page: u64, on: bool) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.doc.set_track_style_changes(on);
        }
    }

    /// The mirrored elements of `page` whose primary style was replaced since
    /// the last call (while tracked), by render key, with the styles before
    /// and after (`BaseDocument::take_style_changes`); elements no longer
    /// mirrored are left out.
    /// pyro: the keys of the elements whose scroll marker group scrolled to keep its active marker
    /// in view since the last call (blitz-dom `BaseDocument::take_scroll_group_moves`).
    pub fn take_scroll_group_moves(&mut self, page: u64) -> Vec<u64> {
        let Some(m) = self.mirrors.get_mut(&page) else { return Vec::new() };
        let moves = m.doc.take_scroll_group_moves();
        moves.into_iter().filter_map(|id| m.key_of(id)).collect()
    }

    /// pyro: the mirrored elements of `page` whose used `anchor()`/`anchor-size()` values changed
    /// since the last call, by render key, with their values then and now
    /// (`BaseDocument::take_anchor_evals`); elements no longer mirrored are left out.
    pub fn anchor_used(&self, page: u64, key: u64) -> Option<[Option<f32>; blitz_dom::ANCHOR_USED_SLOTS]> {
        let m = self.mirrors.get(&page)?;
        m.doc.anchor_used(m.node(key)?)
    }

    pub fn take_anchor_evals(&mut self, page: u64) -> Vec<(u64, [Option<f32>; blitz_dom::ANCHOR_USED_SLOTS], [Option<f32>; blitz_dom::ANCHOR_USED_SLOTS])> {
        let Some(m) = self.mirrors.get_mut(&page) else { return Vec::new() };
        let evals = m.doc.take_anchor_evals();
        evals.into_iter().filter_map(|e| Some((m.key_of(e.node)?, e.before, e.after))).collect()
    }

    pub fn rendered_try_style(
        &self,
        page: u64,
        key: u64,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let m = self.mirrors.get(&page)?;
        m.doc.rendered_try_style(m.node(key)?)
    }

    pub fn position_try_keys(&self, page: u64) -> Vec<u64> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc.position_try_nodes().into_iter().filter_map(|id| m.key_of(id)).collect()
    }

    pub fn take_style_changes(
        &mut self,
        page: u64,
    ) -> Vec<(
        u64,
        u8,
        style::servo_arc::Arc<style::properties::ComputedValues>,
        style::servo_arc::Arc<style::properties::ComputedValues>,
    )> {
        let Some(m) = self.mirrors.get_mut(&page) else { return Vec::new() };
        let changes = m.doc.take_style_changes();
        changes.into_iter().filter_map(|c| Some((m.key_of(c.node)?, c.pseudo, c.before, c.after))).collect()
    }

    /// The computed style of pseudo-element `pseudo` of the element keyed
    /// `key` in `page`'s persistent document (`getComputedStyle(el,
    /// pseudo)`; see `BaseDocument::pseudo_element_style`, which
    /// `generated_only` is passed to). `None`: not mirrored.
    /// A script `ScrollTimeline` (`subject` `None`) or `ViewTimeline` of `page`, by keys (`source`
    /// `None`: the viewport): its scroll offset now, its start and end offsets and its scroll
    /// container's key (`Some(None)` for the viewport); `None` when inactive (see
    /// `blitz_dom::scroll_timeline::timeline_state`). `axis`: 0 block, 1 inline, 2 x, 3 y; insets as
    /// (0 auto, 1 px, 2 fraction, value).
    pub fn timeline_state(
        &self,
        page: u64,
        source: Option<u64>,
        subject: Option<u64>,
        pseudo: u8,
        axis: u8,
        inset: [(u8, f64); 2],
    ) -> Option<(f64, f64, f64, Option<u64>, (f64, f64), f64, f64)> {
        use blitz_dom::scroll_timeline::InsetValue;
        use style::values::specified::animation::ScrollAxis;
        let m = self.mirrors.get(&page)?;
        let source = match source {
            Some(key) => Some(m.node(key)?),
            None => None,
        };
        let subject = match subject {
            Some(key) => Some(m.node(key)?),
            None => None,
        };
        // (A pseudo-element subject: its box; none generated, inactive.)
        let subject = match (subject, pseudo) {
            (Some(id), 2) => Some(m.doc.get_node(id)?.before()?),
            (Some(id), 3) => Some(m.doc.get_node(id)?.after()?),
            (subject, _) => subject,
        };
        // (4 and up: the axis 0 to 3 of a CSS `scroll(nearest)` timeline, whose `source` is the element
        // it belongs to and which finds its scroll container itself.)
        let nearest = axis >= 4;
        let axis = match axis % 4 {
            1 => ScrollAxis::Inline,
            2 => ScrollAxis::X,
            3 => ScrollAxis::Y,
            _ => ScrollAxis::Block,
        };
        let inset = inset.map(|(kind, v)| match kind {
            1 => InsetValue::Px(v),
            2 => InsetValue::Fraction(v),
            _ => InsetValue::Auto,
        });
        let r = if nearest {
            let target = match (source?, pseudo) {
                (id, 2) => m.doc.get_node(id)?.before()?,
                (id, 3) => m.doc.get_node(id)?.after()?,
                (id, _) => id,
            };
            blitz_dom::scroll_timeline::nearest_timeline_ranges(&m.doc, target, axis)?
        } else {
            blitz_dom::scroll_timeline::timeline_ranges(&m.doc, source, subject, axis, inset)?
        };
        let src = match r.source {
            Some(id) => Some(m.key_of(id)?),
            None => None,
        };
        Some((r.offset, r.start, r.end, src, r.contain, r.subject_size, r.scroll_max))
    }

    pub fn named_timeline(
        &self,
        page: u64,
        target: u64,
        pseudo: u8,
        name: &str,
    ) -> Option<(u64, u8, bool, String, String)> {
        let m = self.mirrors.get(&page)?;
        let mut id = m.node(target)?;
        id = match pseudo {
            2 => m.doc.get_node(id)?.before()?,
            3 => m.doc.get_node(id)?.after()?,
            _ => id,
        };
        let n = m.doc.get_node(id)?;
        let (decl_id, decl_pseudo, is_scroll, axis, inset) =
            blitz_dom::scroll_timeline::named_declaration(&m.doc, n, name)?;
        Some((m.key_of(decl_id)?, decl_pseudo, is_scroll, axis, inset))
    }

    /// pyro: the steps `page`'s `content-visibility: auto` relevance passes took so far
    /// (`BaseDocument::content_visibility_work`; tests bound it).
    #[doc(hidden)]
    pub fn content_visibility_work(&self, page: u64) -> u64 {
        self.mirrors.get(&page).map_or(0, |m| m.doc.content_visibility_work())
    }

    /// pyro: whether `page`'s viewport scrolls from its right edge (`BaseDocument::viewport_scrolls_leftward`).
    pub fn viewport_scrolls_leftward(&self, page: u64) -> Option<bool> {
        Some(self.mirrors.get(&page)?.doc.viewport_scrolls_leftward())
    }

    /// pyro: the `content-visibility: auto` elements of `page`'s persistent document, by key:
    /// whether they skip their contents, and their last remembered size (logical, per axis);
    /// then the other elements a size is remembered for (`contain-intrinsic-size: auto`).
    pub fn content_visibility_state(&self, page: u64) -> Vec<(u64, bool, [Option<f32>; 2])> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc
            .content_visibility_state()
            .into_iter()
            .filter_map(|(id, skipped, size)| Some((m.key_of(id)?, skipped, size)))
            .collect()
    }

    /// pyro: the `content-visibility: auto` elements of `page`'s persistent document whose
    /// relevance was determined, by key, and whether they skip their contents
    /// (`BaseDocument::content_visibility_auto_states`).
    pub fn content_visibility_auto_states(&self, page: u64) -> Vec<(u64, bool)> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc
            .content_visibility_auto_states()
            .into_iter()
            .filter_map(|(id, skipped)| Some((m.key_of(id)?, skipped)))
            .collect()
    }

    /// pyro: whether the element keyed `key` of `page`'s persistent document skips its contents
    /// as `content-visibility: auto` determined (`ancestors`: or one of its ancestors does)
    /// (`BaseDocument::content_visibility_skipped`).
    pub fn content_visibility_skipped(&self, page: u64, key: u64, ancestors: bool) -> bool {
        let Some(m) = self.mirrors.get(&page) else { return false };
        m.node(key).is_some_and(|id| m.doc.content_visibility_skipped(id, ancestors))
    }

    /// pyro: renders the contents `content-visibility: auto` skips around the element keyed `key`
    /// in `page`'s persistent document, laying it out again (`BaseDocument::force_content_visibility`).
    /// pyro: a rendering frame of `page` starts: what queries forced to render since the last one
    /// is rendered as relevance gives it now, determined on the current layout before the
    /// frame's callbacks change anything (Chrome determines it at every frame: WPT css-contain
    /// `content-visibility-vs-scrollIntoView-002`). Whether anything was forced.
    pub fn content_visibility_frame(&mut self, page: u64) -> bool {
        let Some(m) = self.mirrors.get_mut(&page) else { return false };
        m.doc.commit_anchor_frame();
        // (The anchors positioned boxes use hold their ancestors relevant from this frame on: a
        // change determines relevance again, `BaseDocument::commit_cv_anchor_frame`.)
        let anchors_changed = m.doc.commit_cv_anchor_frame();
        // (Also when the page scrolled since relevance was last determined: nothing else lays the
        // document out for a scroll alone. The time is the mirror's, 0: animations are sampled in.)
        if !anchors_changed && !m.doc.has_content_visibility_forcing() && !m.doc.content_visibility_stale() {
            return false;
        }
        m.doc.clear_content_visibility_forcing();
        m.doc.resolve(0.0);
        true
    }

    /// pyro: whether some element of `page`'s persistent document may remember a size
    /// (`BaseDocument::has_remembered_size_candidates`).
    pub fn has_remembered_size_candidates(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.has_remembered_size_candidates())
    }

    /// pyro: `page`'s rendering update reached its ResizeObserver step: its elements with
    /// `contain-intrinsic-size: auto` remember their sizes (`BaseDocument::record_remembered_sizes`)
    /// on the current layout when `synced` (it is the page's), else at the end of the next layout
    /// (`BaseDocument::request_remembered_sizes`): nothing is laid out for them here.
    pub fn record_remembered_sizes(&mut self, page: u64, synced: bool) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            if synced {
                m.doc.record_remembered_sizes();
            } else {
                m.doc.request_remembered_sizes();
            }
        }
    }

    /// pyro: the steps `page`'s remembered sizes took so far (`BaseDocument::remembered_size_work`;
    /// tests bound it).
    #[doc(hidden)]
    pub fn remembered_size_work(&self, page: u64) -> u64 {
        self.mirrors.get(&page).map_or(0, |m| m.doc.remembered_size_work())
    }

    pub fn force_content_visibility(&mut self, page: u64, key: u64) -> bool {
        let Some(m) = self.mirrors.get_mut(&page) else { return false };
        let Some(node) = m.node(key) else { return false };
        if !m.doc.force_content_visibility(node) {
            return false;
        }
        m.doc.resolve(0.0);
        true
    }

    /// pyro: lays out the contents the `content-visibility: hidden` ancestors of the element keyed
    /// `key` skip, in `page`'s persistent document, for a geometry query that needs its box
    /// (`BaseDocument::force_hidden_contents`), with any `auto` ancestor inside them that skips
    /// its own: one layout for both. Still not painted (a capture clears the forcing before it
    /// lays out) nor hit (`Self::unforce_hidden_contents`). Whether any were skipped.
    pub fn force_hidden_contents(&mut self, page: u64, key: u64) -> bool {
        self.force_hidden_contents_at(page, key, false)
    }

    /// [`Self::force_hidden_contents`], with `include_self` the element's own contents too (a
    /// query of its scrolling area).
    pub fn force_hidden_contents_at(&mut self, page: u64, key: u64, include_self: bool) -> bool {
        let Some(m) = self.mirrors.get_mut(&page) else { return false };
        let Some(node) = m.node(key) else { return false };
        if !m.doc.force_hidden_contents_at(node, include_self) {
            return false;
        }
        m.doc.force_content_visibility(node);
        m.doc.resolve(0.0);
        true
    }

    /// pyro: before a hit test of `page`: the `content-visibility: hidden` contents a geometry
    /// query laid out are skipped again (`BaseDocument::clear_hidden_forcing`), so no hit finds
    /// them. Nothing to do (no layout) when none were forced.
    fn unforce_hidden_contents(&mut self, page: u64) {
        let Some(m) = self.mirrors.get_mut(&page) else { return };
        if !m.doc.clear_hidden_forcing() {
            return;
        }
        m.doc.resolve(0.0);
    }

    pub fn element_pseudo_style(
        &self,
        page: u64,
        key: u64,
        pseudo: &style::selector_parser::PseudoElement,
        generated_only: bool,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let m = self.mirrors.get(&page)?;
        let origin = m.node(key)?;
        if pseudo.transition_argument().is_some() || *pseudo == style::selector_parser::PseudoElement::ViewTransition {
            if let Some(style) = m.doc.transition_box_style(origin, pseudo) { return Some(style); }
        }
        m.doc.pseudo_element_style(origin, pseudo, generated_only)
    }

    /// Byte length of `key`'s first laid-out inline line, if it has inline layout.
    pub fn first_line_text_len(&self, page: u64, key: u64) -> Option<usize> {
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        let node = m.doc.get_node(id)?;
        let inline = node.element_data()?.inline_layout_data.as_ref()?;
        inline.layout.lines().next().map(|l| l.text_range().end)
    }

    /// The alternative text of `key`'s `::before` (`before`) or `::after` when it reads a
    /// counter (`content: "" / counter(x)`), as of the last sync.
    pub fn generated_alt_text(&self, page: u64, key: u64, before: bool) -> Option<String> {
        let m = self.mirrors.get(&page)?;
        m.doc.generated_alt_text(m.node(key)?, before)
    }

    /// The resolved text of `key`'s `::marker`, as of the last sync.
    pub fn generated_marker_text(&self, page: u64, key: u64) -> Option<String> {
        let m = self.mirrors.get(&page)?;
        m.doc.marker_text(m.node(key)?)
    }

    /// The key of the element a hit at document point (`x`, `y`) of `page` lands on through a
    /// running view transition's pseudo-elements (`BaseDocument::transition_pseudo_hit`).
    pub fn transition_pseudo_owner_at(&mut self, page: u64, x: f64, y: f64) -> Option<u64> {
        let m = self.mirrors.get_mut(&page)?;
        let owner = m.doc.transition_pseudo_hit(x as f32, y as f32)?;
        m.key_of(owner)
    }

    /// The keys of the elements `page`'s running view transitions paint as pseudo-elements instead
    /// of themselves (`BaseDocument::transition_hidden_elements`).
    pub fn transition_hidden_elements(&self, page: u64) -> Vec<u64> {
        let Some(m) = self.mirrors.get(&page) else { return Vec::new() };
        m.doc.transition_hidden_elements().into_iter().filter_map(|id| m.key_of(id)).collect()
    }

    /// The used `width` / `height` of a view-transition pseudo-element of the transition rooted at
    /// the element keyed `key` (`BaseDocument::transition_box_used_size`).
    pub fn transition_pseudo_used_size(
        &self,
        page: u64,
        key: u64,
        pseudo: &style::selector_parser::PseudoElement,
        property: &str,
    ) -> Option<String> {
        if pseudo.transition_argument().is_none() && *pseudo != style::selector_parser::PseudoElement::ViewTransition {
            return None;
        }
        let m = self.mirrors.get(&page)?;
        m.doc.transition_box_used_size(m.node(key)?, pseudo, property)
    }

    /// The used `width` / `height` of an outside `::marker` box of the list item keyed `key`
    /// (`ListItemLayoutPosition::Outside`; CSS Pseudo-Elements 4 / WPT `marker-computed-size`).
    pub fn marker_used_size(&self, page: u64, key: u64, property: &str) -> Option<String> {
        use blitz_dom::node::{ListItemLayoutPosition, Marker};
        use style::values::generics::counters::{Content, ContentItem};
        let m = self.mirrors.get(&page)?;
        let id = m.node(key)?;
        let list_item_data = m.doc.get_node(id)?.element_data()?.list_item_data();
        let item = list_item_data.as_deref()?;
        let marker_style = m.doc.pseudo_element_style(id, &style::selector_parser::PseudoElement::Marker, true);
        if marker_style
            .as_ref()
            .is_some_and(|s| matches!(s.get_counters().content, Content::None))
        {
            return None;
        }
        let ListItemLayoutPosition::Outside(ref layout) = item.position else {
            return None;
        };
        let scale = layout.scale().max(1e-6);
        let descent = layout
            .lines()
            .next()
            .map_or(0.0, |line| {
                let lm = line.metrics();
                (lm.line_height - lm.baseline).max(0.0) / scale
            });
        let mixed_items = marker_style.as_ref().and_then(|ms| {
            let Content::Items(items) = &ms.get_counters().content else { return None };
            let active = &items.items[..items.alt_start.min(items.items.len())];
            active
                .iter()
                .any(|it| matches!(it, ContentItem::Image(_)))
                .then_some((ms, active))
        });
        let (w, h) = if let Some((ms, active)) = mixed_items {
            let mut text = String::new();
            let mut img_w = 0.0_f32;
            let mut img_h_max = 0.0_f32;
            for it in active {
                match it {
                    ContentItem::String(s) => text.push_str(s),
                    ContentItem::Image(img) => {
                        let (iw, ih) = marker_content_image_size(&m.doc, &item.marker, img)?;
                        img_w += iw;
                        img_h_max = img_h_max.max(ih);
                    }
                    _ => {}
                }
            }
            let text_w = if text.is_empty() {
                0.0
            } else {
                measure_marker_text_width(layout, ms, scale, &text)
            };
            (text_w + img_w, (img_h_max + descent).max(layout.height() / scale))
        } else {
            match item.marker {
                Marker::Image { width, height } => (width, (height + descent).max(layout.height() / scale)),
                Marker::Char(_) | Marker::String(_) => (layout.full_width() / scale, layout.height() / scale),
            }
        };
        let px = if property == "width" { w } else { h };
        px.is_finite()
            .then(|| format!("{}px", pyro_dom::computed::fmt_num(f64::from(px))))
    }
}

fn outside_marker_quads(m: &mirror::Mirror, id: blitz_dom::NodeId) -> Option<BoxQuads> {
    use blitz_dom::node::{ListItemLayoutPosition, Marker};
    let node = m.doc.get_node(id)?;
    let list_item_data = node.element_data()?.list_item_data();
    let item = list_item_data.as_deref()?;
    let ListItemLayoutPosition::Outside(ref layout) = item.position else { return None };
    let style = node.primary_styles()?;
    let b = m.geometry.element_box(&m.doc, id)?;
    let scale = layout.scale().max(1e-6);
    let (w, h, gap) = match item.marker {
        Marker::Image { width, height } => (f64::from(width), f64::from(height), f64::from(item.image_gap)),
        Marker::Char(_) => (f64::from(layout.full_width() / scale), f64::from(layout.height() / scale), 8.0),
        Marker::String(_) => (f64::from(layout.full_width() / scale), f64::from(layout.height() / scale), 0.0),
    };
    let rtl = !style.writing_mode.is_bidi_ltr();
    let x = if rtl { b.x + b.width + gap } else { b.x - (w + gap) };
    let y = b.y + b.border[0] + b.padding[0];
    Some(BoxQuads {
        border: [x, y, x + w, y, x + w, y + h, x, y + h],
        transformed: false,
        border_widths: [0.0; 4],
        padding: [0.0; 4],
        margin: [0.0; 4],
        width: w,
        height: h,
        fragments: Vec::new(),
        fixed: b.fixed,
    })
}

impl Renderer {

    /// `false` while no element of `page`'s persistent document has been
    /// styled with a generated `::before` / `::after`: then
    /// [`Renderer::element_pseudo_style`] with `generated_only` answers
    /// `None` for every element.
    pub fn may_have_generated_before_after(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.doc.may_have_generated_before_after())
    }

    pub fn element_has_generated_before_after(&self, page: u64, key: u64) -> bool {
        let Some(m) = self.mirrors.get(&page) else { return false };
        let Some(id) = m.node(key) else { return false };
        m.doc.element_has_generated_before_after(id)
    }

    /// The box of the element keyed `key` in `page`'s persistent document,
    /// as of the last [`Renderer::sync_layout`] (see [`LayoutBox`]).
    pub fn element_box(&self, page: u64, key: u64) -> Option<LayoutBox> {
        let m = self.mirrors.get(&page)?;
        m.geometry.element_box(&m.doc, m.node(key)?)
    }

    /// Whether a `@container` condition prelude matches for the element keyed `key`.
    pub fn container_matches(&self, page: u64, key: u64, condition: &str) -> Option<bool> {
        let m = self.mirrors.get(&page)?;
        Some(m.doc.container_matches(m.node(key)?, condition))
    }

    /// The CSS boxes of the element keyed `key` in `page`'s persistent
    /// document as quads, as of the last [`Renderer::sync_layout`] (see
    /// [`BoxQuads`]).
    pub fn element_quads(&self, page: u64, key: u64) -> Option<BoxQuads> {
        let m = self.mirrors.get(&page)?;
        if let Some(id) = m.node(key) {
            if let Some(q) = m.geometry.element_quads(&m.doc, id) {
                return Some(q);
            }
        }
        let ext_tag = (key >> 54) & 0x1f;
        if matches!(ext_tag, 8..=10) {
            let base_id = m.node(key & !(0x1f << 54))?;
            let target_id = match ext_tag {
                8 => base_id,
                9 => m.doc.get_node(base_id)?.before()?,
                _ => m.doc.get_node(base_id)?.after()?,
            };
            return outside_marker_quads(m, target_id);
        }
        None
    }

    pub fn transition_pseudo_quads(
        &self,
        page: u64,
        key: u64,
        pseudo: &style::selector_parser::PseudoElement,
    ) -> Option<BoxQuads> {
        let m = self.mirrors.get(&page)?;
        let origin = m.node(key)?;
        let (node_id, is_root) = m.doc.transition_pseudo_node(origin, pseudo)?;
        let node = m.doc.get_node(node_id)?;
        let l = node.final_layout();
        let pos = node.absolute_position(0.0, 0.0);
        let (ox, oy) = if is_root {
            (0.0_f64, 0.0_f64)
        } else {
            let b = m.geometry.element_box(&m.doc, origin)?;
            (b.x, b.y)
        };
        let x = ox + pos.x as f64;
        let y = oy + pos.y as f64;
        let w = l.size.width as f64;
        let h = l.size.height as f64;
        let border = [l.border.top as f64, l.border.right as f64, l.border.bottom as f64, l.border.left as f64];
        let padding = [l.padding.top as f64, l.padding.right as f64, l.padding.bottom as f64, l.padding.left as f64];
        let margin = [l.margin.top as f64, l.margin.right as f64, l.margin.bottom as f64, l.margin.left as f64];
        Some(BoxQuads {
            border: [x, y, x + w, y, x + w, y + h, x, y + h],
            transformed: false,
            border_widths: border,
            padding,
            margin,
            width: w,
            height: h,
            fragments: Vec::new(),
            fixed: is_root,
        })
    }

    /// pyro: how the box `key` under a transform answers a hit test at `(x, y)` (document CSS px):
    /// see `Geometry::hit_plane`. The context root is by its key. `None`: no transform other than
    /// a translation applies to it, or it is unknown.
    pub fn hit_plane(&self, page: u64, key: u64, x: f64, y: f64) -> Option<(bool, Option<(u64, f64)>)> {
        let m = self.mirrors.get(&page)?;
        let (inside, depth) = m.geometry.hit_plane(&m.doc, m.node(key)?, x, y)?;
        Some((inside, depth.and_then(|(root, z)| Some((m.key_of(root)?, z)))))
    }

    /// pyro: whether `(x, y)` (document CSS px, as the box is placed) is inside the shape `shape`
    /// of the element `key` (see `Geometry::hit_shape`); `true` when it has none or is unknown.
    pub fn hit_shape(&self, page: u64, key: u64, shape: HitShape, x: f64, y: f64) -> bool {
        let Some(m) = self.mirrors.get(&page) else { return true };
        m.node(key).is_none_or(|id| m.geometry.hit_shape(&m.doc, id, shape, x, y))
    }

    pub fn overflowing_text_hits(&self, page: u64, key: u64, border: [f64; 4]) -> Vec<[f64; 4]> {
        let Some(mirror) = self.mirrors.get(&page) else { return Vec::new() };
        let Some(id) = mirror.node(key) else { return Vec::new() };
        let [left, top, width, height] = border;
        mirror.geometry.overflowing_text_hits(&mirror.doc, id, kurbo::Rect::new(left, top, left + width, top + height))
            .into_iter().map(|rect| [rect.x0, rect.y0, rect.width(), rect.height()]).collect()
    }

    /// Hit regions of a fragmented box in document CSS pixels. Unlike CSSOM border rects,
    /// these only include the part reachable through the owning fragment's hit traversal.
    pub fn element_fragments(&self, page: u64, key: u64) -> Option<Vec<[f64; 4]>> {
        let m = self.mirrors.get(&page)?;
        let (g, id) = (&m.geometry, m.node(key)?);
        let node = m.doc.get_node(id)?;
        if !g.in_layout_tree(&m.doc, id) {
            if let Some(pieces) = g.row_or_group_pieces(&m.doc, id, true) {
                return Some(pieces.into_iter().map(|r| [r.x0, r.y0, r.width(), r.height()]).collect());
            }
            let quads = g.element_quads(&m.doc, id)?;
            if quads.fragments.len() > 1 {
                let rects = quads
                    .fragments
                    .iter()
                    .map(|q| {
                        let min_x = q[0].min(q[2]).min(q[4]).min(q[6]);
                        let max_x = q[0].max(q[2]).max(q[4]).max(q[6]);
                        let min_y = q[1].min(q[3]).min(q[5]).min(q[7]);
                        let max_y = q[1].max(q[3]).max(q[5]).max(q[7]);
                        [min_x, min_y, max_x - min_x, max_y - min_y]
                    })
                    .collect();
                return Some(rects);
            }
            return None;
        }
        if !m.doc.has_multicol() {
            return None;
        }
        if !node.plane_3d().is_some_and(geometry::is_projective_plane) && g.projective(&m.doc, id).is_some() {
            return None;
        }
        let pieces = g.column_rects(&m.doc, id, true)?;
        Some(pieces.into_iter().map(|r| [r.x0, r.y0, r.width(), r.height()]).collect())
    }

    /// pyro: whether `page`'s persistent document may have boxes split across multiple fragments
    /// (multi-column containers, repeated table sections, or multi-line inline elements).
    pub fn has_fragmented_boxes(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some()
    }

    /// The element keyed `key` and its ancestors as Blitz laid them out
    /// (diagnostics).
    pub fn describe_element(&self, page: u64, key: u64) -> Option<String> {
        let m = self.mirrors.get(&page)?;
        Some(geometry::describe(&m.doc, m.node(key)?))
    }

    /// Every element's box ([`Renderer::element_box`]) after
    /// [`Renderer::sync_layout`], and the document's scroll size (the words:
    /// [`Renderer::page_words`]).
    pub fn layout_boxes(&mut self, snap: &Snapshot, fetcher: &Arc<dyn Fetcher>) -> Result<LayoutBoxes, RenderError> {
        let timings = self.sync_layout(snap, fetcher)?;
        let page = snap.live.as_ref().map(|l| l.page).unwrap_or_default();
        let mut out = self.page_layout(page).ok_or(RenderError::NoElement)?;
        out.timings = Timings { scene: out.timings.scene, ..timings };
        Ok(out)
    }

    /// `page`'s persistent document as last synced: every element's box
    /// ([`Renderer::element_box`]), the sticky elements and the document's
    /// scroll size (at least the viewport). The words, which cost a pass
    /// over every line, are [`Renderer::page_words`]'s.
    pub fn page_layout(&self, page: u64) -> Option<LayoutBoxes> {
        let t = Instant::now();
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        let doc = &m.doc;
        let mut boxes = Vec::new();
        let mut sticky = Vec::new();
        // Tree order (paint order among equals for hit testing).
        let mut stack: Vec<_> = doc.try_root_element().map(|root| root.id).into_iter().collect();
        let mut children: Vec<blitz_dom::NodeId> = Vec::new();
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else { continue };
            if !node.is_element() {
                continue;
            }
            // Not rendered (display: none, or inside it: never styled) has no box here or below.
            let Some(styles) = node.primary_styles() else { continue };
            let display = styles.clone_display();
            if display.is_none() {
                continue;
            }
            // (The items of a flex or grid container in order-modified document order: the paint order.)
            if node.children.len() > 1 {
                let ordered = matches!(
                    display.inside(),
                    style::values::specified::box_::DisplayInside::Flex
                        | style::values::specified::box_::DisplayInside::Grid
                        | style::values::specified::box_::DisplayInside::GridLanes
                ) && node.children.iter().any(|&c| doc.get_node(c).is_some_and(|n| n.order() != 0));
                if ordered {
                    children.clear();
                    children.extend_from_slice(&node.children);
                    children.sort_by_cached_key(|&c| doc.get_node(c).map_or(0, |n| n.order()));
                    stack.extend(children.iter().rev().copied());
                } else {
                    stack.extend(node.children.iter().rev().copied());
                }
            } else if let Some(&only) = node.children.first() {
                stack.push(only);
            }
            drop(styles);
            let (Some(key), Some(b)) = (m.key_of(id), g.element_box(doc, id)) else { continue };
            if b.position == BoxPosition::Sticky {
                let (mut s, cb) = g.sticky_box(doc, id);
                s.cb = cb.and_then(|cb| m.key_of(cb));
                sticky.push((key, s));
            }
            boxes.push((key, b));
        }
        let (document_width, document_height) = self.document_size(page)?;
        Some(LayoutBoxes {
            boxes,
            sticky,
            document_width,
            document_height,
            timings: Timings { scene: t.elapsed(), ..Timings::default() },
        })
    }

    /// Every word of every text node of `page`'s persistent document as
    /// last synced (by the node's key), in layout order.
    pub fn page_words(&self, page: u64) -> Option<Vec<(u64, TextWord)>> {
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        Some(g.text_words(&m.doc).into_iter().filter_map(|w| Some((m.key_of(w.node)?, w))).collect())
    }

    /// [`Renderer::page_words`] for the text nodes below the element `key`
    /// (with others: see `Geometry::subtree_words`), reading only the inline
    /// formatting contexts in and around it. `None`: not a node of the page.
    pub fn subtree_words(&self, page: u64, key: u64) -> Option<Vec<(u64, TextWord)>> {
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        let within = m.node(key)?;
        Some(g.subtree_words(&m.doc, within).into_iter().filter_map(|w| Some((m.key_of(w.node)?, w))).collect())
    }

    /// Zero-alloc visitor variant of [`Self::page_layout`]: streams `(key, box)` and
    /// `(key, sticky)` directly to callbacks and returns `(document_width, document_height, scene_duration)`.
    pub fn visit_page_layout(
        &self,
        page: u64,
        on_box: &mut dyn FnMut(u64, LayoutBox),
        on_sticky: &mut dyn FnMut(u64, StickyBox),
    ) -> Option<(f64, f64, std::time::Duration)> {
        let t = Instant::now();
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        let doc = &m.doc;
        let mut stack: Vec<_> = doc.try_root_element().map(|root| root.id).into_iter().collect();
        let mut children: Vec<blitz_dom::NodeId> = Vec::new();
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else { continue };
            if !node.is_element() {
                continue;
            }
            let Some(styles) = node.primary_styles() else { continue };
            let display = styles.clone_display();
            if display.is_none() {
                continue;
            }
            if node.children.len() > 1 {
                let ordered = matches!(
                    display.inside(),
                    style::values::specified::box_::DisplayInside::Flex
                        | style::values::specified::box_::DisplayInside::Grid
                        | style::values::specified::box_::DisplayInside::GridLanes
                ) && node.children.iter().any(|&c| doc.get_node(c).is_some_and(|n| n.order() != 0));
                if ordered {
                    children.clear();
                    children.extend_from_slice(&node.children);
                    children.sort_by_cached_key(|&c| doc.get_node(c).map_or(0, |n| n.order()));
                    stack.extend(children.iter().rev().copied());
                } else {
                    stack.extend(node.children.iter().rev().copied());
                }
            } else if let Some(&only) = node.children.first() {
                stack.push(only);
            }
            drop(styles);
            let (Some(key), Some(b)) = (m.key_of(id), g.element_box(doc, id)) else { continue };
            if b.position == BoxPosition::Sticky {
                let (mut s, cb) = g.sticky_box(doc, id);
                s.cb = cb.and_then(|cb| m.key_of(cb));
                on_sticky(key, s);
            }
            on_box(key, b);
        }
        let (document_width, document_height) = self.document_size(page)?;
        Some((document_width, document_height, t.elapsed()))
    }

    /// Zero-alloc visitor variant of [`Self::page_words`].
    pub fn visit_page_words(&self, page: u64, on_word: &mut dyn FnMut(u64, TextWord)) -> Option<()> {
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        g.visit_text_words(&m.doc, |w| {
            if let Some(key) = m.key_of(w.node) {
                on_word(key, w);
            }
        });
        Some(())
    }

    /// Zero-alloc visitor variant of [`Self::subtree_words`].
    pub fn visit_subtree_words(&self, page: u64, key: u64, on_word: &mut dyn FnMut(u64, TextWord)) -> Option<()> {
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        let within = m.node(key)?;
        g.visit_subtree_words(&m.doc, within, |w| {
            if let Some(key) = m.key_of(w.node) {
                on_word(key, w);
            }
        });
        Some(())
    }

    /// The `position: sticky` elements of `page`'s persistent document as
    /// last synced (by key, with their sticky inputs): the set Blitz's style
    /// traversal keeps, not a pass over the document.
    /// [`Self::sticky_elements`]' entry for the element keyed `key`, alone:
    /// `None` unless it is a displayed `position: sticky` element. A rect
    /// query needs only its ancestors', not every sticky box of the page.
    pub fn sticky_element(&self, page: u64, key: u64) -> Option<StickyBox> {
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        let doc = &m.doc;
        let id = m.node(key)?;
        let node = doc.get_node(id)?;
        if !node.is_element() || !node.primary_styles().is_some_and(|s| !s.clone_display().is_none()) {
            return None;
        }
        let b = g.element_box(doc, id)?;
        (b.position == BoxPosition::Sticky).then(|| {
            let (mut s, cb) = g.sticky_box(doc, id);
            s.cb = cb.and_then(|cb| m.key_of(cb));
            s
        })
    }

    pub fn sticky_elements(&self, page: u64) -> Option<Vec<(u64, StickyBox)>> {
        let m = self.mirrors.get(&page)?;
        let g = &m.geometry;
        let doc = &m.doc;
        let mut out: Vec<(u64, StickyBox)> = doc
            .sticky_node_ids()
            .filter_map(|id| {
                let node = doc.get_node(id)?;
                if !node.is_element() || !node.primary_styles().is_some_and(|s| !s.clone_display().is_none()) {
                    return None;
                }
                let key = m.key_of(id)?;
                let b = g.element_box(doc, id)?;
                (b.position == BoxPosition::Sticky).then(|| {
                    let (mut s, cb) = g.sticky_box(doc, id);
                    s.cb = cb.and_then(|cb| m.key_of(cb));
                    (key, s)
                })
            })
            .collect();
        out.sort_by_key(|(key, _)| *key);
        Some(out)
    }

    /// The elements of `page`'s persistent document whose box may hold
    /// `probe`, and their ancestors, in tree order (see [`HitVisit`] and
    /// `hit`): what pyro-dom hit-tests instead of every element's box.
    /// `shifted`: the keys of the elements pyro-dom moves (scrolled
    /// containers, sticky boxes), `offset`: how far it moves any element.
    /// `None` while the document's hit bounds are stale: call
    /// [`Self::ensure_hit_bounds`] first.
    pub fn hit_candidates(
        &self,
        page: u64,
        probe: &HitProbe,
        offset: &dyn Fn(u64) -> (f64, f64),
        shifted: &[u64],
    ) -> Option<Vec<HitVisit>> {
        let m = self.mirrors.get(&page)?;
        if m.doc.hit_overflow_is_stale() {
            return None;
        }
        Some(hit::candidates(&m.geometry, m, probe, offset, shifted))
    }

    /// Brings the hit bounds of `page`'s persistent document up to date with
    /// its last sync (`BaseDocument::ensure_hit_overflow`: a sync only marks
    /// them stale), for [`Self::hit_candidates`].
    pub fn ensure_hit_bounds(&mut self, page: u64) {
        self.unforce_hidden_contents(page);
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.doc.ensure_hit_overflow();
        }
    }

    /// pyro: the space `page`'s viewport's shown classic scrollbars take (the vertical one's width,
    /// the horizontal one's height), as last laid out: the root's `clientWidth`/`clientHeight`
    /// are the viewport less these (Chrome: a `scrollbar-gutter: stable` gutter alone takes none).
    pub fn viewport_scrollbar_sizes(&self, page: u64) -> (f64, f64) {
        let Some(m) = self.mirrors.get(&page) else { return (0.0, 0.0) };
        let bars = m.doc.viewport_scrollbars;
        (if bars.shown.y { bars.thickness.width.into() } else { 0.0 }, if bars.shown.x { bars.thickness.height.into() } else { 0.0 })
    }

    /// pyro: `page`'s viewport's classic scrollbar gutters (left, top, right, bottom; CSS px), as
    /// last laid out; `None` when it has none.
    pub fn viewport_gutters(&self, page: u64) -> Option<[f64; 4]> {
        let bars = self.mirrors.get(&page)?.doc.viewport_scrollbars;
        let g = bars.gutters;
        bars.any().then(|| [g.left, g.top, g.right, g.bottom].map(f64::from))
    }

    /// `page`'s document scroll size (at least the viewport), as last synced.
    pub fn document_size(&self, page: u64) -> Option<(f64, f64)> {
        let m = self.mirrors.get(&page)?;
        let doc = &m.doc;
        // pyro: less the viewport's shown classic scrollbars (Chrome's root `scrollWidth`).
        let (width, height) = self.viewport_scrollbar_sizes(page);
        let (vw, vh) = (m.viewport.0 as f64 - width, m.viewport.1 as f64 - height);
        // (`BaseDocument::document_scroll_size`, which its viewport's scroll timelines use too.)
        Some(doc.document_scroll_size((vw, vh)))
    }

    /// pyro: `page`'s document content size, as last synced: the root element's border box and its
    /// scrollable overflow, not widened to the viewport (`BaseDocument::document_content_size`; a
    /// responsively embedded document's natural size, css-sizing-4).
    pub fn document_content_size(&self, page: u64) -> Option<(f64, f64)> {
        self.mirrors.get(&page)?.doc.document_content_size()
    }

    /// Whether a style rule of `page`'s document depends on `:active`
    /// (Stylo's state dependencies, kept as sheets are flushed). `None`:
    /// not mirrored.
    pub fn styles_depend_on_active(&self, page: u64) -> Option<bool> {
        Some(self.mirrors.get(&page)?.doc.author_style_depends_on_state(style_dom::ElementState::ACTIVE))
    }

    /// Whether any element of `page`'s document is `position: sticky`.
    pub fn has_sticky(&self, page: u64) -> bool {
        self.mirrors.get(&page).is_some_and(|m| m.geometry.has_sticky(&m.doc))
    }

    /// The keys of the elements at viewport point (`x`, `y`) of `page`'s
    /// persistent document, topmost first (`document.elementsFromPoint`;
    /// the first is `elementFromPoint`'s).
    pub fn elements_from_point(&mut self, page: u64, x: f64, y: f64) -> Vec<u64> {
        self.unforce_hidden_contents(page);
        let Some(m) = self.mirrors.get_mut(&page) else { return Vec::new() };
        let mut out = Vec::new();
        let mut cur = m.doc.element_from_point(x as f32, y as f32);
        while let Some(id) = cur {
            if let Some(k) = m.key_of(id) {
                out.push(k);
            }
            cur = m.doc.get_node(id).and_then(|n| n.parent);
        }
        out
    }

    /// The document as a PDF: one page per element matching
    /// `opts.page_selector` (its border box, CSS px * 0.75 = pt), or the
    /// document cut into `opts.paper` sized pages when none matches.
    pub fn print_pdf(
        &mut self,
        snap: &Snapshot,
        fetcher: &Arc<dyn Fetcher>,
        opts: &PdfOptions,
    ) -> Result<PdfOutput, RenderError> {
        let mut timings = Timings::default();
        let dpr = snap.device_scale_factor.clamp(0.1, 16.0);
        let mut fresh = None;
        let mut cache = std::mem::take(&mut self.pdf_cache);
        let out = match self.prepare(snap, fetcher, &mut fresh, &mut timings, false) {
            Ok((doc, _, _)) => print_document(doc, (snap.width, snap.height), dpr, opts, timings, &mut cache),
            Err(e) => Err(e),
        };
        self.pdf_cache = cache;
        out
    }

    /// [`Renderer::print_pdf`] of `page`'s persistent document as it is
    /// (brought up to date by [`Renderer::sync_layout`] or
    /// [`Renderer::sync_delta`]): the document layout queries were answered
    /// from is the one printed. `viewport`: CSS px; `dpr`: device scale.
    pub fn print_pdf_page(
        &mut self,
        page: u64,
        viewport: (u32, u32),
        dpr: f64,
        opts: &PdfOptions,
    ) -> Result<PdfOutput, RenderError> {
        let paint = self.paint_pdf_page(page, viewport, dpr, opts)?;
        write_pdf(paint, &mut self.pdf_cache)
    }

    /// Updates the visited-URL set on `page`'s live document (no-op if unchanged).
    /// If visited state changed, invalidates `live_fb_meta` and re-resolves so
    /// `:visited` styles are current before painting.
    pub fn set_page_visited_urls(&mut self, page: u64, urls: &[String]) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            if m.doc.set_visited_urls(urls) {
                m.live_fb_meta = None;
                crate::color_profile::with_document_color_profiles(&mut m.doc, |doc| doc.resolve(0.0));
            }
        }
    }

    /// Rasterizes a full `Painted` scene on `RenderWorker`, optionally caching the
    /// resulting framebuffer in `self.live_fb` for subsequent `DirtyTile` updates.
    pub fn raster_live_capture(
        &mut self,
        painted: Painted,
        backend: Backend,
        cache_fb_page: Option<u64>,
    ) -> (RgbaImage, u64, Timings) {
        let scene_hash = painted.hash;
        let (image, timings) = self.raster(painted, backend);
        if let Some(page) = cache_fb_page.filter(|_| backend == Backend::Cpu) {
            self.cache_live_fb_from_image(page, scene_hash, &image);
        }
        (image, scene_hash, timings)
    }

    /// Caches `image` in `self.live_fb` for `page` and `scene_hash`, reusing the
    /// existing pixel allocation when available.
    pub fn cache_live_fb_from_image(&mut self, page: u64, scene_hash: u64, image: &RgbaImage) {
        let mut pixels = self.live_fb.take().map(|fb| fb.pixels).unwrap_or_default();
        pixels.resize(image.data.len(), 0);
        pixels.copy_from_slice(&image.data);
        self.live_fb = Some(LiveFbCache {
            page,
            width: image.width,
            height: image.height,
            scene_hash,
            pixels,
            encoded: None,
            png_bands: None,
            jpeg_bands: None,
        });
    }

    /// Fused strip-parallel CPU rasterize + encode for PNG and JPEG frames (`>= 250K` px)
    /// without cross-band filter/backdrop-filter layers. Each worker rasterizes its horizontal
    /// strip into an L2-hot buffer (or directly into `live_fb.pixels` when caching) and
    /// immediately encodes its PNG/JPEG strip in the same worker task.
    /// Returns `None` when the scene requires the standard full-frame path (e.g. filters,
    /// GPU backend, or non-PNG/JPEG format).
    pub(crate) fn try_raster_and_encode_fused(
        &mut self,
        painted: &Painted,
        format: worker::ImageFormat,
        backend: Backend,
        cache_fb_page: Option<u64>,
    ) -> Option<Result<(Vec<u8>, u64, u32, u32, Timings), String>> {
        if backend != Backend::Cpu {
            return None;
        }
        let is_png = matches!(format, worker::ImageFormat::Png);
        let jpeg_quality = match format {
            worker::ImageFormat::Jpeg(q) => Some(q.clamp(1, 100)),
            _ => None,
        };
        if !is_png && jpeg_quality.is_none() {
            return None;
        }
        let (width, height) = (painted.width, painted.height);
        let pixels = width as usize * height as usize;
        if pixels < 250_000 || width == 0 || height == 0 {
            return None;
        }
        if jpeg_quality.is_some() && (width > 65535 || height > 65535) {
            return None;
        }
        let workers = compare::num_cpus().min(if pixels >= 2_000_000 { 8 } else { 4 });
        if workers < 2 {
            return None;
        }
        // Cross-band filters/backdrop-filters sample pixels outside a horizontal strip.
        if painted.scene.commands.iter().any(|cmd| {
            matches!(
                cmd,
                anyrender::recording::RenderCommand::PushLayer(l)
                    if l.filter.is_some() || l.backdrop_filter.is_some()
            )
        }) {
            return None;
        }

        // Partition `painted.scene.commands` by Y-band in one O(Commands) pass so each worker
        // only flattens/rasterizes the ~1/N commands that intersect its horizontal strip.
        fn slice_scene_y_bands(scene: &Scene, y_ranges: &[(f64, f64)]) -> Vec<Scene> {
            use anyrender::recording::RenderCommand;
            use kurbo::Shape;
            let n = y_ranges.len();
            let mut out: Vec<Scene> = (0..n).map(|_| Scene::new()).collect();
            struct LayerEntry {
                cmd_idx: usize,
                y0: f64,
                y1: f64,
                pushed: u16, // bitmask for up to 16 worker bands
            }
            let mut layers: Vec<LayerEntry> = Vec::new();
            let cmds = &scene.commands;

            #[inline]
            fn emit(
                cmd_idx: usize,
                cmds: &[RenderCommand],
                cy0: f64,
                cy1: f64,
                y_ranges: &[(f64, f64)],
                layers: &mut [LayerEntry],
                out: &mut [Scene],
            ) {
                let (mut y0, mut y1) = (cy0, cy1);
                if let Some(top) = layers.last() {
                    y0 = y0.max(top.y0);
                    y1 = y1.min(top.y1);
                }
                if y1 < y0 {
                    return;
                }
                for (b, &(by0, by1)) in y_ranges.iter().enumerate() {
                    if y1 >= by0 - 2.0 && y0 <= by1 + 2.0 {
                        let bit = 1u16 << b;
                        for l in layers.iter_mut() {
                            if (l.pushed & bit) == 0 {
                                l.pushed |= bit;
                                out[b].commands.push(cmds[l.cmd_idx].clone());
                            }
                        }
                        out[b].commands.push(cmds[cmd_idx].clone());
                    }
                }
            }

            for (cmd_idx, cmd) in cmds.iter().enumerate() {
                match cmd {
                    RenderCommand::PushClipLayer(c) => {
                        let r = c.transform.transform_rect_bbox(c.clip.bounding_box());
                        let (y0, y1) = match layers.last() {
                            Some(top) => (top.y0.max(r.y0), top.y1.min(r.y1)),
                            None => (r.y0, r.y1),
                        };
                        layers.push(LayerEntry { cmd_idx, y0, y1, pushed: 0 });
                    }
                    RenderCommand::PushLayer(c) => {
                        let r = c.transform.transform_rect_bbox(c.clip.bounding_box());
                        let (y0, y1) = match layers.last() {
                            Some(top) => (top.y0.max(r.y0), top.y1.min(r.y1)),
                            None => (r.y0, r.y1),
                        };
                        layers.push(LayerEntry { cmd_idx, y0, y1, pushed: 0 });
                    }
                    RenderCommand::PopLayer => {
                        if let Some(l) = layers.pop() {
                            let mut mask = l.pushed;
                            while mask != 0 {
                                let b = mask.trailing_zeros() as usize;
                                out[b].commands.push(RenderCommand::PopLayer);
                                mask &= mask - 1;
                            }
                        }
                    }
                    RenderCommand::Fill(c) => {
                        let r = c.transform.transform_rect_bbox(c.shape.bounding_box());
                        emit(cmd_idx, cmds, r.y0, r.y1, y_ranges, &mut layers, &mut out);
                    }
                    RenderCommand::Stroke(c) => {
                        let pad = c.style.width * c.style.miter_limit.max(1.0);
                        let r = c.transform.transform_rect_bbox(c.shape.bounding_box().inflate(pad, pad));
                        emit(cmd_idx, cmds, r.y0, r.y1, y_ranges, &mut layers, &mut out);
                    }
                    RenderCommand::GlyphRun(c) => {
                        if c.glyphs.is_empty() {
                            continue;
                        }
                        let size = c.font_size as f64;
                        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                        for g in &c.glyphs {
                            x0 = x0.min(g.x as f64);
                            y0 = y0.min(g.y as f64);
                            x1 = x1.max(g.x as f64);
                            y1 = y1.max(g.y as f64);
                        }
                        let r = c
                            .transform
                            .transform_rect_bbox(Rect::new(x0 - size, y0 - size * 1.5, x1 + size * 2.0, y1 + size));
                        emit(cmd_idx, cmds, r.y0, r.y1, y_ranges, &mut layers, &mut out);
                    }
                    RenderCommand::BoxShadow(c) => {
                        let pad = c.std_dev * 3.0 + c.radius;
                        let r = c.transform.transform_rect_bbox(c.rect.inflate(pad, pad));
                        emit(cmd_idx, cmds, r.y0, r.y1, y_ranges, &mut layers, &mut out);
                    }
                }
            }
            out
        }

        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let opaque = painted.opaque;
        let scene_hash = painted.hash;
        let mut timings = painted.timings;
        let stride = width as usize * 4;
        let h_usize = height as usize;
        let w_usize = width as usize;
        let t_start = Instant::now();

        if is_png {
            let use_cached_strips = cache_fb_page.is_some();
            let (rows_per_band, n_bands) = if use_cached_strips {
                let rpb = compare::CACHED_PNG_STRIP_ROWS.min(h_usize);
                (rpb, h_usize.div_ceil(rpb))
            } else {
                let n = workers.min(h_usize);
                (h_usize.div_ceil(n), n)
            };
            let n_workers = workers.min(n_bands);
            let group_size = n_bands.div_ceil(n_workers);

            let mut fb_pixels: Vec<u8> = if cache_fb_page.is_some() {
                let mut v = self.live_fb.take().map(|fb| fb.pixels).unwrap_or_default();
                let need = w_usize * h_usize * 4;
                if v.len() != need {
                    v.resize(need, 0);
                }
                v
            } else {
                Vec::new()
            };

            let mut results: Vec<Option<compare::PngBand>> = (0..n_bands).map(|_| None).collect();

            if cache_fb_page.is_some() {
                let band_bytes = rows_per_band * stride;
                let group_bytes = group_size * band_bytes;
                let y_ranges: Vec<(f64, f64)> = (0..n_bands.div_ceil(group_size))
                    .map(|g| {
                        let y0 = g * group_size * rows_per_band;
                        let y1 = (y0 + group_size * rows_per_band).min(h_usize);
                        (y0 as f64, y1 as f64)
                    })
                    .collect();
                let mut band_scenes = slice_scene_y_bands(&painted.scene, &y_ranges);
                let tasks: Vec<_> = fb_pixels
                    .chunks_mut(group_bytes)
                    .zip(results.chunks_mut(group_size))
                    .zip(band_scenes.drain(..))
                    .enumerate()
                    .map(|(g, ((px_group, slot_group), band_scene))| {
                        let start_band = g * group_size;
                        let y0 = start_band * rows_per_band;
                        let group_rows = px_group.len() / stride;
                        move || {
                            with_pooled_cpu_renderer(width, group_rows as u32, threshold, |r| {
                                let xform = Affine::translate((0.0, -(y0 as f64)));
                                r.render(
                                    |p| {
                                        p.reset();
                                        p.append_scene(band_scene, xform);
                                    },
                                    px_group,
                                );
                            });
                            if !opaque {
                                unpremultiply(px_group);
                            }
                            for (offset, slot) in slot_group.iter_mut().enumerate() {
                                let lo = offset * band_bytes;
                                let hi = (lo + band_bytes).min(px_group.len());
                                *slot = Some(compare::encode_png_band(&px_group[lo..hi], w_usize, false, false));
                            }
                        }
                    })
                    .collect();
                compare::run_parallel(tasks);
            } else {
                let y_ranges: Vec<(f64, f64)> = (0..n_bands)
                    .map(|bi| {
                        let y0 = bi * rows_per_band;
                        let y1 = (y0 + rows_per_band).min(h_usize);
                        (y0 as f64, y1 as f64)
                    })
                    .collect();
                let mut band_scenes = slice_scene_y_bands(&painted.scene, &y_ranges);
                let tasks: Vec<_> = results
                    .iter_mut()
                    .zip(band_scenes.drain(..))
                    .enumerate()
                    .map(|(bi, (slot, band_scene))| {
                        let y0 = bi * rows_per_band;
                        let bh = rows_per_band.min(h_usize - y0);
                        let is_first = bi == 0;
                        let is_last = bi + 1 == n_bands;
                        move || {
                            thread_local! {
                                static BAND_RGBA: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
                            }
                            BAND_RGBA.with(|cell| {
                                let mut buf = cell.borrow_mut();
                                let need = w_usize * bh * 4;
                                if buf.len() != need {
                                    buf.resize(need, 0);
                                }
                                with_pooled_cpu_renderer(width, bh as u32, threshold, |r| {
                                    let xform = Affine::translate((0.0, -(y0 as f64)));
                                    r.render(
                                        |p| {
                                            p.reset();
                                            p.append_scene(band_scene, xform);
                                        },
                                        &mut buf,
                                    );
                                });
                                if !opaque {
                                    unpremultiply(&mut buf);
                                }
                                *slot = Some(compare::encode_png_band(&buf, w_usize, is_first, is_last));
                            });
                        }
                    })
                    .collect();
                compare::run_parallel(tasks);
            }

            let bands: Vec<compare::PngBand> = results.into_iter().map(|r| r.expect("png band")).collect();
            let bytes = if use_cached_strips {
                let bytes = compare::assemble_png_from_independent_bands(width, height, &bands);
                if let Some(page) = cache_fb_page {
                    self.live_fb = Some(LiveFbCache {
                        page,
                        width,
                        height,
                        scene_hash,
                        pixels: fb_pixels,
                        encoded: Some((format, bytes.clone())),
                        png_bands: Some(compare::CachedPngBands {
                            width,
                            height,
                            rows_per_band,
                            bands,
                        }),
                        jpeg_bands: None,
                    });
                }
                bytes
            } else {
                let mut parts = bands;
                let mut combined_adler = parts[0].adler;
                for part in &parts[1..] {
                    combined_adler = compare::adler32_combine_pub(combined_adler, part.adler, part.raw_len);
                }
                if let Some(last) = parts.last_mut() {
                    let trailer = combined_adler.to_be_bytes();
                    last.payload.extend_from_slice(&trailer);
                    last.crc = compare::crc32_update_pub(last.crc, &trailer);
                }
                compare::assemble_png_standard(width, height, &parts)
            };
            let elapsed = t_start.elapsed();
            timings.raster = elapsed;
            return Some(Ok((bytes, scene_hash, width, height, timings)));
        }

        // Fused strip-parallel CPU raster + JPEG encode.
        let quality = jpeg_quality.unwrap();
        let use_cached_strips = cache_fb_page.is_some();
        let rows_per_band = if use_cached_strips {
            32usize // 2 MCU rows per cached strip
        } else {
            let mcu_rows = h_usize.div_ceil(16);
            let n = workers.min(4).min(mcu_rows);
            mcu_rows.div_ceil(n.max(1)) * 16
        };
        let mcu_interval = (rows_per_band / 16) * w_usize.div_ceil(16);
        if h_usize <= rows_per_band || mcu_interval > usize::from(u16::MAX) {
            return None;
        }
        let n_bands = h_usize.div_ceil(rows_per_band);
        let n_workers = workers.min(4).min(n_bands);
        let group_size = n_bands.div_ceil(n_workers);

        let mut fb_pixels: Vec<u8> = if cache_fb_page.is_some() {
            let mut v = self.live_fb.take().map(|fb| fb.pixels).unwrap_or_default();
            let need = w_usize * h_usize * 4;
            if v.len() != need {
                v.resize(need, 0);
            }
            v
        } else {
            Vec::new()
        };

        let mut raw_parts: Vec<Result<Vec<u8>, String>> = (0..n_bands).map(|_| Err("jpeg band".into())).collect();

        if cache_fb_page.is_some() {
            let band_bytes = rows_per_band * stride;
            let group_bytes = group_size * band_bytes;
            let y_ranges: Vec<(f64, f64)> = (0..n_bands.div_ceil(group_size))
                .map(|g| {
                    let y0 = g * group_size * rows_per_band;
                    let y1 = (y0 + group_size * rows_per_band).min(h_usize);
                    (y0 as f64, y1 as f64)
                })
                .collect();
            let mut band_scenes = slice_scene_y_bands(&painted.scene, &y_ranges);
            let tasks: Vec<_> = fb_pixels
                .chunks_mut(group_bytes)
                .zip(raw_parts.chunks_mut(group_size))
                .zip(band_scenes.drain(..))
                .enumerate()
                .map(|(g, ((px_group, slot_group), band_scene))| {
                    let start_band = g * group_size;
                    let y0 = start_band * rows_per_band;
                    let group_rows = px_group.len() / stride;
                    move || {
                        with_pooled_cpu_renderer(width, group_rows as u32, threshold, |r| {
                            let xform = Affine::translate((0.0, -(y0 as f64)));
                            r.render(
                                |p| {
                                    p.reset();
                                    p.append_scene(band_scene, xform);
                                },
                                px_group,
                            );
                        });
                        if !opaque {
                            unpremultiply(px_group);
                        }
                        for (offset, slot) in slot_group.iter_mut().enumerate() {
                            let lo = offset * band_bytes;
                            let hi = (lo + band_bytes).min(px_group.len());
                            let bh = (hi - lo) / stride;
                            *slot = compare::compress_jpeg(&px_group[lo..hi], w_usize, bh, quality);
                        }
                    }
                })
                .collect();
            compare::run_parallel(tasks);
        } else {
            let y_ranges: Vec<(f64, f64)> = (0..n_bands)
                .map(|bi| {
                    let y0 = bi * rows_per_band;
                    let y1 = (y0 + rows_per_band).min(h_usize);
                    (y0 as f64, y1 as f64)
                })
                .collect();
            let mut band_scenes = slice_scene_y_bands(&painted.scene, &y_ranges);
            let tasks: Vec<_> = raw_parts
                .iter_mut()
                .zip(band_scenes.drain(..))
                .enumerate()
                .map(|(bi, (slot, band_scene))| {
                    let y0 = bi * rows_per_band;
                    let bh = rows_per_band.min(h_usize - y0);
                    move || {
                        thread_local! {
                            static BAND_RGBA: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
                        }
                        BAND_RGBA.with(|cell| {
                            let mut buf = cell.borrow_mut();
                            let need = w_usize * bh * 4;
                            if buf.len() != need {
                                buf.resize(need, 0);
                            }
                            with_pooled_cpu_renderer(width, bh as u32, threshold, |r| {
                                let xform = Affine::translate((0.0, -(y0 as f64)));
                                r.render(
                                    |p| {
                                        p.reset();
                                        p.append_scene(band_scene, xform);
                                    },
                                    &mut buf,
                                );
                            });
                            if !opaque {
                                unpremultiply(&mut buf);
                            }
                            *slot = compare::compress_jpeg(&buf, w_usize, bh, quality);
                        });
                    }
                })
                .collect();
            compare::run_parallel(tasks);
        }

        let parts = match raw_parts.into_iter().collect::<Result<Vec<_>, String>>() {
            Ok(p) => p,
            Err(e) => return Some(Err(e)),
        };
        let header = match compare::build_jpeg_header(&parts[0], height as u16, mcu_interval as u16) {
            Ok(h) => h,
            Err(e) => return Some(Err(e)),
        };
        let ecs_parts: Vec<Vec<u8>> = match parts.iter().map(|p| compare::extract_jpeg_ecs(p)).collect() {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        let bytes = compare::assemble_jpeg_from_cached(&header, &ecs_parts);
        if let Some(page) = cache_fb_page {
            self.live_fb = Some(LiveFbCache {
                page,
                width,
                height,
                scene_hash,
                pixels: fb_pixels,
                encoded: Some((format, bytes.clone())),
                png_bands: None,
                jpeg_bands: Some(compare::CachedJpegBands {
                    width,
                    height,
                    quality,
                    rows_per_band,
                    header,
                    ecs_parts,
                }),
            });
        }
        let elapsed = t_start.elapsed();
        timings.raster = elapsed;
        Some(Ok((bytes, scene_hash, width, height, timings)))
    }

    /// Key `(scene_hash, width, height)` of the currently cached `live_fb`, if any.
    pub fn live_fb_key(&self) -> Option<(u64, u32, u32)> {
        self.live_fb.as_ref().map(|fb| (fb.scene_hash, fb.width, fb.height))
    }

    /// Borrows `self.live_fb` as an [`RgbaImage`] without copying pixels when
    /// `scene_hash`, `width`, and `height` match.
    pub fn with_live_fb_by_hash<R>(
        &mut self,
        scene_hash: u64,
        width: u32,
        height: u32,
        f: impl FnOnce(&RgbaImage) -> R,
    ) -> Option<R> {
        if !self
            .live_fb
            .as_ref()
            .is_some_and(|fb| fb.scene_hash == scene_hash && fb.width == width && fb.height == height)
        {
            return None;
        }
        let mut fb = self.live_fb.take()?;
        let image = RgbaImage { width: fb.width, height: fb.height, data: std::mem::take(&mut fb.pixels) };
        let res = f(&image);
        fb.pixels = image.data;
        self.live_fb = Some(fb);
        Some(res)
    }

    pub fn cache_live_fb_encoded(
        &mut self,
        page: u64,
        width: u32,
        height: u32,
        format: worker::ImageFormat,
        bytes: &[u8],
    ) {
        if let Some(fb) = self
            .live_fb
            .as_mut()
            .filter(|fb| fb.page == page && fb.width == width && fb.height == height)
        {
            fb.encoded = Some((format, bytes.to_vec()));
        }
    }

    pub fn take_cached_live_fb_encoded(
        &self,
        page: u64,
        width: u32,
        height: u32,
        format: worker::ImageFormat,
    ) -> Option<(Vec<u8>, u64)> {
        let fb = self
            .live_fb
            .as_ref()
            .filter(|fb| fb.page == page && fb.width == width && fb.height == height)?;
        let (cached_fmt, cached_bytes) = fb.encoded.as_ref()?;
        (*cached_fmt == format).then(|| (cached_bytes.clone(), fb.scene_hash))
    }

    /// Returns cached encoded bytes from `self.live_fb` when `scene_hash`,
    /// dimensions, and `format` match `painted`.
    pub fn try_take_live_fb_encoded_by_hash(
        &self,
        scene_hash: u64,
        width: u32,
        height: u32,
        format: worker::ImageFormat,
    ) -> Option<Vec<u8>> {
        let fb = self
            .live_fb
            .as_ref()
            .filter(|fb| fb.scene_hash == scene_hash && fb.width == width && fb.height == height)?;
        let (cached_fmt, cached_bytes) = fb.encoded.as_ref()?;
        (*cached_fmt == format).then(|| cached_bytes.clone())
    }

    /// Reuses `self.live_fb`'s pixels (into `self.scratch_rgba`) when `scene_hash`
    /// and dimensions match `painted`, skipping full-frame CPU rasterization.
    pub fn try_reuse_live_fb(&mut self, painted: &Painted) -> Option<(RgbaImage, Timings)> {
        let fb = self.live_fb.as_ref().filter(|fb| {
            fb.scene_hash == painted.hash && fb.width == painted.width && fb.height == painted.height
        })?;
        let mut data = std::mem::take(&mut self.scratch_rgba);
        data.resize(fb.pixels.len(), 0);
        data.copy_from_slice(&fb.pixels);
        Some((RgbaImage { width: fb.width, height: fb.height, data }, painted.timings))
    }

    /// Applies `tile`'s optional vertical scroll-blit and dirty-rect rasterization into
    /// `self.live_fb`, then encodes in `format` — using O(dirty-band) incremental band
    /// re-encoding for PNG and JPEG when cached bands exist.
    pub(crate) fn raster_dirty_tile_encoded(
        &mut self,
        tile: DirtyTile,
        format: worker::ImageFormat,
    ) -> Result<(Vec<u8>, u64, Timings), String> {
        let scroll_dy = tile.scroll_delta.1;
        let (dx0, dy0, dw, dh) = tile.rect;
        let mut timings = tile.timings;
        {
            let fb = self
                .live_fb
                .as_mut()
                .filter(|fb| fb.page == tile.page && fb.width == tile.full_width && fb.height == tile.full_height)
                .ok_or_else(|| "live framebuffer cache miss".to_string())?;
            if scroll_dy != 0 || (dw > 0 && dh > 0) {
                let t_raster = Instant::now();
                let full_stride = tile.full_width as usize * 4;
                let full_h = tile.full_height as usize;
                if scroll_dy != 0 {
                    let abs_dy = (scroll_dy.unsigned_abs() as usize).min(full_h);
                    let shift_bytes = abs_dy * full_stride;
                    let total_bytes = full_h * full_stride;
                    if scroll_dy > 0 {
                        // Scrolled down: move rows [abs_dy..full_h) up to [0..full_h - abs_dy).
                        fb.pixels.copy_within(shift_bytes..total_bytes, 0);
                    } else {
                        // Scrolled up: move rows [0..full_h - abs_dy) down to [abs_dy..full_h).
                        fb.pixels.copy_within(0..total_bytes - shift_bytes, shift_bytes);
                    }
                }
                if dw > 0 && dh > 0 {
                    let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
                    let tile_len = dw as usize * dh as usize * 4;
                    if self.dirty_rgba.len() != tile_len {
                        self.dirty_rgba.resize(tile_len, 0);
                    }
                    let r_tile = ensure_cpu(&mut self.cpu_dirty, dw, dh, 0);
                    r_tile.set_text_aliasing_threshold(threshold);
                    r_tile.render(
                        |p| {
                            p.reset();
                            p.append_scene(tile.scene, Affine::IDENTITY);
                        },
                        &mut self.dirty_rgba,
                    );
                    if !tile.opaque {
                        unpremultiply(&mut self.dirty_rgba);
                    }
                    let row_bytes = dw as usize * 4;
                    let x_off = dx0 as usize * 4;
                    for row in 0..dh as usize {
                        let src_start = row * row_bytes;
                        let dst_start = (dy0 as usize + row) * full_stride + x_off;
                        fb.pixels[dst_start..dst_start + row_bytes]
                            .copy_from_slice(&self.dirty_rgba[src_start..src_start + row_bytes]);
                    }
                }
                fb.scene_hash = fb.scene_hash.rotate_left(7) ^ tile.tile_hash ^ (scroll_dy as u64);
                fb.encoded = None;
                timings.raster = t_raster.elapsed();
            }
        }

        let mut fb_owned = self.live_fb.take().expect("checked above");
        let out_hash = fb_owned.scene_hash;
        let image = RgbaImage {
            width: fb_owned.width,
            height: fb_owned.height,
            data: std::mem::take(&mut fb_owned.pixels),
        };
        let t_enc = Instant::now();
        let bytes_res: Result<Vec<u8>, String> = match format {
            worker::ImageFormat::Png => {
                if let Some(ref mut bands) = fb_owned.png_bands {
                    if bands.width == image.width && bands.height == image.height {
                        Ok(compare::update_png_bands(bands, &image, dy0, dy0 + dh, scroll_dy))
                    } else {
                        let (bytes, new_bands) = compare::encode_png_cached(&image);
                        fb_owned.png_bands = Some(new_bands);
                        Ok(bytes)
                    }
                } else {
                    let (bytes, new_bands) = compare::encode_png_cached(&image);
                    fb_owned.png_bands = Some(new_bands);
                    Ok(bytes)
                }
            }
            worker::ImageFormat::Jpeg(q) => {
                let q = q.clamp(1, 100);
                if let Some(ref mut bands) = fb_owned.jpeg_bands {
                    if bands.width == image.width && bands.height == image.height && bands.quality == q {
                        compare::update_jpeg_bands(bands, &image, dy0, dy0 + dh, scroll_dy)
                    } else {
                        match compare::encode_jpeg_cached(&image, q) {
                            Ok((bytes, new_bands)) => {
                                fb_owned.jpeg_bands = new_bands;
                                Ok(bytes)
                            }
                            Err(e) => Err(e),
                        }
                    }
                } else {
                    match compare::encode_jpeg_cached(&image, q) {
                        Ok((bytes, new_bands)) => {
                            fb_owned.jpeg_bands = new_bands;
                            Ok(bytes)
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            _ => {
                fb_owned.png_bands = None;
                fb_owned.jpeg_bands = None;
                format.encode_ref(&image)
            }
        };
        timings.encode = t_enc.elapsed();
        fb_owned.pixels = image.data;
        self.live_fb = Some(fb_owned);
        Ok((bytes_res?, out_hash, timings))
    }

    /// Rasterizes a `DirtyTile` onto `self.cpu_dirty`, blits it into `self.live_fb`,
    /// and passes the full-viewport `&RgbaImage` to `f` without copying `fb.pixels`.
    pub fn raster_dirty_tile_with<R>(
        &mut self,
        tile: DirtyTile,
        f: impl FnOnce(&RgbaImage) -> R,
    ) -> Result<(R, u64, Timings), RenderError> {
        let (_, out_hash, timings) = self.raster_dirty_tile_in_place(tile)?;
        let mut fb_owned = self.live_fb.take().expect("checked by raster_dirty_tile_in_place");
        let image = RgbaImage {
            width: fb_owned.width,
            height: fb_owned.height,
            data: std::mem::take(&mut fb_owned.pixels),
        };
        let res = f(&image);
        fb_owned.pixels = image.data;
        self.live_fb = Some(fb_owned);
        Ok((res, out_hash, timings))
    }

    /// Rasterizes a `DirtyTile` onto `self.cpu_dirty`, blits it into `self.live_fb`,
    /// and returns the updated full-viewport `RgbaImage`.
    pub fn raster_dirty_tile(&mut self, tile: DirtyTile) -> Result<(RgbaImage, u64, Timings), RenderError> {
        let mut scratch = std::mem::take(&mut self.scratch_rgba);
        let (image, hash, timings) = self.raster_dirty_tile_with(tile, |image| {
            scratch.resize(image.data.len(), 0);
            scratch.copy_from_slice(&image.data);
            RgbaImage { width: image.width, height: image.height, data: scratch }
        })?;
        Ok((image, hash, timings))
    }

    /// [`Self::raster_dirty_tile`] without the copy out of `self.live_fb`:
    /// the framebuffer's hash before and after, and the timings.
    pub fn raster_dirty_tile_in_place(&mut self, tile: DirtyTile) -> Result<(u64, u64, Timings), RenderError> {
        let fb = self
            .live_fb
            .as_mut()
            .filter(|fb| fb.page == tile.page && fb.width == tile.full_width && fb.height == tile.full_height)
            .ok_or_else(|| RenderError::BadArea("live framebuffer cache miss".into()))?;
        let scroll_dy = tile.scroll_delta.1;
        let (dx0, dy0, dw, dh) = tile.rect;
        let base_hash = fb.scene_hash;
        let mut timings = tile.timings;
        if scroll_dy != 0 || (dw > 0 && dh > 0) {
            let t_raster = Instant::now();
            let full_stride = tile.full_width as usize * 4;
            let full_h = tile.full_height as usize;
            if scroll_dy != 0 {
                let abs_dy = (scroll_dy.unsigned_abs() as usize).min(full_h);
                let shift_bytes = abs_dy * full_stride;
                let total_bytes = full_h * full_stride;
                if scroll_dy > 0 {
                    fb.pixels.copy_within(shift_bytes..total_bytes, 0);
                } else {
                    fb.pixels.copy_within(0..total_bytes - shift_bytes, shift_bytes);
                }
            }
            if dw > 0 && dh > 0 {
                let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
                let tile_len = dw as usize * dh as usize * 4;
                if self.dirty_rgba.len() != tile_len {
                    self.dirty_rgba.resize(tile_len, 0);
                }
                let r_tile = ensure_cpu(&mut self.cpu_dirty, dw, dh, 0);
                r_tile.set_text_aliasing_threshold(threshold);
                r_tile.render(
                    |p| {
                        p.reset();
                        p.append_scene(tile.scene, Affine::IDENTITY);
                    },
                    &mut self.dirty_rgba,
                );
                if !tile.opaque {
                    unpremultiply(&mut self.dirty_rgba);
                }
                let row_bytes = dw as usize * 4;
                let x_off = dx0 as usize * 4;
                for row in 0..dh as usize {
                    let src_start = row * row_bytes;
                    let dst_start = (dy0 as usize + row) * full_stride + x_off;
                    fb.pixels[dst_start..dst_start + row_bytes]
                        .copy_from_slice(&self.dirty_rgba[src_start..src_start + row_bytes]);
                }
            }
            fb.scene_hash = fb.scene_hash.rotate_left(7) ^ tile.tile_hash ^ (scroll_dy as u64);
            fb.encoded = None;
            fb.png_bands = None;
            fb.jpeg_bands = None;
            timings.raster = t_raster.elapsed();
        }
        Ok((base_hash, fb.scene_hash, timings))
    }

    /// A live viewport paint into `self.live_fb`, nothing copied out
    /// ([`worker::Job::RasterLive`]): the framebuffer's hash before (a dirty
    /// tile only) and after, the damage in device pixels and the timings.
    #[allow(clippy::type_complexity)]
    pub fn raster_live(
        &mut self,
        paint: LiveCapturePaint,
    ) -> Result<(Option<u64>, u64, (u32, u32, u32, u32), Timings), String> {
        match paint {
            LiveCapturePaint::Full { page, painted } => {
                let (width, height) = (painted.width, painted.height);
                let (image, scene_hash, timings) = self.raster_live_capture(painted, Backend::Cpu, Some(page));
                self.recycle_rgba(image.data);
                Ok((None, scene_hash, (0, 0, width, height), timings))
            }
            LiveCapturePaint::Tile(tile) => {
                let damage = tile.rect;
                let (base, hash, timings) = self.raster_dirty_tile_in_place(tile).map_err(|e| e.to_string())?;
                Ok((Some(base), hash, damage, timings))
            }
        }
    }

    /// `self.live_fb`'s pixels (straight RGBA8), width and height.
    pub fn live_fb_pixels(&self) -> Option<(&[u8], u32, u32)> {
        self.live_fb.as_ref().map(|fb| (fb.pixels.as_slice(), fb.width, fb.height))
    }

    /// Tries to produce a `DirtyTile` for an `Area::Viewport` capture directly from the
    /// browser thread's `Mirror` (either unchanged `rect=(0,0,0,0)` or a small in-place
    /// `FastDomChange` batch whose layout bounds did not shift). If `FastDomChange` already
    /// resolved `m.doc` but a full viewport paint is needed, paints `LiveCapturePaint::Full`
    /// from the already-resolved `m.doc` so callers do not resolve twice.
    pub fn live_fb_dom_version(&self, page: u64) -> Option<u64> {
        self.mirrors.get(&page)?.live_fb_meta.map(|m| m.dom_version)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn try_paint_live_viewport_dirty(
        &mut self,
        page: u64,
        opts: &LivePaintOptions,
        dom_version: u64,
        sheet_generation: u64,
        fast_changes: Option<&[pyro_dom::snapshot::FastDomChange<'_>]>,
        already_style_synced: bool,
    ) -> Option<Result<LiveCapturePaint, RenderError>> {
        let dpr = opts.dpr.clamp(0.1, 16.0);
        let (vw, vh) = (opts.width.max(1), opts.height.max(1));
        let w = (vw as f64 * dpr).round() as u32;
        let h = (vh as f64 * dpr).round() as u32;
        if w == 0 || h == 0 || w > MAX_WIDTH || h > MAX_HEIGHT {
            return None;
        }
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let m = self.mirrors.get_mut(&page)?;
        let meta = m.live_fb_meta?;
        let current_geo_gen = m.doc.root_node().tree().geometry_generation();
        // Changes a sync already applied and judged (`sync_dom_fast`) moved the geometry
        // generation without moving a box they repaint; the paint re-checks those boxes below.
        let pending = match m.pending_tile {
            mirror::PendingTile::Clean(rect) if already_style_synced => Some(rect),
            _ => None,
        };
        if meta.width != w
            || meta.height != h
            || meta.dpr_bits != dpr.to_bits()
            || meta.scroll_x_bits != opts.scroll_x.to_bits()
            || meta.background != opts.background
            || (meta.geometry_generation != current_geo_gen && pending.is_none())
            || meta.sheet_generation != sheet_generation
            || m.doc.has_animated_images()
        {
            return None;
        }
        // Fast path 0: pure vertical scroll-blit (DOM/layout unchanged, only `scroll_y` changed).
        if meta.scroll_y_bits != opts.scroll_y.to_bits() {
            if meta.dom_version != dom_version
                || m.doc.tracks_scroll_states()
                || m.doc.has_scroll_driven_animations()
                || m.doc.uses_scroll_markers()
                || m.doc.has_top_layer()
                || m.doc.viewport_scrollbars.any()
                || !m.doc.effect_nodes().is_empty()
                || m.doc.has_sticky()
            {
                return None;
            }
            let old_sy = f64::from_bits(meta.scroll_y_bits);
            let dy_f = (opts.scroll_y - old_sy) * dpr;
            let dy = dy_f.round() as i32;
            if (dy_f - dy as f64).abs() > 1e-4 || dy == 0 || dy.unsigned_abs() >= h {
                return None;
            }
            // Bail if any element has `position: fixed` or fixed background attachment (cached per layout).
            let scroll_safe = match meta.scroll_blit_safe {
                Some(s) => s,
                None => !m.doc.tree().iter().any(|(_, n)| {
                    n.primary_styles().is_some_and(|s| {
                        s.clone_position() == style::computed_values::position::T::Fixed
                            || s.get_background().background_attachment.0.iter().any(|a| {
                                *a == style::properties::generated::longhands::background_attachment::single_value::computed_value::T::Fixed
                            })
                    })
                }),
            };
            if !scroll_safe {
                m.live_fb_meta = Some(LiveFbMeta { scroll_blit_safe: Some(false), ..meta });
                return None;
            }
            let t_scene = Instant::now();
            let prev_scroll = m.doc.viewport_scroll();
            m.doc.set_viewport_scroll(blitz_dom::Point { x: opts.scroll_x, y: opts.scroll_y });
            let dh = dy.unsigned_abs();
            let dy0 = if dy > 0 { h - dh } else { 0 };
            let dy1 = dy0 + dh;
            let default = if m.doc.page_color_scheme_is_dark() { [18, 18, 18, 255] } else { [255; 4] };
            let [r, g, b, a] = opts.background.unwrap_or(default);
            let mut scene = Scene::new();
            if a > 0 {
                let color = Color::from_rgba8(r, g, b, a);
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    color,
                    None,
                    &Rect::new(0.0, 0.0, w as f64, dh as f64),
                );
            }
            let transform = Affine::translate((0.0, -(dy0 as f64)));
            let paint_clip = Rect::new(0.0, (dy0 as f64 - 2.0).max(0.0), w as f64, (dy1 as f64 + 2.0).min(h as f64));
            let mut xform_scene = TransformPaintScene::new(&mut scene, transform);
            anyrender_svg::with_text_threshold(threshold, || {
                blitz_paint::with_glyph_grid(transform, subpixel, || {
                    crate::color_profile::with_document_color_profiles(&mut m.doc, |doc| {
                        doc.flush_text_input_layouts();
                        blitz_paint::paint_scene_for_device_clipped(
                            &mut xform_scene, doc, dpr, w, h, 0, 0, transform, paint_clip,
                        );
                    });
                });
            });
            let has_backdrop = xform_scene.has_backdrop_filter;
            m.doc.set_viewport_scroll(prev_scroll);
            if has_backdrop {
                return None;
            }
            let tile_hash = scene_hash(&scene, w, dh, &mut self.blob_hashes);
            let new_geo_gen = m.doc.root_node().tree().geometry_generation();
            m.live_fb_meta = Some(LiveFbMeta {
                scroll_y_bits: opts.scroll_y.to_bits(),
                geometry_generation: new_geo_gen,
                scroll_blit_safe: Some(true),
                ..meta
            });
            return Some(Ok(LiveCapturePaint::Tile(DirtyTile {
                page,
                full_width: w,
                full_height: h,
                rect: (0, dy0, w, dh),
                scroll_delta: (0, dy),
                scene,
                opaque: a == 255,
                tile_hash,
                timings: Timings { scene: t_scene.elapsed(), ..Timings::default() },
            })));
        }
        // Fast path 1: nothing changed since the cached viewport capture!
        if meta.dom_version == dom_version {
            return Some(Ok(LiveCapturePaint::Tile(DirtyTile {
                page,
                full_width: w,
                full_height: h,
                rect: (0, 0, 0, 0),
                scroll_delta: (0, 0),
                scene: Scene::new(),
                opaque: meta.opaque,
                tile_hash: 0,
                timings: Timings::default(),
            })));
        }
        // Fast path 2: small in-place FastDomChange batch (text or plain element attrs).
        let changes = fast_changes?;
        if changes.is_empty() || changes.len() > 16 {
            return None;
        }
        if already_style_synced && pending.is_none() {
            return None;
        }
        let started = Instant::now();
        let mut tracked: Vec<(blitz_dom::NodeId, bool, (f32, f32), (f32, f32), Rect, Rect)> = Vec::new();
        let mut mutated_els: Vec<blitz_dom::NodeId> = Vec::new();
        for change in changes {
            let target_id = match *change {
                pyro_dom::snapshot::FastDomChange::Text { key, .. } => {
                    let text_id = m.node(key)?;
                    let text_node = m.doc.get_node(text_id)?;
                    if text_node.text_data().is_none_or(|t| t.content.is_empty()) {
                        return None;
                    }
                    find_safe_inline_root(&m.doc, text_id)?
                }
                pyro_dom::snapshot::FastDomChange::ReplaceSingleText {
                    old_text_key, new_text_key, text, ..
                } => {
                    if text.is_empty() {
                        return None;
                    }
                    let key = if already_style_synced { new_text_key } else { old_text_key };
                    let text_id = m.node(key)?;
                    let text_node = m.doc.get_node(text_id)?;
                    if text_node.text_data().is_none_or(|t| t.content.is_empty()) {
                        return None;
                    }
                    find_safe_inline_root(&m.doc, text_id)?
                }
                pyro_dom::snapshot::FastDomChange::PlainElementAttrs { key, attrs, .. } => {
                    if attrs.iter().any(|a| matches!(&*a.name.local, "lang" | "start" | "reversed" | "value")) {
                        return None;
                    }
                    let el_id = m.node(key)?;
                    if !mutated_els.contains(&el_id) {
                        mutated_els.push(el_id);
                    }
                    find_safe_dirty_target(&m.doc, el_id)?
                }
            };
            if tracked.iter().any(|t| t.0 == target_id) {
                continue;
            }
            let node = m.doc.get_node(target_id)?;
            let layout = *node.final_layout();
            let bounds = element_bounds(&m.doc, target_id, dpr)?;
            let ink = node_ink_screen_bbox(&m.doc, target_id, dpr, opts.scroll_x, opts.scroll_y)?;
            tracked.push((
                target_id,
                node.flags.is_inline_root(),
                (layout.size.width, layout.size.height),
                (layout.location.x, layout.location.y),
                bounds,
                ink,
            ));
        }
        let tracked_styles = if !already_style_synced {
            collect_dirty_tracked_styles(&m.doc, &mutated_els)
        } else {
            DirtyTrackedStyles::default()
        };
        let pre_restyles = blitz_restyles();
        if !already_style_synced {
            m.apply_fast_dom_changes(changes).ok()?;
        }
        let prev_scroll = m.doc.viewport_scroll();
        m.doc.clear_content_visibility_forcing();
        m.doc.set_viewport_scroll(blitz_dom::Point { x: opts.scroll_x, y: opts.scroll_y });
        crate::color_profile::with_document_color_profiles(&mut m.doc, |doc| doc.resolve(0.0));
        m.doc.commit_anchor_frame();
        let layout_elapsed = started.elapsed();

        let post_restyles = blitz_restyles();
        let restyle_delta = post_restyles.saturating_sub(pre_restyles);
        let style_safe = if already_style_synced {
            pending.is_some()
        } else {
            fast_subtree_styles_safe(&m.doc, &tracked_styles, &mutated_els, restyle_delta)
        };

        let page_dark = m.doc.page_color_scheme_is_dark();
        let default_bg = if page_dark { [18, 18, 18, 255] } else { [255; 4] };
        let [r, g, b, a] = opts.background.unwrap_or(default_bg);
        let opaque = a == 255;
        let mut dirty: Option<Rect> = None;
        let safe = style_safe
            && !m.doc.has_top_layer()
            && !m.doc.viewport_scrollbars.any()
            && meta.page_dark == page_dark
            && meta.opaque == opaque
            && tracked.iter().all(|&(target_id, was_inline_root, old_size, old_loc, old_bounds, old_ink)| {
                let Some(node) = m.doc.get_node(target_id) else { return false };
                if node.flags.is_inline_root() != was_inline_root {
                    return false;
                }
                let layout = *node.final_layout();
                if (layout.size.width, layout.size.height) != old_size
                    || (layout.location.x, layout.location.y) != old_loc
                {
                    return false;
                }
                let Some(new_bounds) = element_bounds(&m.doc, target_id, dpr) else { return false };
                if new_bounds != old_bounds {
                    return false;
                }
                let Some(new_ink) = node_ink_screen_bbox(&m.doc, target_id, dpr, opts.scroll_x, opts.scroll_y) else {
                    return false;
                };
                let u = old_ink.union(new_ink);
                dirty = Some(match dirty {
                    Some(d) => d.union(u),
                    None => u,
                });
                true
            });

        // What the syncs before this paint changed on screen comes with the boxes judged now.
        if let Some(Some(synced)) = pending {
            dirty = Some(dirty.map_or(synced, |d| d.union(synced)));
        }
        if safe {
            if let Some(dirty_rect) = dirty {
                let dx0 = dirty_rect.x0.floor().max(0.0).min(w as f64) as u32;
                let dy0 = dirty_rect.y0.floor().max(0.0).min(h as f64) as u32;
                let dx1 = dirty_rect.x1.ceil().max(0.0).min(w as f64) as u32;
                let dy1 = dirty_rect.y1.ceil().max(0.0).min(h as f64) as u32;
                let dw = dx1.saturating_sub(dx0);
                let dh = dy1.saturating_sub(dy0);
                if dw == 0 || dh == 0 {
                    m.doc.set_viewport_scroll(prev_scroll);
                    m.pending_tile = mirror::PendingTile::Clean(None);
                    m.live_fb_meta = Some(LiveFbMeta {
                        dom_version,
                        sheet_generation,
                        geometry_generation: m.doc.root_node().tree().geometry_generation(),
                        ..meta
                    });
                    return Some(Ok(LiveCapturePaint::Tile(DirtyTile {
                        page,
                        full_width: w,
                        full_height: h,
                        rect: (0, 0, 0, 0),
                        scroll_delta: (0, 0),
                        scene: Scene::new(),
                        opaque,
                        tile_hash: 0,
                        timings: Timings { layout: layout_elapsed, ..Timings::default() },
                    })));
                }
                if (dw as u64 * dh as u64) * 100 < (w as u64 * h as u64) * 35 {
                    let t_scene = Instant::now();
                    let mut scene = Scene::new();
                    if a > 0 {
                        let color = Color::from_rgba8(r, g, b, a);
                        scene.fill(
                            Fill::NonZero,
                            Affine::IDENTITY,
                            color,
                            None,
                            &Rect::new(0.0, 0.0, dw as f64, dh as f64),
                        );
                    }
                    let transform = Affine::translate((-(dx0 as f64), -(dy0 as f64)));
                    let paint_clip = Rect::new(
                        (dx0 as f64 - 2.0).max(0.0),
                        (dy0 as f64 - 2.0).max(0.0),
                        (dx1 as f64 + 2.0).min(w as f64),
                        (dy1 as f64 + 2.0).min(h as f64),
                    );
                    let mut xform_scene = TransformPaintScene::new(&mut scene, transform);
                    anyrender_svg::with_text_threshold(threshold, || {
                        blitz_paint::with_glyph_grid(transform, subpixel, || {
                            crate::color_profile::with_document_color_profiles(&mut m.doc, |doc| {
                                doc.flush_text_input_layouts();
                                blitz_paint::paint_scene_for_device_clipped(
                                    &mut xform_scene, doc, dpr, w, h, 0, 0, transform, paint_clip,
                                );
                            });
                        });
                    });
                    m.doc.set_viewport_scroll(prev_scroll);
                    let tile_hash = scene_hash(&scene, dw, dh, &mut self.blob_hashes);
                    let new_geo_gen = m.doc.root_node().tree().geometry_generation();
                    m.pending_tile = mirror::PendingTile::Clean(None);
                    m.live_fb_meta = Some(LiveFbMeta {
                        dom_version,
                        sheet_generation,
                        geometry_generation: new_geo_gen,
                        ..meta
                    });
                    return Some(Ok(LiveCapturePaint::Tile(DirtyTile {
                        page,
                        full_width: w,
                        full_height: h,
                        rect: (dx0, dy0, dw, dh),
                        scroll_delta: (0, 0),
                        scene,
                        opaque,
                        tile_hash,
                        timings: Timings { layout: layout_elapsed, scene: t_scene.elapsed(), ..Timings::default() },
                    })));
                }
            }
        }
        m.doc.set_viewport_scroll(prev_scroll);
        m.live_fb_meta = None;
        Some(match self.paint_live_page(page, Area::Viewport, opts) {
            Ok(mut painted) => {
                painted.timings.layout += layout_elapsed;
                self.record_live_fb_meta(page, opts, dom_version, sheet_generation, &painted);
                Ok(LiveCapturePaint::Full { page, painted })
            }
            Err(e) => Err(e),
        })
    }

    /// Records `LiveFbMeta` on `page`'s `Mirror` after a full `Area::Viewport` live paint
    /// so subsequent captures can use `try_paint_live_viewport_dirty`.
    pub fn record_live_fb_meta(
        &mut self,
        page: u64,
        opts: &LivePaintOptions,
        dom_version: u64,
        sheet_generation: u64,
        painted: &Painted,
    ) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            let dpr = opts.dpr.clamp(0.1, 16.0);
            m.pending_tile = mirror::PendingTile::Clean(None);
            m.live_fb_meta = Some(LiveFbMeta {
                width: painted.width,
                height: painted.height,
                dpr_bits: dpr.to_bits(),
                scroll_x_bits: opts.scroll_x.to_bits(),
                scroll_y_bits: opts.scroll_y.to_bits(),
                background: opts.background,
                page_dark: m.doc.page_color_scheme_is_dark(),
                opaque: painted.opaque,
                dom_version,
                sheet_generation,
                geometry_generation: m.doc.root_node().tree().geometry_generation(),
                scroll_blit_safe: None,
            });
        }
    }

    /// Paints `page`'s already-synced persistent document directly into a `Send` [`Painted`]
    /// display list (for off-thread rasterization on `RenderWorker`), avoiding a second
    /// `BaseDocument` and avoiding [`Snapshot`]/[`Tree`] serialization.
    pub fn paint_live_page(
        &mut self,
        page: u64,
        area: Area,
        opts: &LivePaintOptions,
    ) -> Result<Painted, RenderError> {
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let mut timings = Timings::default();
        let dpr = opts.dpr.clamp(0.1, 16.0);
        let (vw, vh) = (opts.width.max(1), opts.height.max(1));
        let physical = |css: f64| (css * dpr).round() as u32;

        let m = self.mirrors.get_mut(&page).ok_or(RenderError::NoElement)?;
        let restored = restore_screen_viewport(m);
        let clip = opts.clip.and_then(|k| m.node(k));
        let doc = &mut m.doc;
        doc.set_image_time_ms(opts.image_time_ms);
        if restored || doc.clear_content_visibility_forcing() {
            crate::color_profile::with_document_color_profiles(doc, |doc| doc.resolve(0.0));
        }
        doc.commit_anchor_frame();

        let t = Instant::now();
        let prev_scroll = doc.viewport_scroll();
        let scrolled = matches!(area, Area::Viewport | Area::Clip { beyond_viewport: false, .. });
        if !scrolled {
            doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
        }
        let root = match doc.try_root_element() {
            Some(root) => {
                let (size, overflow) = (
                    root.final_layout().size,
                    root.scrollable_overflow().scale_from_origin(1.0 / doc.viewport().scale_f64()),
                );
                let clipped = root.primary_styles().is_some_and(|s| {
                    matches!(
                        s.clone_overflow_y(),
                        style::values::computed::Overflow::Hidden | style::values::computed::Overflow::Clip
                    )
                });
                (size.width as f64, if clipped { size.height as f64 } else { (size.height as f64).max(overflow.y1) })
            }
            None => (0.0, 0.0),
        };
        let (origin, scale, w, h) = match area {
            Area::Viewport => {
                let target_scroll = blitz_dom::Point { x: opts.scroll_x, y: opts.scroll_y };
                if doc.viewport_scroll() != target_scroll {
                    doc.set_viewport_scroll(target_scroll);
                    if doc.tracks_scroll_states() {
                        doc.resolve(0.0);
                    }
                }
                ((0.0, 0.0), dpr, physical(vw as f64), physical(vh as f64))
            }
            Area::FullPage => {
                let height = root.1.max(vh as f64);
                ((0.0, 0.0), dpr, physical(vw as f64), physical(height))
            }
            Area::Clip { x, y, width, height, scale, beyond_viewport } => {
                let s = dpr * scale.clamp(0.01, 16.0);
                let origin = match beyond_viewport {
                    true => (x, y),
                    false => {
                        doc.set_viewport_scroll(blitz_dom::Point { x: opts.scroll_x, y: opts.scroll_y });
                        if doc.tracks_scroll_states() {
                            doc.resolve(0.0);
                        }
                        (x - opts.scroll_x, y - opts.scroll_y)
                    }
                };
                (origin, s, (width * s).round() as u32, (height * s).round() as u32)
            }
            Area::Element => {
                let id = clip.ok_or(RenderError::NoElement)?;
                let node = doc.get_node(id).ok_or(RenderError::NoElement)?;
                let size = node.final_layout().size;
                if size.width <= 0.0 || size.height <= 0.0 {
                    doc.set_viewport_scroll(prev_scroll);
                    return Err(RenderError::NoElement);
                }
                let bounds = match element_bounds(doc, id, dpr) {
                    Some(b) => b,
                    None => {
                        doc.set_viewport_scroll(prev_scroll);
                        return Err(RenderError::NoElement);
                    }
                };
                (
                    (bounds.x0 / dpr, bounds.y0 / dpr),
                    dpr,
                    (bounds.width().round() as u32).max(1),
                    (bounds.height().round() as u32).max(1),
                )
            }
        };
        if w == 0 || h == 0 || w > MAX_WIDTH || h > MAX_HEIGHT {
            doc.set_viewport_scroll(prev_scroll);
            return Err(RenderError::BadArea(format!(
                "capture area {w}x{h} device px is empty or larger than {MAX_WIDTH}x{MAX_HEIGHT}"
            )));
        }
        let mut scene = Scene::new();
        let default = if doc.page_color_scheme_is_dark() { [18, 18, 18, 255] } else { [255; 4] };
        let [r, g, b, a] = opts.background.unwrap_or(default);
        if a > 0 {
            let color = Color::from_rgba8(r, g, b, a);
            scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
        }
        let extent_w = ((origin.0 * dpr) as u32).saturating_add((w as f64 * dpr / scale).ceil() as u32);
        let extent_h = ((origin.1 * dpr) as u32).saturating_add((h as f64 * dpr / scale).ceil() as u32);
        let transform = Affine::scale(scale / dpr) * Affine::translate((-origin.0 * dpr, -origin.1 * dpr));
        if transform == Affine::IDENTITY {
            let bg_cmds = scene.commands.len();
            anyrender_svg::with_text_threshold(threshold, || {
                blitz_paint::with_glyph_grid(transform, subpixel, || {
                    crate::color_profile::with_document_color_profiles(doc, |doc| {
                        doc.flush_text_input_layouts();
                        blitz_paint::paint_scene_for_device(&mut scene, doc, dpr, extent_w, extent_h, 0, 0, transform);
                    });
                });
            });
            let backdrops = scene.commands[bg_cmds..].iter().any(|command| {
                matches!(command, anyrender::recording::RenderCommand::PushLayer(layer) if layer.backdrop_filter.is_some())
            });
            if backdrops {
                let frame = Rect::new(0.0, 0.0, w as f64, h as f64);
                let mut wrapper = Scene::new();
                wrapper.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, Affine::IDENTITY, &frame, None, None);
                let push = wrapper.commands.pop().expect("push layer");
                scene.commands.insert(bg_cmds, push);
                scene.pop_layer();
            }
        } else {
            let bg_cmds = scene.commands.len();
            let clip_rect = Rect::new(
                ((origin.0 * dpr).floor() - 2.0).max(0.0),
                ((origin.1 * dpr).floor() - 2.0).max(0.0),
                (origin.0 * dpr + (w as f64) * (dpr / scale)).ceil() + 2.0,
                (origin.1 * dpr + (h as f64) * (dpr / scale)).ceil() + 2.0,
            );
            let mut xform_scene = TransformPaintScene::new(&mut scene, transform);
            anyrender_svg::with_text_threshold(threshold, || {
                blitz_paint::with_glyph_grid(transform, subpixel, || {
                    crate::color_profile::with_document_color_profiles(doc, |doc| {
                        doc.flush_text_input_layouts();
                        blitz_paint::paint_scene_for_device_clipped(
                            &mut xform_scene, doc, dpr, extent_w, extent_h, 0, 0, transform, clip_rect,
                        );
                    });
                });
            });
            let backdrops = xform_scene.has_backdrop_filter;
            if backdrops {
                let frame = Rect::new(0.0, 0.0, w as f64, h as f64);
                let mut wrapper = Scene::new();
                wrapper.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, Affine::IDENTITY, &frame, None, None);
                let push = wrapper.commands.pop().expect("push layer");
                scene.commands.insert(bg_cmds, push);
                scene.pop_layer();
            }
        }
        doc.set_viewport_scroll(prev_scroll);
        let hash = scene_hash(&scene, w, h, &mut self.blob_hashes);
        let geo_gen = doc.root_node().tree().geometry_generation();
        let page_dark = doc.page_color_scheme_is_dark();
        if let Some(key) = scene_hash_key(area, opts, geo_gen, page_dark) {
            m.cached_scene_hash = Some(mirror::CachedSceneHash { key, width: w, height: h, hash });
        }
        timings.scene = t.elapsed();
        Ok(Painted { scene, opaque: a == 255, hash, width: w, height: h, timings })
    }

    /// Returns `(scene_hash, width, height)` if `page`'s `Mirror` has a cached `Painted`
    /// scene hash whose layout `geometry_generation` and paint options match.
    pub fn cached_live_scene_hash(
        &self,
        page: u64,
        area: Area,
        opts: &LivePaintOptions,
    ) -> Option<(u64, u32, u32)> {
        let m = self.mirrors.get(&page)?;
        if m.doc.has_animated_images() {
            return None;
        }
        let cached = m.cached_scene_hash?;
        let geo_gen = m.doc.root_node().tree().geometry_generation();
        let page_dark = m.doc.page_color_scheme_is_dark();
        let key = scene_hash_key(area, opts, geo_gen, page_dark)?;
        (cached.key == key).then_some((cached.hash, cached.width, cached.height))
    }

    /// [`Renderer::print_pdf_page`] up to the PDF writing, which
    /// [`Renderer::write_pdf`] does (on any renderer).
    pub fn paint_pdf_page(
        &mut self,
        page: u64,
        viewport: (u32, u32),
        dpr: f64,
        opts: &PdfOptions,
    ) -> Result<PdfPaint, RenderError> {
        let m = self.mirrors.get_mut(&page).ok_or(RenderError::NoElement)?;
        m.bridge.drain_and_settle(&mut m.doc, Instant::now() + Duration::from_secs(2));
        let paint = paint_document_with_saved(
            &mut m.doc,
            viewport,
            dpr.clamp(0.1, 16.0),
            opts,
            Timings::default(),
            Some((&mut m.pending_screen_viewport, &mut m.print_layout_size)),
        )?;
        Ok(paint)
    }

    /// The PDF of [`Renderer::paint_pdf_page`]'s pages.
    pub fn write_pdf(&mut self, paint: PdfPaint) -> Result<PdfOutput, RenderError> {
        write_pdf(paint, &mut self.pdf_cache)
    }

    /// pyro: HTML-in-Canvas: pushes updated `<canvas>` bitmaps into `page`'s live mirror so a
    /// synchronous `drawElementImage` of a nested canvas sees what was just drawn into it.
    /// Updates OffscreenCanvas placeholder intrinsic sizes for `page`.
    pub fn set_canvas_placeholders(&mut self, page: u64, placeholders: &[(u64, (u32, u32))]) {
        if placeholders.is_empty() && self.canvas_placeholders.get(&page).is_none() {
            return;
        }
        if placeholders.is_empty() {
            self.canvas_placeholders.remove(&page);
        } else {
            self.canvas_placeholders.insert(page, placeholders.to_vec());
        }
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.apply_canvas_placeholders(placeholders);
        }
    }

    pub fn set_page_canvases(&mut self, page: u64, canvases: &[CanvasImage]) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.set_canvases(canvases);
        }
    }

    pub fn set_page_image_time_ms(&mut self, page: u64, ms: f64) {
        if let Some(m) = self.mirrors.get_mut(&page) {
            m.doc.set_image_time_ms(ms);
        }
    }

    /// pyro: HTML-in-Canvas `drawElementImage`: syncs the document's selection and custom
    /// highlights into `page`'s live mirror so `paint_element_subtree` paints `::selection`
    /// and `::highlight()` overlays.
    pub fn set_page_selection_and_highlights(
        &mut self,
        page: u64,
        selection: Option<((u64, u32), (u64, u32))>,
        highlights: &[(Option<String>, Vec<((u64, u32), (u64, u32))>)],
    ) {
        let Some(m) = self.mirrors.get_mut(&page) else { return };
        let dom_sel = selection.and_then(|((sk, so), (ek, eo))| {
            Some(blitz_dom::DomSelection {
                start: (m.node(sk)?, so as usize),
                end: (m.node(ek)?, eo as usize),
            })
        });
        m.doc.set_dom_selection(dom_sel);
        let dom_hl = highlights
            .iter()
            .map(|(name, ranges)| {
                let hname = match name {
                    Some(n) => blitz_dom::HighlightName::Custom(n.clone()),
                    None => blitz_dom::HighlightName::TargetText,
                };
                let mapped = ranges
                    .iter()
                    .filter_map(|&((sk, so), (ek, eo))| {
                        Some(blitz_dom::DomSelection {
                            start: (m.node(sk)?, so as usize),
                            end: (m.node(ek)?, eo as usize),
                        })
                    })
                    .collect();
                (hname, mapped)
            })
            .collect();
        m.doc.set_dom_highlights(dom_hl);
    }

    /// pyro: HTML-in-Canvas `drawElementImage`: the element with render key `key` in page `page`'s
    /// live document, painted alone (blitz-paint `paint_element_subtree`: its subtree only, its
    /// layout position cancelled with its border box's top left at the origin and its own CSS
    /// transform preserved) and rasterised on the CPU over its full ink bounds, as straight-alpha
    /// RGBA at `scale` device pixels per CSS px, with whether it may hold content a page must not
    /// read back (blitz-paint `subtree_may_taint`), its border box in CSS px, and the raster
    /// origin offset in CSS px relative to the border box.
    /// Text is drawn as screenshots draw it (the same text threshold and glyph grid). `None` for an
    /// unknown page or element, or one without an area to paint.
    pub fn paint_element(&mut self, page: u64, key: u64, scale: f64) -> Option<(RgbaImage, bool, (f64, f64), (f64, f64))> {
        let (image, taints, size, offset, _) = self.paint_element_with_backdrop(page, key, scale, None)?;
        Some((image, taints, size, offset))
    }

    pub fn paint_element_with_backdrop(
        &mut self,
        page: u64,
        key: u64,
        scale: f64,
        backdrop: Option<(u32, u32, &[u8], f64, f64)>,
    ) -> Option<(RgbaImage, bool, (f64, f64), (f64, f64), Option<std::sync::Arc<dyn pyro_dom::geometry::ElementScene>>)> {
        let scale = scale.clamp(0.1, 16.0);
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let m = self.mirrors.get_mut(&page)?;
        restore_screen_viewport(m);
        // Retry any external SVG `<image>`/`<feImage>` or `<use>` sprites whose async network
        // fetches finished since the last mirror sync.
        if !m.pending_svg_images.is_empty() || !m.pending_sprites.is_empty() {
            let fetcher = m.bridge.fetcher();
            let base = m.base_url.clone();
            let scope = m.scope.clone();
            if !m.pending_svg_images.is_empty() {
                let pending = std::mem::take(&mut m.pending_svg_images);
                m.pending_svg_images = svg_use::resolve_images(
                    &mut m.doc,
                    pending,
                    &base,
                    &scope,
                    &mut self.svg_images,
                    &fetcher,
                    self.fetch_timeout,
                );
            }
            if !m.pending_sprites.is_empty() {
                let pending = std::mem::take(&mut m.pending_sprites);
                m.pending_sprites = svg_use::resolve_sprites(
                    &mut m.doc,
                    pending,
                    &base,
                    &scope,
                    &mut self.sprites,
                    &fetcher,
                    self.fetch_timeout,
                );
            }
        }
        let id = m.node(key)?;
        let (scene, size, ink, taints) = anyrender_svg::with_text_threshold(threshold, || {
            blitz_paint::with_glyph_grid(Affine::IDENTITY, subpixel, || {
                crate::color_profile::with_document_color_profiles(&mut m.doc, |doc| {
                    blitz_paint::paint_element_subtree(doc, id, scale)
                })
            })
        })?;
        let (ox, oy, width, height) = element_raster_bounds(size, ink)?;
        let retained_scene: Option<std::sync::Arc<dyn pyro_dom::geometry::ElementScene>> =
            if backdrop.is_none() && (scale - 1.0).abs() < 1e-6 {
                Some(std::sync::Arc::new(CapturedElementScene {
                    scene: std::sync::Arc::new(scene.clone()),
                    size,
                    ink,
                    threshold,
                }))
            } else {
                None
            };
        let scene = if let Some((bw, bh, rgba, dx, dy)) = backdrop {
            let mut combined = Scene::new();
            let img = peniko::ImageData {
                data: peniko::Blob::new(std::sync::Arc::new(rgba.to_vec())),
                format: peniko::ImageFormat::Rgba8,
                alpha_type: peniko::ImageAlphaType::Alpha,
                width: bw,
                height: bh,
            };
            combined.draw_image(
                peniko::ImageBrush::new(img).as_ref(),
                Affine::translate((-dx * scale - ox, -dy * scale - oy)) * Affine::scale(scale),
            );
            combined.append_scene(scene, Affine::translate((-ox, -oy)));
            combined
        } else if ox != 0.0 || oy != 0.0 {
            let mut shifted = Scene::new();
            shifted.append_scene(scene, Affine::translate((-ox, -oy)));
            shifted
        } else {
            scene
        };
        // Keep premultiplied RGBA (opaque: true skips unpremultiply) so `drawElementImage`
        // can hand the pixels straight to `pixmap_from_premultiplied` without a lossy
        // premul -> straight -> premul 1/255 roundtrip on semi-transparent ink overflow.
        let painted = Painted { scene, opaque: true, hash: 0, width, height, timings: Timings::default() };
        Some((
            self.raster(painted, Backend::Cpu).0,
            taints,
            (size.width / scale, size.height / scale),
            (ox / scale, oy / scale),
            retained_scene,
        ))
    }

    /// Returns a previously rasterized RGBA buffer to this renderer so the next
    /// [`Renderer::raster`] call reuses its allocation without zero-filling.
    pub fn recycle_rgba(&mut self, buf: Vec<u8>) {
        // Keep at most ~64 MiB cached so one-off huge captures don't pin RAM forever.
        if buf.capacity() <= 64 * 1024 * 1024 {
            self.scratch_rgba = buf;
        }
    }

    /// Stage 3.
    pub fn raster(&mut self, painted: Painted, backend: Backend) -> (RgbaImage, Timings) {
        let Painted { scene, opaque, width, height, mut timings, .. } = painted;
        let len = width as usize * height as usize * 4;
        let mut data = std::mem::take(&mut self.scratch_rgba);
        if data.len() != len {
            data.resize(len, 0);
        }
        let t = Instant::now();
        match backend {
            #[cfg(feature = "gpu")]
            Backend::Gpu => {
                let r = ensure(&mut self.gpu, width, height);
                r.render(
                    |p| {
                        p.reset();
                        p.append_scene(scene, Affine::IDENTITY);
                    },
                    &mut data,
                );
            }
            _ => {
                let threads =
                    if width as usize * height as usize >= threaded_raster_pixels() { raster_threads() } else { 0 };
                let slot = if threads > 0 { &mut self.cpu_threaded } else { &mut self.cpu };
                let r = ensure_cpu(slot, width, height, threads);
                r.set_text_aliasing_threshold((!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD));
                r.render(
                    |p| {
                        p.reset();
                        p.append_scene(scene, Affine::IDENTITY);
                    },
                    &mut data,
                );
            }
        }
        if !opaque {
            unpremultiply(&mut data);
        }
        timings.raster = t.elapsed();
        (RgbaImage { width, height, data }, timings)
    }

    /// Returns true if `snap` has no dynamic overlays, animations, canvases, or other
    /// out-of-delta inputs that could change pixels outside `snap.delta`.
    fn snapshot_eligible_for_fb_cache(snap: &Snapshot, _live: &Live) -> bool {
        snap.transition_frames.is_empty()
            && snap.selection.is_none()
            && snap.highlights.is_empty()
            && snap.control_selection.is_none()
            && snap.selected_replaced.is_empty()
            && snap.caret.is_none()
            && snap.canvases.is_empty()
            && snap.animations.as_ref().is_none_or(|a| a.is_empty())
            && snap.frame_animations.is_empty()
            && snap.registered_properties.is_empty()
            && snap.frames.entries.is_empty()
    }

    /// Attempts a bit-exact dirty-rect partial paint and incremental tile rasterization
    /// for a small text-node `DeltaOp` batch on a live viewport with a valid cached
    /// framebuffer. Returns `Some(...)` if handled (either via dirty-rect fast path or
    /// clean full-viewport fallback after `prepare`), or `None` if `prepare` was not run.
    fn try_render_dirty(
        &mut self,
        snap: &Snapshot,
        area: Area,
        backend: Backend,
        fetcher: &Arc<dyn Fetcher>,
    ) -> Option<Result<(RgbaImage, u64, Timings), RenderError>> {
        if backend != Backend::Cpu || !matches!(area, Area::Viewport) {
            return None;
        }
        let live = snap.live.as_ref()?;
        let ops = snap.delta.as_ref()?;
        if ops.is_empty() || ops.len() > 16 || !Self::snapshot_eligible_for_fb_cache(snap, live) {
            return None;
        }
        // Handle small batches of non-empty text-node content edits and safe HTML
        // element attribute/style/class edits.
        let mut has_element_ops = false;
        for op in ops {
            match op {
                DeltaOp::Node { kind: TreeKind::Text(text), .. } if !text.is_empty() => {}
                DeltaOp::Node { kind: TreeKind::Element { name, .. }, .. }
                    if is_safe_dirty_element_name(name) =>
                {
                    has_element_ops = true;
                }
                _ => return None,
            }
        }
        let dpr = snap.device_scale_factor.clamp(0.1, 16.0);
        let (vw, vh) = (snap.width.max(1), snap.height.max(1));
        let w = (vw as f64 * dpr).round() as u32;
        let h = (vh as f64 * dpr).round() as u32;
        if w == 0 || h == 0 || w > MAX_WIDTH || h > MAX_HEIGHT {
            return None;
        }
        let vp_key = viewport_key(snap);
        let (fb_page_dark, fb_opaque) = {
            let fb = self.cached_fb.as_ref()?;
            if fb.page != live.page
                || fb.width != w
                || fb.height != h
                || fb.dpr_bits != dpr.to_bits()
                || fb.scroll_x_bits != snap.scroll_x.to_bits()
                || fb.scroll_y_bits != snap.scroll_y.to_bits()
                || fb.background != snap.background
                || fb.viewport_key != vp_key
                || fb.text_antialiasing != self.text_antialiasing
                || fb.subpixel != self.subpixel_text_positioning
                || fb.url_target != snap.url_target
                || fb.interaction != live.interaction
                || fb.active != snap.active
                || fb.visited_urls != snap.visited_urls
                || fb.focus_visible != snap.focus_visible
                || fb.vertical_scroll_disabled != snap.vertical_scroll_disabled
                || fb.navigation_urls != snap.navigation_urls
                || fb.element_scroll != snap.element_scroll
                || fb.sticky_offsets != snap.sticky_offsets
                || fb.scroll_targets != snap.scroll_targets
                || fb.popover_anchors != snap.popover_anchors
                || fb.canvas_drawn_transforms != snap.canvas_drawn_transforms
                || fb.content_visibility != snap.content_visibility
            {
                return None;
            }
            (fb.page_dark, fb.opaque)
        };
        // Collect pre-mutation layout & screen ink bounds of each affected target
        // (inline root for text/inline elements, or the element itself for blocks),
        // plus pre-mutation style pointers for element subtrees so we can prove
        // post-layout that no outside element was restyled by selector invalidation.
        let mut tracked: Vec<(blitz_dom::NodeId, bool, (f32, f32), (f32, f32), Rect, Rect)> = Vec::new();
        let mut tracked_styles: Vec<(blitz_dom::NodeId, usize, bool)> = Vec::new();
        let mut mutated_els: Vec<blitz_dom::NodeId> = Vec::new();
        {
            let m = self.mirrors.get(&live.page)?;
            for op in ops {
                let target_id = match op {
                    DeltaOp::Node { key, kind: TreeKind::Text(_) } => {
                        let text_id = m.node(*key)?;
                        let text_node = m.doc.get_node(text_id)?;
                        if text_node.text_data().is_none_or(|t| t.content.is_empty()) {
                            return None;
                        }
                        find_safe_inline_root(&m.doc, text_id)?
                    }
                    DeltaOp::Node { key, kind: TreeKind::Element { attrs, .. } } => {
                        // Reject attributes that trigger global counter/language invalidation.
                        if attrs.iter().any(|(n, _)| {
                            matches!(&*n.local, "lang" | "start" | "reversed" | "value")
                        }) {
                            return None;
                        }
                        let el_id = m.node(*key)?;
                        if !mutated_els.contains(&el_id) {
                            mutated_els.push(el_id);
                        }
                        find_safe_dirty_target(&m.doc, el_id)?
                    }
                    _ => return None,
                };
                if tracked.iter().any(|(id, ..)| *id == target_id) {
                    continue;
                }
                let node = m.doc.get_node(target_id)?;
                if has_element_ops && !collect_safe_subtree_styles(&m.doc, target_id, &mut tracked_styles) {
                    return None;
                }
                let layout = *node.final_layout();
                let bounds = element_bounds(&m.doc, target_id, dpr)?;
                let ink = node_ink_screen_bbox(&m.doc, target_id, dpr, snap.scroll_x, snap.scroll_y)?;
                tracked.push((
                    target_id,
                    node.flags.is_inline_root(),
                    (layout.size.width, layout.size.height),
                    (layout.location.x, layout.location.y),
                    bounds,
                    ink,
                ));
            }
        }
        if tracked.is_empty() {
            return None;
        }

        let styled_before = blitz_style_stats()[0];

        // Now apply the delta and settle layout once.
        let threshold = (!self.text_antialiasing).then_some(TEXT_ALIASING_THRESHOLD);
        let subpixel = self.subpixel_text_positioning;
        let mut timings = Timings::default();
        let mut fresh = None;
        if let Some(m) = self.mirrors.get_mut(&live.page) {
            m.doc.clear_content_visibility_forcing();
        }
        let (doc, _clip, _transitions) = match self.prepare(snap, fetcher, &mut fresh, &mut timings, true) {
            Ok(v) => v,
            Err(e) => {
                self.cached_fb = None;
                return Some(Err(e));
            }
        };
        doc.commit_anchor_frame();
        let target_scroll = blitz_dom::Point { x: snap.scroll_x, y: snap.scroll_y };
        if doc.viewport_scroll() != target_scroll {
            doc.set_viewport_scroll(target_scroll);
            if doc.tracks_scroll_states() {
                doc.resolve(0.0);
            }
        }

        let default = if doc.page_color_scheme_is_dark() { [18, 18, 18, 255] } else { [255; 4] };
        let [r, g, b, a] = snap.background.unwrap_or(default);
        let opaque = a == 255;
        let page_dark = doc.page_color_scheme_is_dark();

        // Post-layout safety check: verify no global effects, no rebuild, no outside
        // selector restyle, and no layout ripple.
        let delta_styled = blitz_style_stats()[0].saturating_sub(styled_before);
        let styles_contained = if has_element_ops {
            let mut known_inside_styled = 0u64;
            let mut all_safe = true;
            for &(sub_id, old_ptr, is_target) in &tracked_styles {
                let Some(sub_node) = doc.get_node(sub_id) else {
                    all_safe = false;
                    break;
                };
                if let Some(style) = sub_node.primary_styles() {
                    if !style_is_dirty_safe(&style, is_target) {
                        all_safe = false;
                        break;
                    }
                    let new_ptr = (&*style as *const _) as usize;
                    if new_ptr != old_ptr || mutated_els.contains(&sub_id) {
                        known_inside_styled += 1;
                    }
                } else {
                    all_safe = false;
                    break;
                }
            }
            all_safe && delta_styled <= known_inside_styled
        } else {
            delta_styled == 0
        };

        let mut dirty: Option<Rect> = None;
        let safe = styles_contained
            && timings.mirror.is_some_and(|m| m.rebuilt.is_none())
            && timings.layout_passes <= 1
            && doc.effect_nodes().is_empty()
            && !doc.has_scroll_driven_animations()
            && !doc.uses_scroll_markers()
            && !doc.has_top_layer()
            && !doc.viewport_scrollbars.any()
            && fb_page_dark == page_dark
            && fb_opaque == opaque
            && tracked.iter().all(|&(target_id, was_inline_root, old_size, old_loc, old_bounds, old_ink)| {
                let Some(node) = doc.get_node(target_id) else { return false };
                if node.flags.is_inline_root() != was_inline_root {
                    return false;
                }
                let layout = *node.final_layout();
                if (layout.size.width, layout.size.height) != old_size
                    || (layout.location.x, layout.location.y) != old_loc
                {
                    return false;
                }
                let Some(new_bounds) = element_bounds(doc, target_id, dpr) else { return false };
                if new_bounds != old_bounds {
                    return false;
                }
                let Some(new_ink) = node_ink_screen_bbox(doc, target_id, dpr, snap.scroll_x, snap.scroll_y) else {
                    return false;
                };
                let u = old_ink.union(new_ink);
                dirty = Some(match dirty {
                    Some(d) => d.union(u),
                    None => u,
                });
                true
            });

        if safe {
            if let Some(dirty_rect) = dirty {
                let dx0 = dirty_rect.x0.floor().max(0.0).min(w as f64) as u32;
                let dy0 = dirty_rect.y0.floor().max(0.0).min(h as f64) as u32;
                let dx1 = dirty_rect.x1.ceil().max(0.0).min(w as f64) as u32;
                let dy1 = dirty_rect.y1.ceil().max(0.0).min(h as f64) as u32;
                let dw = dx1.saturating_sub(dx0);
                let dh = dy1.saturating_sub(dy0);
                if dw == 0 || dh == 0 {
                    // Mutated node is completely outside the viewport: pixels are unchanged!
                    doc.set_dom_selection(None);
                    doc.set_dom_highlights(Vec::new());
                    let fb = self.cached_fb.as_ref().expect("checked above");
                    let mut data = std::mem::take(&mut self.scratch_rgba);
                    data.resize(fb.pixels.len(), 0);
                    data.copy_from_slice(&fb.pixels);
                    return Some(Ok((RgbaImage { width: w, height: h, data }, fb.scene_hash, timings)));
                }
                if (dw as u64 * dh as u64) * 100 < (w as u64 * h as u64) * 35 {
                    let t_scene = Instant::now();
                    let mut scene = Scene::new();
                    if a > 0 {
                        let color = Color::from_rgba8(r, g, b, a);
                        scene.fill(
                            Fill::NonZero,
                            Affine::IDENTITY,
                            color,
                            None,
                            &Rect::new(0.0, 0.0, dw as f64, dh as f64),
                        );
                    }
                    let transform = Affine::translate((-(dx0 as f64), -(dy0 as f64)));
                    let paint_clip = Rect::new(
                        (dx0 as f64 - 2.0).max(0.0),
                        (dy0 as f64 - 2.0).max(0.0),
                        (dx1 as f64 + 2.0).min(w as f64),
                        (dy1 as f64 + 2.0).min(h as f64),
                    );
                    let mut xform_scene = TransformPaintScene::new(&mut scene, transform);
                    anyrender_svg::with_text_threshold(threshold, || {
                        blitz_paint::with_glyph_grid(transform, subpixel, || {
                            crate::color_profile::with_document_color_profiles(doc, |doc| {
                                doc.flush_text_input_layouts();
                                blitz_paint::paint_scene_for_device_clipped(
                                    &mut xform_scene, doc, dpr, w, h, 0, 0, transform, paint_clip,
                                );
                            });
                        });
                    });
                    doc.set_dom_selection(None);
                    doc.set_dom_highlights(Vec::new());
                    let tile_hash = scene_hash(&scene, dw, dh, &mut self.blob_hashes);
                    timings.scene = t_scene.elapsed();

                    let t_raster = Instant::now();
                    let tile_len = dw as usize * dh as usize * 4;
                    if self.dirty_rgba.len() != tile_len {
                        self.dirty_rgba.resize(tile_len, 0);
                    }
                    let r_tile = ensure_cpu(&mut self.cpu_dirty, dw, dh, 0);
                    r_tile.set_text_aliasing_threshold(threshold);
                    r_tile.render(
                        |p| {
                            p.reset();
                            p.append_scene(scene, Affine::IDENTITY);
                        },
                        &mut self.dirty_rgba,
                    );
                    if !opaque {
                        unpremultiply(&mut self.dirty_rgba);
                    }
                    let fb = self.cached_fb.as_mut().expect("checked above");
                    let row_bytes = dw as usize * 4;
                    let full_stride = w as usize * 4;
                    let x_off = dx0 as usize * 4;
                    for row in 0..dh as usize {
                        let src_start = row * row_bytes;
                        let dst_start = (dy0 as usize + row) * full_stride + x_off;
                        fb.pixels[dst_start..dst_start + row_bytes]
                            .copy_from_slice(&self.dirty_rgba[src_start..src_start + row_bytes]);
                    }
                    fb.scene_hash = fb.scene_hash.rotate_left(7) ^ tile_hash;
                    let out_hash = fb.scene_hash;
                    let mut data = std::mem::take(&mut self.scratch_rgba);
                    data.resize(fb.pixels.len(), 0);
                    data.copy_from_slice(&fb.pixels);
                    timings.raster = t_raster.elapsed();
                    return Some(Ok((RgbaImage { width: w, height: h, data }, out_hash, timings)));
                }
            }
        }

        // Post-layout fallback: `prepare()` already applied the delta, so paint and
        // rasterize the full viewport directly and refresh `cached_fb`.
        let t_scene = Instant::now();
        let mut scene = Scene::new();
        if a > 0 {
            let color = Color::from_rgba8(r, g, b, a);
            scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
        }
        let bg_cmds = scene.commands.len();
        anyrender_svg::with_text_threshold(threshold, || {
            blitz_paint::with_glyph_grid(Affine::IDENTITY, subpixel, || {
                crate::color_profile::with_document_color_profiles(doc, |doc| {
                    doc.flush_text_input_layouts();
                    blitz_paint::paint_scene_for_device(&mut scene, doc, dpr, w, h, 0, 0, Affine::IDENTITY);
                });
            });
        });
        doc.set_dom_selection(None);
        doc.set_dom_highlights(Vec::new());
        self.cached_fb = None;
        let backdrops = scene.commands[bg_cmds..].iter().any(|command| {
            matches!(command, anyrender::recording::RenderCommand::PushLayer(layer) if layer.backdrop_filter.is_some())
        });
        if backdrops {
            let frame = Rect::new(0.0, 0.0, w as f64, h as f64);
            let mut wrapper = Scene::new();
            wrapper.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, Affine::IDENTITY, &frame, None, None);
            let push = wrapper.commands.pop().expect("push layer");
            scene.commands.insert(bg_cmds, push);
            scene.pop_layer();
        }
        let hash = scene_hash(&scene, w, h, &mut self.blob_hashes);
        timings.scene = t_scene.elapsed();
        let painted = Painted { scene, opaque, hash, width: w, height: h, timings };
        let (image, timings) = self.raster(painted, backend);
        self.store_fb_cache(snap, live, &image, opaque, page_dark, hash);
        Some(Ok((image, hash, timings)))
    }

    fn store_fb_cache(
        &mut self,
        snap: &Snapshot,
        live: &Live,
        image: &RgbaImage,
        opaque: bool,
        page_dark: bool,
        scene_hash: u64,
    ) {
        // Cap cached framebuffer size at 16 MiB (e.g. up to ~2048x2048) to keep RAM bounded.
        if image.data.len() > 16 * 1024 * 1024 || !Self::snapshot_eligible_for_fb_cache(snap, live) {
            self.cached_fb = None;
            return;
        }
        let dpr = snap.device_scale_factor.clamp(0.1, 16.0);
        let mut pixels = self.cached_fb.take().map(|fb| fb.pixels).unwrap_or_default();
        pixels.resize(image.data.len(), 0);
        pixels.copy_from_slice(&image.data);
        self.cached_fb = Some(CachedFramebuffer {
            page: live.page,
            width: image.width,
            height: image.height,
            dpr_bits: dpr.to_bits(),
            scroll_x_bits: snap.scroll_x.to_bits(),
            scroll_y_bits: snap.scroll_y.to_bits(),
            opaque,
            background: snap.background,
            viewport_key: viewport_key(snap),
            page_dark,
            text_antialiasing: self.text_antialiasing,
            subpixel: self.subpixel_text_positioning,
            url_target: snap.url_target,
            interaction: live.interaction,
            active: snap.active,
            visited_urls: snap.visited_urls.clone(),
            focus_visible: snap.focus_visible,
            vertical_scroll_disabled: snap.vertical_scroll_disabled,
            navigation_urls: snap.navigation_urls.clone(),
            element_scroll: snap.element_scroll.clone(),
            sticky_offsets: snap.sticky_offsets.clone(),
            scroll_targets: snap.scroll_targets.clone(),
            popover_anchors: snap.popover_anchors.clone(),
            canvas_drawn_transforms: snap.canvas_drawn_transforms.clone(),
            content_visibility: snap.content_visibility.clone(),
            scene_hash,
            pixels,
        });
    }

    pub fn render(
        &mut self,
        snap: &Snapshot,
        area: Area,
        backend: Backend,
        fetcher: &Arc<dyn Fetcher>,
    ) -> Result<(RgbaImage, u64, Timings), RenderError> {
        if let Some(res) = self.try_render_dirty(snap, area, backend, fetcher) {
            return res;
        }
        let painted = self.paint(snap, area, fetcher)?;
        let hash = painted.hash;
        let opaque = painted.opaque;
        let (image, timings) = self.raster(painted, backend);
        if backend == Backend::Cpu && matches!(area, Area::Viewport) {
            if let Some(live) = &snap.live {
                if let Some(m) = self.mirrors.get(&live.page) {
                    let page_dark = m.doc.page_color_scheme_is_dark();
                    self.store_fb_cache(snap, live, &image, opaque, page_dark, hash);
                }
            }
        }
        Ok((image, hash, timings))
    }
}

/// The part of an element's ink (scene space, its border box's top left at `phase`) that a view
/// transition rasterizes when the whole of it is too big to (`pyro_canvas::valid_size`): a massive
/// element is captured over the viewport, a viewport's width and height more on every side
/// (`transform` maps the element to the viewport), or, with none of it near the viewport, over a
/// viewport's worth of it from its top left corner (css-view-transitions-1 "capture the image": a
/// UA may clip a massive image; Chrome keeps what can show). The image is drawn at its ink's
/// offset, so a part of the element shows where that part is (`object-fit: none`). An ink that fits is
/// kept whole.
/// Whether `id` is split across more than one column fragment of an ancestor multicol container
/// (CSS View Transitions 1 § 4.4: fragmented elements are skipped when capturing participants).
fn is_fragmented_in_multicol(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> bool {
    let Some(mut node) = doc.get_node(id) else { return false };
    let height = node.final_layout().size.height;
    let mut top = 0.0f32;
    for _ in 0..1024 {
        let Some(parent) = node.layout_parent.get() else { break };
        top += node.final_layout().location.y;
        let Some(pnode) = doc.get_node(parent) else { break };
        node = pnode;
        if let Some(columns) = doc.column_fragments(parent) {
            let first = columns.fragments.partition_point(|fragment| fragment.end <= top);
            let last = columns.fragments.partition_point(|fragment| fragment.start < top + height);
            if last > first + 1 {
                return true;
            }
        }
    }
    false
}

pub(crate) fn clamp_transition_ink(ink: Rect, phase: (f64, f64), transform: [f64; 6], viewport: (f64, f64)) -> Rect {
    let (width, height) = (ink.width(), ink.height());
    if !(width.is_finite() && height.is_finite()) || width < 1.0 || height < 1.0
        || pyro_canvas::valid_size(width as u32, height as u32) { return ink; }
    let local = Rect::new(ink.x0 - phase.0, ink.y0 - phase.1, ink.x1 - phase.0, ink.y1 - phase.1);
    let (viewport_width, viewport_height) = viewport;
    let to_viewport = Affine::new(transform);
    let near = (to_viewport.determinant().abs() > 1e-12).then(|| {
        to_viewport.inverse().transform_rect_bbox(Rect::new(-viewport_width, -viewport_height, 2.0 * viewport_width, 2.0 * viewport_height))
    });
    let part = |rect: Rect| { let part = local.intersect(rect); (part.width() > 0.0 && part.height() > 0.0).then_some(part) };
    let mut chosen = near.and_then(part)
        .or_else(|| {
            // Completely outside `near`: capture a viewport's worth from the edge of `local`
            // closest to the viewport (so an element offscreen above/left captures its bottom/right).
            let target = near.unwrap_or(Rect::new(0.0, 0.0, viewport_width, viewport_height));
            let (x0, x1) = if target.x0 >= local.x1 {
                ((local.x1 - viewport_width).max(local.x0), local.x1)
            } else {
                (local.x0, (local.x0 + viewport_width).min(local.x1))
            };
            let (y0, y1) = if target.y0 >= local.y1 {
                ((local.y1 - viewport_height).max(local.y0), local.y1)
            } else {
                (local.y0, (local.y0 + viewport_height).min(local.y1))
            };
            part(Rect::new(x0, y0, x1, y1))
        })
        .unwrap_or(Rect::new(local.x0, local.y0, local.x0, local.y0));
    // Ensure at least a viewport's worth of content along each axis when the element is larger
    // than the intersection (e.g. a massive element just past the top/left edge of the viewport).
    if chosen.width() < viewport_width && local.width() > chosen.width() {
        if (chosen.x1 - local.x1).abs() < 1e-3 {
            chosen.x0 = (local.x1 - viewport_width).max(local.x0);
        } else {
            chosen.x1 = (chosen.x0 + viewport_width).min(local.x1);
        }
    }
    if chosen.height() < viewport_height && local.height() > chosen.height() {
        if (chosen.y1 - local.y1).abs() < 1e-3 {
            chosen.y0 = (local.y1 - viewport_height).max(local.y0);
        } else {
            chosen.y1 = (chosen.y0 + viewport_height).min(local.y1);
        }
    }
    // Whole pixels, so the image's size is what its ink's width and height say.
    Rect::new(chosen.x0.floor() + phase.0, chosen.y0.floor() + phase.1, chosen.x1.ceil() + phase.0, chosen.y1.ceil() + phase.1)
}

/// Premultiplied RGBA8 (the rasterizers' output) to straight alpha.
fn transition_phase(matrix:[f64;6]) -> (f64,f64) {
    let [a,b,c,d,x,y] = matrix;
    if [a,b,c,d] == [1.,0.,0.,1.] {(x-x.floor(),y-y.floor())} else {(0.,0.)}
}

fn charge_transition_tree(doc: &blitz_dom::BaseDocument, depth: u64, nodes_left: &mut usize, work: &mut u64, pixels: &mut u64) -> Option<()> {
    if depth > 64 { return None; }
    let nodes = doc.tree().len().max(1);
    *nodes_left = nodes_left.checked_sub(nodes)?;
    *work = work.checked_sub(nodes as u64 * depth)?;
    for (_, node) in doc.tree().iter() {
        if let Some(text) = node.text_data() { *work = work.checked_sub(text.content.len() as u64)?; }
    }
    for id in doc.sub_document_node_ids() {
        let child = doc.get_node(id)?.subdoc()?.inner();
        let (width, height) = child.viewport().window_size;
        *pixels = pixels.checked_sub(u64::from(width) * u64::from(height))?;
        charge_transition_tree(&child, depth + 1, nodes_left, work, pixels)?;
    }
    Some(())
}

pub(crate) const UNPREMUL_RECIP20: [u32; 256] = {
    let mut lut = [0u32; 256];
    lut[0] = 1 << 20;
    let mut a = 1usize;
    while a < 255 {
        lut[a] = ((255u32 << 20) + (a as u32 - 1)) / (a as u32);
        a += 1;
    }
    lut[255] = 1 << 20;
    lut
};

pub(crate) fn unpremultiply(data: &mut [u8]) {
    const PARALLEL_BYTES: usize = 2_000_000; // >= 500K pixels
    if data.len() >= PARALLEL_BYTES {
        let bands = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
        if bands >= 2 {
            // Chunk on 64-byte (16-pixel) boundaries.
            let chunk_bytes = (data.len() / bands).div_ceil(64) * 64;
            let tasks: Vec<_> = data.chunks_mut(chunk_bytes).map(|c| move || unpremultiply_slice(c)).collect();
            compare::run_parallel(tasks);
            return;
        }
    }
    unpremultiply_slice(data);
}

#[inline(always)]
fn unpremul_pixel_scalar(p: &mut [u8]) {
    let a = p[3];
    if a.wrapping_add(1) > 1 {
        let recip = UNPREMUL_RECIP20[a as usize];
        p[0] = ((p[0].min(a) as u32 * recip + (1 << 19)) >> 20) as u8;
        p[1] = ((p[1].min(a) as u32 * recip + (1 << 19)) >> 20) as u8;
        p[2] = ((p[2].min(a) as u32 * recip + (1 << 19)) >> 20) as u8;
    }
}

fn unpremultiply_slice(data: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let blocks = data.len() / 64;
        // SAFETY: `blocks * 64 <= data.len()`.
        unsafe {
            let mut ptr = data.as_mut_ptr();
            let ones = vdupq_n_u8(1);
            let c255 = vdupq_n_u8(255);
            let half = vdupq_n_u32(1 << 19);
            for _ in 0..blocks {
                let mut rgba = vld4q_u8(ptr);
                // Fast-skip 16 pixels at once when all alphas are 0 or 255.
                if vmaxvq_u8(vaddq_u8(rgba.3, ones)) <= 1 {
                    ptr = ptr.add(64);
                    continue;
                }
                // Clamp channels to `a` for translucent pixels (`a == 0` stays unclamped via 255).
                let a_clamp = vbslq_u8(vceqzq_u8(rgba.3), c255, rgba.3);
                let r = vminq_u8(rgba.0, a_clamp);
                let g = vminq_u8(rgba.1, a_clamp);
                let b = vminq_u8(rgba.2, a_clamp);

                let mut alphas = [0u8; 16];
                vst1q_u8(alphas.as_mut_ptr(), rgba.3);
                let mut recips = [0u32; 16];
                for i in 0..16 {
                    recips[i] = *UNPREMUL_RECIP20.get_unchecked(alphas[i] as usize);
                }
                let rec0 = vld1q_u32(recips.as_ptr());
                let rec1 = vld1q_u32(recips.as_ptr().add(4));
                let rec2 = vld1q_u32(recips.as_ptr().add(8));
                let rec3 = vld1q_u32(recips.as_ptr().add(12));

                macro_rules! scale_channel {
                    ($ch:expr) => {{
                        let lo16 = vmovl_u8(vget_low_u8($ch));
                        let hi16 = vmovl_u8(vget_high_u8($ch));
                        let v0 = vshrq_n_u32(vaddq_u32(vmulq_u32(vmovl_u16(vget_low_u16(lo16)), rec0), half), 20);
                        let v1 = vshrq_n_u32(vaddq_u32(vmulq_u32(vmovl_u16(vget_high_u16(lo16)), rec1), half), 20);
                        let v2 = vshrq_n_u32(vaddq_u32(vmulq_u32(vmovl_u16(vget_low_u16(hi16)), rec2), half), 20);
                        let v3 = vshrq_n_u32(vaddq_u32(vmulq_u32(vmovl_u16(vget_high_u16(hi16)), rec3), half), 20);
                        let p_lo = vcombine_u16(vmovn_u32(v0), vmovn_u32(v1));
                        let p_hi = vcombine_u16(vmovn_u32(v2), vmovn_u32(v3));
                        vcombine_u8(vmovn_u16(p_lo), vmovn_u16(p_hi))
                    }};
                }

                rgba.0 = scale_channel!(r);
                rgba.1 = scale_channel!(g);
                rgba.2 = scale_channel!(b);
                vst4q_u8(ptr, rgba);
                ptr = ptr.add(64);
            }
        }
        for p in data[blocks * 64..].chunks_exact_mut(4) {
            unpremul_pixel_scalar(p);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut chunks = data.chunks_exact_mut(16);
        for chunk in &mut chunks {
            if chunk[3].wrapping_add(1) <= 1
                && chunk[7].wrapping_add(1) <= 1
                && chunk[11].wrapping_add(1) <= 1
                && chunk[15].wrapping_add(1) <= 1
            {
                continue;
            }
            unpremul_pixel_scalar(&mut chunk[0..4]);
            unpremul_pixel_scalar(&mut chunk[4..8]);
            unpremul_pixel_scalar(&mut chunk[8..12]);
            unpremul_pixel_scalar(&mut chunk[12..16]);
        }
        for p in chunks.into_remainder().chunks_exact_mut(4) {
            unpremul_pixel_scalar(p);
        }
    }
}

/// Pages and PDF of a laid-out document ([`Renderer::print_pdf`]).
fn print_document(
    doc: &mut blitz_dom::BaseDocument,
    viewport: (u32, u32),
    dpr: f64,
    opts: &PdfOptions,
    timings: Timings,
    cache: &mut pdf::PdfCache,
) -> Result<PdfOutput, RenderError> {
    write_pdf(paint_document(doc, viewport, dpr, opts, timings)?, cache)
}

/// The pages of a laid-out document and its display list.
fn paint_document(
    doc: &mut blitz_dom::BaseDocument,
    viewport: (u32, u32),
    dpr: f64,
    opts: &PdfOptions,
    timings: Timings,
) -> Result<PdfPaint, RenderError> {
    paint_document_with_saved(doc, viewport, dpr, opts, timings, None)
}

fn paint_document_with_saved(
    doc: &mut blitz_dom::BaseDocument,
    viewport: (u32, u32),
    dpr: f64,
    opts: &PdfOptions,
    mut timings: Timings,
    saved_mirror: Option<(&mut Option<BlitzViewport>, &mut Option<(((f32, f32), (f32, f32)), f64)>)>,
) -> Result<PdfPaint, RenderError> {
    let t = Instant::now();
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
    let mut pages = Vec::new();
    let page_ids = doc.query_selector_all(&opts.page_selector).unwrap_or_default();
    let style_sheets = if opts.place_on_paper && !page_ids.is_empty() { page_rule_texts(doc) } else { Vec::new() };
    for id in page_ids {
        let Some(rect) = element_bounds(doc, id, dpr) else { continue };
        // Off-screen boxes (Paprize's measuring page sits at -9999px) are
        // not printed, as in Chromium.
        if rect.width() < 1.0 || rect.height() < 1.0 || rect.x1 <= 0.0 || rect.y1 <= 0.0 {
            continue;
        }
        let (right, bottom, culprit) = content_extent(doc, id);
        let node_size = doc.get_node(id).map(|n| n.final_layout().size).unwrap_or_default();
        pages.push(PdfPage {
            rect,
            overflow_right: (right - node_size.width as f64).max(0.0),
            overflow_bottom: (bottom - node_size.height as f64).max(0.0),
            culprit,
            placement: opts.place_on_paper.then(|| {
                let source = page_box::fixed_page_size(
                    style_sheets.iter().map(String::as_str),
                    inline_page_name(doc, id),
                    opts.print_media,
                );
                let placement = page_box::placement(opts.paper, source);
                // Above 100% Chrome lays out at a smaller page, which this path does not do.
                pdf::Placement { scale: placement.scale * opts.scale.min(1.0), ..placement }
            }),
        });
    }
    if pages.is_empty() {
        return paint_paper(doc, viewport, dpr, opts, timings, t, saved_mirror);
    }
    let root = doc.root_element();
    let (size, overflow) = (root.final_layout().size, *root.scrollable_overflow());
    let doc_w = (size.width as f64).max(overflow.x1).max(viewport.0 as f64) * dpr;
    let doc_h = (size.height as f64).max(overflow.y1).max(viewport.1 as f64) * dpr;
    let pages = keep_ranges(pages, &opts.page_ranges)?;
    let extent_h = pages.iter().map(|p| p.rect.y1).fold(doc_h, f64::max);
    let extent_w = pages.iter().map(|p| p.rect.x1).fold(doc_w, f64::max);
    let mut scene = Scene::new();
    let (w, h) = (extent_w.ceil() as u32, extent_h.ceil() as u32);
    let runs = crate::color_profile::with_document_color_profiles(doc, |doc| {
        doc.flush_text_input_layouts();
        blitz_paint::paint_scene_recording_text(&mut scene, doc, dpr, w, h, 0, 0, opts.print_background)
    });
    timings.scene = t.elapsed();
    let scale = pdf::PX_TO_PT / dpr;
    Ok(PdfPaint {
        scene,
        pages,
        by_selector: true,
        scale,
        runs,
        extras: None,
        relaid: false,
        image_dpi: opts.image_dpi,
        timings,
    })
}

/// The CSS text with `@page` rules of the document's `<style>` elements and `<link>` sheets, in
/// tree order. A `<link media>` wraps its text in that `@media`.
fn page_rule_texts(doc: &blitz_dom::BaseDocument) -> Vec<String> {
    let sheets = doc.query_selector_all("style, link").unwrap_or_default();
    sheets
        .into_iter()
        .filter_map(|id| {
            if let Some(css) = doc.linked_page_css(id) {
                let media = doc.get_node(id)?.attr(blitz_dom::local_name!("media"));
                return Some(media.map_or_else(|| css.to_owned(), |media| format!("@media {media}{{{css}}}")));
            }
            let node = doc.get_node(id)?;
            let is_style = node.element_data().is_some_and(|e| &*e.name.local == "style");
            is_style.then(|| node.text_content()).filter(|css| css.contains("@page"))
        })
        .collect()
}

/// The `page` of the nearest `style` attribute that has one, on `id` or an ancestor.
fn inline_page_name(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> Option<&str> {
    let mut current = doc.get_node(id);
    while let Some(node) = current {
        if let Some(name) = node.attr(blitz_dom::local_name!("style")).and_then(page_box::page_name) {
            return Some(name);
        }
        current = node.parent.and_then(|parent| doc.get_node(parent));
    }
    None
}

/// `pages` restricted to `ranges` (1-based, inclusive; empty keeps all).
fn keep_ranges(pages: Vec<PdfPage>, ranges: &[(usize, usize)]) -> Result<Vec<PdfPage>, RenderError> {
    if ranges.is_empty() {
        return Ok(pages);
    }
    let count = pages.len();
    if ranges.iter().any(|&(from, _)| from > count) {
        return Err(RenderError::BadArea("Page range exceeds page count".into()));
    }
    let mut kept = Vec::new();
    for &(from, to) in ranges {
        kept.extend(pages[from - 1..to.min(count)].iter().cloned());
    }
    Ok(kept)
}

/// Applies `@page { size; margin }` declarations from `style_sheets` to `opts` for the
/// paper-cut printing path, matching Chrome's `Page.printToPDF` geometry.
fn resolve_css_page(
    opts: &PdfOptions,
    style_sheets: &[String],
) -> ((f64, f64), [f64; 4], Option<PageArea>) {
    if style_sheets.is_empty() {
        return (opts.paper, opts.margins, opts.page_area);
    }
    let css_size = if !opts.place_on_paper {
        page_box::fixed_page_size(style_sheets.iter().map(String::as_str), None, opts.print_media)
    } else {
        None
    };
    let css_margins = page_box::page_margins(style_sheets.iter().map(String::as_str), None, opts.print_media);
    if css_size.is_none() && css_margins.iter().all(Option::is_none) {
        return (opts.paper, opts.margins, opts.page_area);
    }
    let to_px = |pt: f64| pt / pdf::PX_TO_PT;
    // Chrome snaps CSS @page sizes to a 300-dpi dot grid (`floor(px * 300/96 + 0.5) * 96/300`).
    let snap_300dpi = |px: f64| (px * (300.0 / 96.0) + 0.5).floor() * (96.0 / 300.0);
    let (paper, paper_pt) = match css_size {
        Some((w_px, h_px)) => {
            let p = (snap_300dpi(w_px), snap_300dpi(h_px));
            (p, (w_px * pdf::PX_TO_PT, h_px * pdf::PX_TO_PT))
        }
        None => {
            let pt = match opts.page_area {
                Some(area) => (area.paper.0 as f64, area.paper.1 as f64),
                None => ((opts.paper.0 * pdf::PX_TO_PT).round(), (opts.paper.1 * pdf::PX_TO_PT).round()),
            };
            (opts.paper, pt)
        }
    };
    let mut margins_pt = match opts.page_area {
        Some(area) => area.margins.map(f64::from),
        None => opts.margins.map(|m| (m * pdf::PX_TO_PT).floor()),
    };
    for (i, m) in css_margins.into_iter().enumerate() {
        if let Some(px) = m {
            // Keep exact CSS @page margin points for content-box width/height, matching Chrome's layout.
            margins_pt[i] = px.max(0.0) * pdf::PX_TO_PT;
        }
    }
    let content_pt = (
        (paper_pt.0 - margins_pt[3] - margins_pt[1]).max(1.0),
        (paper_pt.1 - margins_pt[0] - margins_pt[2]).max(1.0),
    );
    let (origin_top, origin_left) = (to_px(margins_pt[0]).round(), to_px(margins_pt[3]).round());
    let margins = [
        origin_top,
        (paper.0 - origin_left - to_px(content_pt.0)).max(0.0),
        (paper.1 - origin_top - to_px(content_pt.1)).max(0.0),
        origin_left,
    ];
    let page_area = Some(PageArea {
        paper: (paper_pt.0 as f32, paper_pt.1 as f32),
        margins: margins_pt.map(|m| m as f32),
    });
    (paper, margins, page_area)
}

/// [`paint_document`] without page boxes: the document cut into the paper's
/// content box. When the content box is not the viewport's width, the
/// document is styled and laid out once at that width for printing (and back
/// afterwards), as Chrome lays out the print document at the paper's width,
/// and once more wider when it overflows ([`shrink_to_fit`]). [`Breaks`] says
/// where the cuts go.
fn paint_paper(
    doc: &mut blitz_dom::BaseDocument,
    viewport: (u32, u32),
    dpr: f64,
    opts: &PdfOptions,
    mut timings: Timings,
    t: Instant,
    mut saved_mirror: Option<(&mut Option<BlitzViewport>, &mut Option<(((f32, f32), (f32, f32)), f64)>)>,
) -> Result<PdfPaint, RenderError> {
    let style_sheets = page_rule_texts(doc);
    let (paper, margins, page_area) = resolve_css_page(opts, &style_sheets);
    let [top, right, bottom, left] = margins;
    let scale = opts.scale.clamp(0.1, 2.0);
    let content = ((paper.0 - left - right).max(1.0), (paper.1 - top - bottom).max(1.0));
    // The print layout's viewport (CSS px).
    let (cw, ch) = (content.0 / scale, content.1 / scale);
    let mut local_saved: Option<BlitzViewport> = None;
    let mut local_print_size: Option<(((f32, f32), (f32, f32)), f64)> = None;
    let defer_restore = saved_mirror.is_some();
    let (saved, print_size) = match saved_mirror.as_mut() {
        Some((s, p)) => (&mut **s, &mut **p),
        None => (&mut local_saved, &mut local_print_size),
    };
    // What layout gets at a scale: the content fills the page area rounded up, and
    // viewport units and the initial containing block see it rounded down.
    let sizes = |factor: f32| match page_area {
        Some(area) => area.layout_sizes(factor),
        None => {
            let (w, h) = (content.0 * factor as f64, content.1 * factor as f64);
            ((w.ceil(), h.ceil()), (w.floor(), h.floor()))
        }
    };
    let pair = |s: (f64, f64)| (s.0 as f32, s.1 as f32);
    let relayout = |doc: &mut blitz_dom::BaseDocument,
                    saved: &mut Option<BlitzViewport>,
                    (available, initial): ((f64, f64), (f64, f64))| {
        let screen = saved.get_or_insert_with(|| doc.viewport().clone());
        let mut print = screen.clone();
        print.window_size = ((initial.0 * dpr).round().max(1.0) as u32, (initial.1 * dpr).round().max(1.0) as u32);
        doc.set_viewport(print);
        doc.set_layout_size(Some((pair(initial), pair(available))));
        doc.resolve(0.0);
    };
    let factor = 1.0 / scale as f32;
    let (holds, initial) = sizes(factor);
    let (holds_w, holds_h) = holds;
    let base_key = (pair(initial), pair(holds));
    let (shrink, shrunk_factor) = if saved.is_some()
        && print_size.is_some_and(|(k, _)| k == base_key)
    {
        let cached_shrink = print_size.unwrap().1;
        let sf = if cached_shrink < 1.0 { factor / cached_shrink as f32 } else { factor };
        (cached_shrink, sf)
    } else {
        if holds_w != viewport.0 as f64 || initial.0 != viewport.0 as f64 || saved.is_some() {
            relayout(doc, saved, (holds, initial));
        }
        let width = document_width(doc);
        let shrink = shrink_to_fit(width, holds_w);
        // The scale Blink lays out at: in `f32`, as a page's size depends on it.
        let shrunk_factor = factor * (width.min(holds_w * MAX_SHRINK) as f32 / holds_w as f32);
        if shrink < 1.0 {
            relayout(doc, saved, sizes(shrunk_factor));
        }
        if saved.is_some() {
            *print_size = Some((base_key, shrink));
        }
        (shrink, shrunk_factor)
    };
    let (cw, ch) = (cw / shrink, ch / shrink);
    let width = if saved.is_some() { cw } else { viewport.0 as f64 };
    let root = doc.root_element();
    let (size, overflow) = (root.final_layout().size, *root.scrollable_overflow());
    let doc_w = (size.width as f64).max(overflow.x1).max(width) * dpr;
    // The content's height, not the viewport's: a short document on a page
    // smaller than the viewport is one page, as in Chrome.
    let doc_h = (size.height as f64).max(overflow.y1) * dpr;
    let breaks_h = unrounded_document_height(root, doc_h, dpr);
    // A page holds whole CSS px, more than the content box shows.
    let page_h = if shrink < 1.0 { sizes(shrunk_factor).0 .1 } else { holds_h };
    let (pw, ph) = (cw * dpr, page_h * dpr);
    let breaks = Breaks::of(doc, dpr);
    let mut pages = Vec::new();
    let mut y = 0.0;
    while y < breaks_h - TOUCHING || pages.is_empty() {
        let (end, restart) = breaks.page_end(y, ph, breaks_h);
        pages.push(PdfPage {
            rect: Rect::new(0.0, breaks.painted(y), pw, breaks.painted(end)),
            overflow_right: 0.0,
            overflow_bottom: 0.0,
            culprit: None,
            placement: None,
        });
        y = breaks.next_page_start(end, restart, breaks_h);
    }
    let mut pages = match keep_ranges(pages, &opts.page_ranges) {
        Ok(pages) => pages,
        Err(e) => {
            // The screen layout comes back whatever happens to the print.
            if !defer_restore {
                if let Some(v) = saved.take() {
                    *print_size = None;
                    doc.set_layout_size(None);
                    doc.set_viewport(v);
                    doc.resolve(0.0);
                }
            }
            return Err(e);
        }
    };
    let extent_h = pages.iter().map(|p| p.rect.y1).fold(doc_h, f64::max);
    let extent_w = pages.iter().map(|p| p.rect.x1).fold(doc_w, f64::max);
    let mut scene = Scene::new();
    let (w, h) = (extent_w.ceil() as u32, extent_h.ceil() as u32);
    let runs = crate::color_profile::with_document_color_profiles(doc, |doc| {
        doc.flush_text_input_layouts();
        blitz_paint::paint_scene_recording_text(&mut scene, doc, dpr, w, h, 0, 0, opts.print_background)
    });
    let mut extras = pdf_extras(doc, &runs, dpr, opts.tagged);
    extras.slice_height = ph;
    extras.shown_height = match page_area {
        Some(area) => area.shown_height(if shrink < 1.0 { shrunk_factor } else { factor }) * dpr,
        None => ch * dpr,
    };
    extras.canvas = if opts.print_background { canvas_color(doc) } else { None };
    let relaid = saved.is_some();
    if !defer_restore {
        if let Some(v) = saved.take() {
            *print_size = None;
            doc.set_layout_size(None);
            doc.set_viewport(v);
            doc.resolve(0.0);
        }
    }
    timings.scene = t.elapsed();
    let placement = pdf::Placement {
        paper: (paper.0 * pdf::PX_TO_PT, paper.1 * pdf::PX_TO_PT),
        offset: (left * pdf::PX_TO_PT, top * pdf::PX_TO_PT),
        scale: scale * shrink,
    };
    for page in &mut pages {
        page.placement = Some(placement);
    }
    Ok(PdfPaint {
        scene,
        pages,
        by_selector: false,
        scale: pdf::PX_TO_PT / dpr,
        runs,
        extras: Some(Box::new(extras)),
        relaid,
        image_dpi: opts.image_dpi,
        timings,
    })
}

/// Blink's `printingMaximumShrinkFactor`.
const MAX_SHRINK: f64 = 1.5;

/// The height pages are cut against: `doc_h`, the painted document's height,
/// before pixel snapping, as a box or margin reaching a fraction of a px into a
/// page gets that page in Chrome. Overflow that is only known snapped counts
/// when it reaches past the rest.
fn unrounded_document_height(root: &blitz_dom::Node, doc_h: f64, dpr: f64) -> f64 {
    if root.layout_data().writing_mode.is_vertical() {
        return doc_h;
    }
    let l = root.unrounded_layout();
    let h = (l.size.height as f64).max(l.scrollable_overflow_rect.rect().bottom as f64) * dpr;
    if doc_h > (h / dpr).round() * dpr {
        doc_h
    } else {
        h
    }
}

/// How far down a print layout goes to take in the document's overflow, as a
/// scale: the document's width (CSS px) past `limit`, the whole CSS px the
/// page's content box rounds up to, is laid out in and scaled down from, at
/// most by 1.5. Measured on Chrome 156: a 500 px document on a 495 px limit
/// scales by 0.99, a 2000 px one by 2/3.
fn shrink_to_fit(width: f64, limit: f64) -> f64 {
    if width > limit {
        limit / width.min(limit * MAX_SHRINK)
    } else {
        1.0
    }
}

/// The width of what the document lays out, overflow included (CSS px).
fn document_width(doc: &blitz_dom::BaseDocument) -> f64 {
    let Some(root) = doc.try_root_element() else { return 0.0 };
    let overflow = root.scrollable_overflow().scale_from_origin(1.0 / doc.viewport().scale_f64());
    (root.final_layout().size.width as f64).max(overflow.x1)
}

/// A span down the document a cut should stay out of (device px).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Unbroken {
    top: f64,
    bottom: f64,
    /// Where `top` is painted.
    painted: f64,
    /// A line box: its inline formatting context in [`Breaks::contexts`] and
    /// its index there.
    line: Option<(u32, u32)>,
    /// Only a `break-inside: avoid`: it can be broken as a last resort.
    avoid_only: bool,
}

/// A break between two boxes that `break-*: avoid` is on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Avoided {
    /// The end of the box before and the content of the box after.
    from: f64,
    to: f64,
    /// The top of the box before: a page that starts below it cannot go back
    /// into it (measured).
    before_top: f64,
}

/// An inline formatting context's line boxes in [`Breaks::lines`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct LineContext {
    first: u32,
    count: u32,
    orphans: u32,
    widows: u32,
}

/// Where paged content may be cut, from one walk of the layout tree (device px
/// down the document), before pixel snapping: whether a line fits is decided
/// by its fractional position, and [`Breaks::painted`] gives the position a
/// decision is painted at. Vertical writing modes keep their snapped positions.
/// Measured on Chrome 156:
///
/// - A box that does not fit what is left of a page moves to the next one
///   whole when it is a line box, a replaced element or `break-inside: avoid`,
///   however tall. At the top of a page it has nowhere to go: it is cut, and
///   what it holds (lines, nested avoided boxes) keeps its own constraints.
///   Margins, borders and padding above the first content of the page do not
///   count as content, an empty box of any height does. For a monolithic box
///   they do: any margin or parent's padding above it moves it to the next page.
/// - An inline formatting context's lines split at the lowest line that leaves
///   `orphans` on this page's part and `widows` for the rest. When both cannot
///   be had, `orphans` wins: a first part with fewer lines than `orphans` moves
///   the whole context to the next page (unless at the top), and the rest gets
///   what is left. Past the first part, `widows` taller than a page is given up.
/// - A margin that a cut falls in is dropped, and the next page starts at the
///   content after it. Forced breaks keep the margin of what follows them
///   (the margin above a `break-after` is dropped, however the two collapsed),
///   and have no effect above the first content of a page.
/// - Monolithic boxes hold no break at all, nor what they hold (Blink's
///   `LayoutBox::IsMonolithic`): replaced elements and form controls,
///   inline-level blocks, size containment and a writing mode other than the
///   parent's. `overflow` does not make a box monolithic when printing.
/// - A cut that lands between two boxes with `break-after` or `break-before:
///   avoid` (or `avoid-page`) on the box before, its last children, the box
///   after or its first children goes up to the last break above with nothing
///   wrong with it. If there is none, to the last that only breaks `orphans`
///   or `widows`; if there is none of those either, it stays.
#[derive(Debug, Default, PartialEq)]
struct Breaks {
    /// Sorted by top.
    unbroken: Vec<Unbroken>,
    lines: Vec<(f64, f64)>,
    contexts: Vec<LineContext>,
    /// Forced breaks, sorted, and where the page after each starts.
    forced: Vec<(f64, f64)>,
    /// `break-after` positions while walking, to fill into `forced`.
    forced_after: Vec<f64>,
    /// Top margins of in-flow boxes (their top, margin), sorted.
    margin_tops: Vec<(f64, f64)>,
    /// Between which positions a cut breaks a `break-*: avoid`, sorted: from the
    /// end of the box before to the content of the box after.
    avoided: Vec<Avoided>,
    /// Tops of in-flow boxes, sorted. Empty without `avoided`.
    tops: Vec<f64>,
    /// Margins between block boxes, merged and sorted.
    margins: Vec<(f64, f64)>,
    /// What comes above the content of block boxes (their top margin, border
    /// and padding), merged and sorted.
    heads: Vec<(f64, f64)>,
    dpr: f64,
}

impl Breaks {
    fn of(doc: &blitz_dom::BaseDocument, dpr: f64) -> Self {
        use style::values::computed::{BreakBetween, BreakWithin};
        use style::values::specified::box_::{Contain, ContainerType, DisplayInside, DisplayOutside};
        let forces = |b: BreakBetween| {
            matches!(
                b,
                BreakBetween::Page | BreakBetween::Always | BreakBetween::Left | BreakBetween::Right | BreakBetween::Recto | BreakBetween::Verso
            )
        };
        let mut out = Breaks { dpr, ..Breaks::default() };
        // Node, its parent's top (unrounded and painted), whether it takes
        // part in its parent's block flow and whether its parent's axes are
        // physical (`unrounded_layout` is in the placer's writing mode).
        let root = doc.root_element();
        let mut stack = vec![(root.id, 0.0f64, 0.0f64, true, !root.layout_data().writing_mode.is_vertical())];
        while let Some((id, parent_y, parent_painted, flow, physical)) = stack.pop() {
            let Some(node) = doc.get_node(id) else { continue };
            let painted = parent_painted + node.final_layout().location.y as f64;
            let l = if physical { node.unrounded_layout() } else { node.final_layout() };
            let y = if physical { parent_y + l.location.y as f64 } else { painted };
            let (top, bottom) = (y * dpr, (y + l.size.height as f64) * dpr);
            let styles = node.primary_styles();
            let in_flow = flow && in_block_flow(node);
            let (margin_top, margin_bottom) =
                ((l.margin.top as f64).max(0.0) * dpr, (l.margin.bottom as f64).max(0.0) * dpr);
            let children = node.layout_children.borrow();
            let parent = children.as_ref().is_some_and(|c| !c.is_empty());
            let inline = node.flags.is_inline_root();
            if in_flow {
                if bottom > top {
                    out.tops.push(top);
                }
                if margin_top > 0.0 && bottom > top {
                    out.margins.push((top - margin_top, top));
                    out.margin_tops.push((top, margin_top));
                }
                // The margins of an empty box collapse through it: its place
                // says nothing about them.
                if margin_bottom > 0.0 && bottom > top {
                    out.margins.push((bottom, bottom + margin_bottom));
                }
                if parent || inline {
                    let head = (l.border.top + l.padding.top) as f64 * dpr;
                    if margin_top + head > 0.0 {
                        out.heads.push((top - margin_top, top + head));
                    }
                }
            }
            let mut monolithic = false;
            if let Some(styles) = &styles {
                let b = styles.get_box();
                let display = styles.clone_display();
                let atomic_inline =
                    display.outside() == DisplayOutside::Inline && display.inside() != DisplayInside::Flow;
                if !atomic_inline {
                    if forces(b.slow_clone_break_before()) {
                        let at = top - if in_flow { margin_top } else { 0.0 };
                        out.forced.push((at, at));
                    }
                    if forces(b.slow_clone_break_after()) {
                        out.forced_after.push(bottom);
                    }
                }
                let avoids = matches!(b.slow_clone_break_inside(), BreakWithin::Avoid | BreakWithin::AvoidPage);
                let replaced = node.element_data().is_some_and(|e| {
                    matches!(
                        &*e.name.local,
                        "img"
                            | "svg"
                            | "canvas"
                            | "video"
                            | "iframe"
                            | "object"
                            | "input"
                            | "textarea"
                            | "select"
                            | "button"
                    )
                });
                let writes_otherwise = node
                    .parent
                    .and_then(|p| doc.get_node(p))
                    .and_then(|p| p.primary_styles())
                    .is_some_and(|p| p.writing_mode != styles.writing_mode);
                monolithic = replaced
                    || atomic_inline
                    || writes_otherwise
                    || b.used_containment().contains(Contain::SIZE)
                    || b.slow_clone_container_type().contains(ContainerType::SIZE);
                // An inline-level box is in a line, which already holds it.
                if avoids || (monolithic && !atomic_inline) {
                    out.unbroken.push(Unbroken {
                        top,
                        bottom,
                        painted: painted * dpr,
                        line: None,
                        avoid_only: !monolithic,
                    });
                }
            }
            if monolithic {
                continue;
            }
            let text = node.element_data().and_then(|e| e.inline_layout_data.as_ref());
            // The lines of vertical text run across the page, and are not what a page cut splits.
            if let Some(text) = text.filter(|_| inline && node.vertical_block_axis().is_none()) {
                let origin = y + (l.border.top + l.padding.top) as f64 + text.block_offset as f64;
                let snapped = node.final_layout();
                let painted_origin =
                    painted + (snapped.border.top + snapped.padding.top) as f64 + text.block_offset as f64;
                let scale = text.layout.scale() as f64;
                let first = out.lines.len();
                for line in text.layout.lines() {
                    let m = line.metrics();
                    let (min, max) = if physical && !node.layout_data().writing_mode.is_vertical() {
                        (m.unquantized_block_min_coord, m.unquantized_block_max_coord)
                    } else {
                        (m.block_min_coord, m.block_max_coord)
                    };
                    let a = (origin + min as f64 / scale) * dpr;
                    let b = (origin + max as f64 / scale) * dpr;
                    if b > a {
                        let at = (out.contexts.len() as u32, (out.lines.len() - first) as u32);
                        // The painter puts a line's top at a whole CSS pixel, as Chromium does.
                        let painted = if physical && !node.layout_data().writing_mode.is_vertical() {
                            blitz_paint::snapped_line_top(origin, m.unquantized_block_min_coord, scale) * dpr
                        } else {
                            (painted_origin + m.block_min_coord as f64 / scale) * dpr
                        };
                        out.unbroken.push(Unbroken { top: a, bottom: b, painted, line: Some(at), avoid_only: false });
                        out.lines.push((a, b));
                    }
                }
                let text_style = styles.as_ref().map(|s| s.get_inherited_text());
                let limit = |v: Option<i32>| v.map_or(2, |v| v.max(1) as u32);
                out.contexts.push(LineContext {
                    first: first as u32,
                    count: (out.lines.len() - first) as u32,
                    orphans: limit(text_style.map(|t| t.slow_clone_orphans().0)),
                    widows: limit(text_style.map(|t| t.slow_clone_widows().0)),
                });
            }
            if let Some(children) = children.as_ref() {
                let block_flow = in_flow
                    && styles.as_ref().is_some_and(|s| {
                        matches!(s.clone_display().inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
                    });
                let physical = physical && !node.layout_data().writing_mode.is_vertical();
                for &c in children.iter() {
                    stack.push((c, y, painted, block_flow, physical));
                }
                if block_flow && !inline {
                    out.avoided_between_children(doc, children, y, physical, dpr);
                }
            }
        }
        out.finish();
        out
    }

    /// Notes the `break-*: avoid` between neighbours of a block flow.
    fn avoided_between_children(
        &mut self,
        doc: &blitz_dom::BaseDocument,
        children: &[blitz_dom::NodeId],
        y: f64,
        physical: bool,
        dpr: f64,
    ) {
        let layout = |n: &'_ blitz_dom::Node| if physical { *n.unrounded_layout() } else { *n.final_layout() };
        let mut before = None;
        for &c in children {
            let Some(node) = doc.get_node(c) else { continue };
            if !in_block_flow(node) {
                continue;
            }
            // A break before an empty box and one after it are in one place,
            // and one of them has nothing to avoid.
            if layout(node).size.height == 0.0 {
                before = None;
                continue;
            }
            if let Some(before) = before.and_then(|b| doc.get_node(b)) {
                if avoids_break(doc, before, Edge::After) || avoids_break(doc, node, Edge::Before) {
                    let (above, below) = (layout(before), layout(node));
                    self.avoided.push(Avoided {
                        from: (y + above.location.y as f64 + above.size.height as f64) * dpr,
                        to: (y + below.location.y as f64) * dpr,
                        before_top: (y + above.location.y as f64) * dpr,
                    });
                }
            }
            before = Some(c);
        }
    }

    /// Sorts and merges what the walk collected.
    fn finish(&mut self) {
        fn merged(spans: &mut Vec<(f64, f64)>) {
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut out: Vec<(f64, f64)> = Vec::with_capacity(spans.len());
            for &(a, b) in spans.iter() {
                match out.last_mut() {
                    Some(last) if a <= last.1 => last.1 = last.1.max(b),
                    _ => out.push((a, b)),
                }
            }
            *spans = out;
        }
        self.unbroken.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.painted.total_cmp(&b.painted)));
        merged(&mut self.margins);
        merged(&mut self.heads);
        self.margin_tops.sort_by(|a, b| a.0.total_cmp(&b.0));
        // The page after a `break-after` starts at what follows less that
        // box's own margin (the largest of the boxes starting there, which
        // collapse). The margin above the break is gone.
        for at in std::mem::take(&mut self.forced_after) {
            let content = Self::past(&self.margins, at);
            let from = self.margin_tops.partition_point(|m| m.0 < content - TOUCHING);
            let own = self.margin_tops[from..]
                .iter()
                .take_while(|m| m.0 <= content + TOUCHING)
                .map(|m| m.1)
                .fold(0.0, f64::max);
            self.forced.push((at, content - own));
        }
        self.forced.sort_by(|a, b| a.0.total_cmp(&b.0));
        if self.avoided.is_empty() {
            self.tops = Vec::new();
        } else {
            for span in &mut self.avoided {
                span.to = Self::past(&self.heads, span.to);
            }
            self.avoided.sort_by(|a, b| a.from.total_cmp(&b.from));
            self.tops.sort_by(f64::total_cmp);
        }
    }

    /// The end of the span of `spans` (merged and sorted) `y` is in, else `y`.
    fn past(spans: &[(f64, f64)], y: f64) -> f64 {
        let i = spans.partition_point(|&(a, _)| a <= y);
        match i.checked_sub(1).map(|i| spans[i]) {
            Some((_, b)) if b > y => b,
            _ => y,
        }
    }

    /// Where a cut at `at` falls on the painted document: the highest painted
    /// top of what starts there, else `at` snapped as boxes are.
    fn painted(&self, at: f64) -> f64 {
        match self.unbroken.get(self.unbroken.partition_point(|u| u.top < at)) {
            Some(u) if u.top == at => u.painted,
            _ => (at / self.dpr).round() * self.dpr,
        }
    }

    /// Where the page after a cut at `end` starts: past a margin the cut fell
    /// in (a negative margin can bring content into it), or where a forced
    /// break says. `doc_h` when only margins are left.
    fn next_page_start(&self, end: f64, forced: Option<f64>, doc_h: f64) -> f64 {
        let next = self.unbroken.partition_point(|u| u.top < end);
        let start = Self::past(&self.margins, end).min(self.unbroken.get(next).map_or(f64::MAX, |u| u.top));
        if start >= doc_h - TOUCHING {
            return doc_h;
        }
        forced.unwrap_or(start)
    }

    /// Where the page starting at `y` ends with `ph` of room, and where the
    /// next starts when a forced break ends it.
    fn page_end(&self, y: f64, ph: f64, doc_h: f64) -> (f64, Option<f64>) {
        // Below this a box is at the top of the page.
        let first_content = Self::past(&self.heads, y);
        let mut end = y + ph;
        let next_forced = self.forced.partition_point(|f| f.0 <= first_content + TOUCHING);
        if let Some(&(at, restart)) = self.forced.get(next_forced).filter(|f| f.0 < end) {
            return (at, Some(restart));
        }
        if end >= doc_h {
            return (end, None);
        }
        // Only what starts on this page can move the cut. Each round moves it
        // up, and few do, so all pages together look at each span a few times.
        let from = self.unbroken.partition_point(|u| u.top < y);
        let mut last_resort = false;
        loop {
            let upto = from + self.unbroken[from..].partition_point(|u| u.top < end);
            let mut cut = end;
            for u in &self.unbroken[from..upto] {
                // A line less than a px over a cut that moved up overflows a
                // box a fraction shorter than it, and stays above the cut.
                let reach = if u.line.is_some() && end < y + ph { self.dpr } else { TOUCHING };
                // A monolithic box below the top of the page, by however little,
                // moves. What has lines or children to split stays under a margin.
                let monolithic = u.line.is_none() && !u.avoid_only;
                let top = if monolithic { y } else { first_content };
                if u.bottom > end + reach && u.top > top + TOUCHING && !(last_resort && u.avoid_only) {
                    cut = cut.min(u.top);
                }
                if let Some((context, index)) = u.line.filter(|_| u.bottom <= end + TOUCHING) {
                    cut =
                        cut.min(self.split_context(self.contexts[context as usize], index, y, ph, first_content, end));
                }
            }
            // What comes above content goes with it.
            let i = self.heads.partition_point(|&(a, _)| a < cut);
            if let Some(&(a, b)) = i.checked_sub(1).map(|i| &self.heads[i]) {
                if cut <= b && a > first_content + TOUCHING {
                    cut = a;
                }
            }
            if cut >= end {
                if self.avoided_at(end).is_none() {
                    return (end, None);
                }
                if let Some(better) = self.better_than_avoided(end, y, first_content, from) {
                    end = better;
                    continue;
                }
                // Every break here breaks an `avoid`: the last one. That may
                // be inside a `break-inside: avoid` further down.
                if last_resort {
                    return (end, None);
                }
                last_resort = true;
                end = y + ph;
                continue;
            }
            end = cut;
        }
    }

    /// The break of `avoided` a cut at `at` is.
    fn avoided_at(&self, at: f64) -> Option<Avoided> {
        let i = self.avoided.partition_point(|s| s.from <= at + TOUCHING);
        i.checked_sub(1).map(|i| self.avoided[i]).filter(|s| at <= s.to + TOUCHING)
    }

    /// When a cut at `end` breaks an `avoid`, the last break above it on the
    /// page (starting at `y`) that does not: first without breaking `orphans`
    /// or `widows`, then breaking them. Blink's `EarlyBreak`: the last break of
    /// the best `BreakAppeal`.
    fn better_than_avoided(&self, end: f64, y: f64, first_content: f64, from: usize) -> Option<f64> {
        let avoided = self.avoided_at(end)?;
        let above = avoided.from;
        if above <= first_content + TOUCHING || avoided.before_top < y - TOUCHING {
            return None;
        }
        // Lines, and whether a break above them keeps `orphans` and `widows`.
        let upto = from + self.unbroken[from..].partition_point(|u| u.top < above);
        let lines = self.unbroken[from..upto].iter().filter_map(|u| {
            let (context, index) = u.line?;
            let context = self.contexts[context as usize];
            let lines = &self.lines[context.first as usize..(context.first + context.count) as usize];
            let index = index as usize;
            // A context that began on an earlier page is not gone back into.
            if lines[0].0 < y {
                return None;
            }
            let fine = index >= context.orphans as usize && lines.len() - index >= context.widows as usize;
            Some((u.top, fine))
        });
        let mut breaks: Vec<(f64, bool)> = lines.collect();
        let tops = self.tops.partition_point(|&t| t < y)..self.tops.partition_point(|&t| t < above);
        breaks.extend(self.tops[tops].iter().map(|&t| (t, true)));
        breaks.sort_by(|a, b| b.0.total_cmp(&a.0));
        let allowed = |at: f64| {
            at > first_content + TOUCHING
                && self.avoided_at(at).is_none()
                && !self.unbroken[from..upto]
                    .iter()
                    .any(|u| u.line.is_none() && u.top > first_content + TOUCHING && u.top < at && at < u.bottom)
        };
        let best = |want_fine: bool| breaks.iter().find(|b| (b.1 || !want_fine) && allowed(b.0)).map(|b| b.0);
        best(true).or_else(|| best(false))
    }

    /// Where a page ending at `end` cuts `context`, given that its line
    /// `index` is the last fitting (`end` when it is not the context's last
    /// fitting line, or nothing has to move).
    fn split_context(&self, context: LineContext, index: u32, y: f64, ph: f64, first_content: f64, end: f64) -> f64 {
        let lines = &self.lines[context.first as usize..(context.first + context.count) as usize];
        let fit = index as usize + 1;
        if lines.get(fit).is_none_or(|next| next.1 <= end + TOUCHING) {
            return end;
        }
        let start = lines.partition_point(|l| l.0 < y);
        let (orphans, widows) = (context.orphans as usize, context.widows as usize);
        if start == 0 && fit < orphans && lines[0].0 > first_content + TOUCHING {
            return lines[0].0;
        }
        let widows_taller_than_page =
            lines.len() < widows || lines[lines.len() - 1].1 - lines[lines.len() - widows].0 > ph;
        let keep = if start > 0 && widows_taller_than_page {
            fit
        } else {
            (start + orphans).max(lines.len().saturating_sub(widows))
        };
        if keep < fit {
            lines[keep].0
        } else {
            end
        }
    }
}

/// Which edge of a box a break is at.
#[derive(Clone, Copy)]
enum Edge {
    Before,
    After,
}

/// Whether a box takes part in its parent's block flow.
fn in_block_flow(node: &blitz_dom::Node) -> bool {
    use style::computed_values::float::T as Float;
    use style::computed_values::position::T as Position;
    node.primary_styles().is_none_or(|s| {
        !matches!(s.clone_position(), Position::Absolute | Position::Fixed) && s.clone_float() == Float::None
    })
}

/// Whether a box, or at that edge what it holds in its block flow, says
/// `break-*: avoid` for page breaks. Each box is on at most one chain of last
/// children and one of first children, so all the calls together stay linear.
fn avoids_break(doc: &blitz_dom::BaseDocument, node: &blitz_dom::Node, edge: Edge) -> bool {
    use style::values::computed::BreakBetween;
    use style::values::specified::box_::DisplayInside;
    let mut node = node;
    loop {
        let Some(styles) = node.primary_styles() else { return false };
        let b = styles.get_box();
        let value = match edge {
            Edge::Before => b.slow_clone_break_before(),
            Edge::After => b.slow_clone_break_after(),
        };
        if matches!(value, BreakBetween::Avoid | BreakBetween::AvoidPage) {
            return true;
        }
        if node.flags.is_inline_root()
            || !matches!(
                styles.clone_display().inside(),
                DisplayInside::Flow | DisplayInside::FlowRoot | DisplayInside::Flex
            )
        {
            return false;
        }
        let children = node.layout_children.borrow();
        let Some(children) = children.as_ref() else { return false };
        let in_flow = |id: &&blitz_dom::NodeId| doc.get_node(**id).is_some_and(in_block_flow);
        let next = match edge {
            Edge::Before => children.iter().find(in_flow),
            Edge::After => children.iter().rev().find(in_flow),
        };
        let Some(next) = next.and_then(|&id| doc.get_node(id)) else { return false };
        node = next;
    }
}

/// Positions this close are the same one: less than Blink's 1/64 px layout
/// unit, the smallest overflow that moves a line to the next page (measured).
const TOUCHING: f64 = 0.01;

/// The canvas background (the root's, else the body's), when not transparent.
fn canvas_color(doc: &blitz_dom::BaseDocument) -> Option<[u8; 4]> {
    use blitz_dom::util::ToColorColor;
    let color = |id: blitz_dom::NodeId| {
        let styles = doc.get_node(id)?.primary_styles()?;
        let c = styles.get_background().background_color.resolve_to_absolute(&styles.clone_color());
        let c = c.as_color_color().to_rgba8();
        (c.a > 0).then_some([c.r, c.g, c.b, c.a])
    };
    let root = doc.try_root_element()?;
    color(root.id).or_else(|| {
        let body = root
            .children
            .iter()
            .copied()
            .find(|&c| doc.get_node(c).and_then(|n| n.element_data()).is_some_and(|e| &*e.name.local == "body"))?;
        color(body)
    })
}

/// The structure (headings, paragraphs, links) and link targets behind the
/// painted text `runs`.
fn pdf_extras(doc: &blitz_dom::BaseDocument, runs: &[blitz_paint::TextRun], dpr: f64, tagged: bool) -> pdf::Extras {
    use blitz_dom::local_name;
    let mut ex = pdf::Extras { tagged, ..pdf::Extras::default() };
    let root = doc.root_element();
    ex.lang = root.element_data().and_then(|e| e.attr(local_name!("lang"))).map(str::to_owned);
    // Element to its structure element (`None` cached too so text runs inside
    // plain divs/tds/spans don't re-walk to the document root on every run).
    let mut structs: rustc_hash::FxHashMap<blitz_dom::NodeId, Option<u32>> = rustc_hash::FxHashMap::default();
    let kind_of = |id: blitz_dom::NodeId| -> Option<pdf::StructKind> {
        let e = doc.get_node(id)?.element_data()?;
        match &*e.name.local {
            "p" => Some(pdf::StructKind::Paragraph),
            "a" if e.attr(local_name!("href")).is_some() => Some(pdf::StructKind::Link(0)),
            h @ ("h1" | "h2" | "h3" | "h4" | "h5" | "h6") => Some(pdf::StructKind::Heading(h.as_bytes()[1] - b'0')),
            _ => None,
        }
    };
    let target_bounds_cache: std::cell::RefCell<rustc_hash::FxHashMap<blitz_dom::NodeId, Option<Rect>>> =
        std::cell::RefCell::new(rustc_hash::FxHashMap::default());
    let link_target = |id: blitz_dom::NodeId| -> Option<pdf::LinkTarget> {
        let href = doc.get_node(id)?.element_data()?.attr(local_name!("href"))?.trim();
        if let Some(fragment) = href.strip_prefix('#') {
            if fragment.is_empty() || fragment.eq_ignore_ascii_case("top") {
                return Some(pdf::LinkTarget::Internal(0.0, 0.0));
            }
            let target = doc.get_element_by_id(fragment)?;
            let r = (*target_bounds_cache
                .borrow_mut()
                .entry(target)
                .or_insert_with(|| element_bounds(doc, target, dpr)))?;
            return Some(pdf::LinkTarget::Internal(r.x0, r.y0));
        }
        let url = doc.base_url().join(href).ok()?;
        matches!(url.scheme(), "http" | "https" | "mailto" | "file" | "tel" | "ftp")
            .then(|| pdf::LinkTarget::Uri(url.to_string()))
    };
    // The structure element of `id` (made with its ancestors' first).
    fn structure(
        id: blitz_dom::NodeId,
        doc: &blitz_dom::BaseDocument,
        ex: &mut pdf::Extras,
        structs: &mut rustc_hash::FxHashMap<blitz_dom::NodeId, Option<u32>>,
        kind_of: &dyn Fn(blitz_dom::NodeId) -> Option<pdf::StructKind>,
        link_target: &dyn Fn(blitz_dom::NodeId) -> Option<pdf::LinkTarget>,
        dpr: f64,
    ) -> Option<u32> {
        if let Some(&cached) = structs.get(&id) {
            return cached;
        }
        let mut visited: Vec<blitz_dom::NodeId> = Vec::new();
        let mut cur = Some(id);
        let result = loop {
            let Some(c) = cur else { break None };
            if let Some(&cached) = structs.get(&c) {
                break cached;
            }
            if let Some(mut kind) = kind_of(c) {
                let parent = doc.get_node(c).and_then(|n| n.parent).and_then(|p| {
                    blitz_dom::util::ensure_stack(|| structure(p, doc, ex, structs, kind_of, link_target, dpr))
                });
                let index = ex.structs.len() as u32;
                if let pdf::StructKind::Link(_) = kind {
                    let Some(node) = doc.get_node(c) else { break None };
                    // Boxes of their own (block, inline-block): the border box;
                    // inline links get their text's.
                    let boxed = node.primary_styles().is_some_and(|s| !s.clone_display().is_inline_flow());
                    let rects: Vec<Rect> = boxed.then(|| unrounded_bounds(doc, c, dpr)).flatten().into_iter().collect();
                    let boxed = !rects.is_empty();
                    match link_target(c) {
                        Some(target) => {
                            kind = pdf::StructKind::Link(ex.links.len());
                            ex.links.push(pdf::Link { rects, target, structure: index, boxed });
                        }
                        // Not a link we can write: its content goes to its parent.
                        None => {
                            structs.insert(c, parent);
                            break parent;
                        }
                    }
                }
                ex.structs.push(pdf::Struct { kind, parent });
                structs.insert(c, Some(index));
                break Some(index);
            }
            visited.push(c);
            cur = doc.get_node(c).and_then(|n| n.parent);
        };
        for v in visited {
            structs.insert(v, result);
        }
        result
    }
    ex.run_struct.reserve(runs.len());
    for run in runs {
        let s = structure(run.node, doc, &mut ex, &mut structs, &kind_of, &link_target, dpr);
        ex.run_struct.push(s);
        // Inline links cover their text, one area per line.
        let mut cur = s;
        while let Some(i) = cur {
            let st = &ex.structs[i as usize];
            if let pdf::StructKind::Link(l) = st.kind {
                if !ex.links[l].boxed && run.bounds.width() > 0.0 {
                    let rects = &mut ex.links[l].rects;
                    match rects.last_mut() {
                        Some(last)
                            if last.y0 < run.bounds.y1 && run.bounds.y0 < last.y1 && run.bounds.x0 <= last.x1 + 1.0 =>
                        {
                            *last = last.union(run.bounds)
                        }
                        _ => rects.push(run.bounds),
                    }
                }
                break;
            }
            cur = st.parent;
        }
    }
    // Links with no text (images, empty boxes) that have a box.
    for (id, node) in doc.tree().iter() {
        let Some(el) = node.element_data() else { continue };
        if el.name.local == local_name!("a")
            && el.attr(local_name!("href")).is_some()
            && !structs.contains_key(&id)
        {
            let boxed = node.primary_styles().is_some_and(|s| !s.clone_display().is_inline_flow());
            if boxed {
                structure(id, doc, &mut ex, &mut structs, &kind_of, &link_target, dpr);
            }
        }
    }
    // Chrome writes a link's area in whole CSS px, boxes too: a box at 397.5 px starts at 398. Only
    // what the page shows clips it, which is why a full-width link ends at 741.33 px on Letter
    // with 0.4 in margins.
    let snap = |v: f64| (v / dpr).round() * dpr;
    for rect in ex.links.iter_mut().flat_map(|l| l.rects.iter_mut()) {
        *rect = Rect::new(snap(rect.x0), snap(rect.y0), snap(rect.x1), snap(rect.y1));
    }
    ex.links.retain(|l| !l.rects.is_empty());
    ex
}

/// The PDF of painted pages.
fn write_pdf(paint: PdfPaint, cache: &mut pdf::PdfCache) -> Result<PdfOutput, RenderError> {
    let PdfPaint { scene, pages, by_selector, scale, runs, extras, image_dpi, mut timings, .. } = paint;
    let t = Instant::now();
    let placed: Vec<(Rect, Option<pdf::Placement>)> = pages.iter().map(|p| (p.rect, p.placement)).collect();
    let (bytes, stats) = pdf::write(&scene, &placed, scale, &runs, extras.as_deref(), image_dpi, cache)
        .map_err(RenderError::Resource)?;
    timings.raster = t.elapsed();
    Ok(PdfOutput { bytes, pages, by_selector, stats, commands: scene.commands.len(), timings })
}

/// How far the boxes inside `id` reach (CSS px, from its border box's
/// top-left corner): the largest right and bottom edge of any descendant
/// box or its content, transforms ignored, and the box that reaches
/// furthest past `id`'s own size.
fn content_extent(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId) -> (f64, f64, Option<String>) {
    let size = doc.get_node(id).map(|n| n.final_layout().size).unwrap_or_default();
    let (mut right, mut bottom, mut worst, mut culprit) = (0.0f64, 0.0f64, 0.5f64, None);
    let mut stack = vec![(id, 0.0f64, 0.0f64)];
    while let Some((nid, x, y)) = stack.pop() {
        let Some(node) = doc.get_node(nid) else { continue };
        let l = node.final_layout();
        let (nx, ny) = if nid == id { (0.0, 0.0) } else { (x + l.location.x as f64, y + l.location.y as f64) };
        if nid != id {
            let o = node.scrollable_overflow();
            let r = nx + (l.size.width as f64).max(o.x1);
            let b = ny + (l.size.height as f64).max(o.y1);
            right = right.max(r);
            bottom = bottom.max(b);
            let past = (r - size.width as f64).max(b - size.height as f64);
            // `>=`: descendants come later, so the deepest box at that edge wins.
            if past >= worst {
                worst = past;
                culprit = Some(match node.element_data() {
                    Some(e) => format!(
                        "<{} {:?}> {nx:.0},{ny:.0} {:.0}x{:.0} overflow {:.0}x{:.0}",
                        e.name.local,
                        e.attr(blitz_dom::local_name!("class")).unwrap_or(""),
                        l.size.width,
                        l.size.height,
                        o.x1,
                        o.y1
                    ),
                    None => format!("text {:?}", node.text_content().chars().take(30).collect::<String>()),
                });
            }
        }
        if let Some(children) = node.layout_children.borrow().as_ref() {
            for &c in children.iter() {
                stack.push((c, nx, ny));
            }
        }
    }
    (right, bottom, culprit)
}

#[inline]
fn scene_hash_key(
    area: Area,
    opts: &LivePaintOptions,
    geometry_generation: u64,
    page_dark: bool,
) -> Option<mirror::CachedSceneHashKey> {
    let area_tag = match area {
        Area::Viewport => 0,
        Area::FullPage => 1,
        Area::Element => 2,
        Area::Clip { .. } => return None,
    };
    Some(mirror::CachedSceneHashKey {
        area_tag,
        width: opts.width,
        height: opts.height,
        dpr_bits: opts.dpr.to_bits(),
        scroll_x_bits: opts.scroll_x.to_bits(),
        scroll_y_bits: opts.scroll_y.to_bits(),
        background: opts.background,
        clip: opts.clip,
        geometry_generation,
        page_dark,
    })
}

/// The border box of `id` in device px, document coordinates, through the
/// same translated/transformed positioning chain as painting (layout-only
/// coordinates crop the wrong region for translated bottom sheets and scaled
/// component ancestors).
pub(crate) fn element_bounds(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, dpr: f64) -> Option<Rect> {
    bounds_of(doc, id, dpr, true)
}

/// [`element_bounds`] before pixel snapping (a link's area in a print layout,
/// as Chrome writes it).
fn unrounded_bounds(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, dpr: f64) -> Option<Rect> {
    bounds_of(doc, id, dpr, false)
}

fn bounds_of(doc: &blitz_dom::BaseDocument, id: blitz_dom::NodeId, dpr: f64, snapped: bool) -> Option<Rect> {
    let layout = |n: &blitz_dom::Node| if snapped { *n.final_layout() } else { doc.physical_unrounded_layout(n.id) };
    let size = layout(doc.get_node(id)?).size;
    let mut chain = Vec::new();
    let mut current = Some(id);
    while let Some(current_id) = current {
        let current_node = doc.get_node(current_id)?;
        chain.push(current_id);
        current = current_node.containing_block();
    }
    let mut transform = Affine::IDENTITY;
    for current_id in chain.into_iter().rev() {
        let current_node = doc.get_node(current_id)?;
        let location = layout(current_node).location;
        transform = transform
            * Affine::translate((location.x as f64 * dpr, location.y as f64 * dpr))
            * current_node.transform().as_deref().copied().unwrap_or_default();
        if current_id != id {
            let scroll = current_node.scroll_offset();
            transform *= Affine::translate((-scroll.x * dpr, -scroll.y * dpr));
        }
    }
    Some(transform.transform_rect_bbox(Rect::new(0.0, 0.0, size.width as f64 * dpr, size.height as f64 * dpr)))
}

/// Whether an HTML element's attribute/style/class mutation is eligible for the
/// dirty-rect partial-paint fast path (excludes document roots, replaced/media/form
/// elements, and table structural containers whose attributes can affect external layout).
fn is_safe_dirty_element_name(name: &blitz_dom::QualName) -> bool {
    if name.ns != blitz_dom::ns!(html) {
        return false;
    }
    !matches!(
        &*name.local,
        "html"
            | "body"
            | "head"
            | "style"
            | "link"
            | "script"
            | "title"
            | "meta"
            | "base"
            | "img"
            | "picture"
            | "source"
            | "svg"
            | "math"
            | "canvas"
            | "video"
            | "audio"
            | "iframe"
            | "object"
            | "embed"
            | "input"
            | "textarea"
            | "select"
            | "option"
            | "optgroup"
            | "button"
            | "progress"
            | "meter"
            | "details"
            | "summary"
            | "dialog"
            | "fieldset"
            | "legend"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "colgroup"
            | "col"
    )
}

/// Checks that `style` has no effects (`filter`, `backdrop-filter`, `mix-blend-mode`)
/// or out-of-flow positioning that could escape the tracked dirty bounding box.
fn style_is_dirty_safe(style: &style::properties::ComputedValues, is_target: bool) -> bool {
    let effects = style.get_effects();
    if !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || effects.mix_blend_mode != style::computed_values::mix_blend_mode::T::Normal
    {
        return false;
    }
    let pos = style.get_box().position;
    if pos == style::computed_values::position::T::Fixed {
        return false;
    }
    if !is_target && pos == style::computed_values::position::T::Absolute {
        return false;
    }
    true
}

/// Captures `(node_id, style_ptr, had_bg_image)` for every node in `mutated_els`'s subtrees.
/// The styles a dirty tile's safety is judged by, as they were before its changes applied.
#[derive(Default)]
struct DirtyTrackedStyles {
    /// `(node, style, had a background image)` of the mutated elements and their descendants.
    subtree: Vec<(blitz_dom::NodeId, usize, bool)>,
    /// `(node, style)` of the mutated elements' ancestors: the style traversal visits them on
    /// its way down, and must leave them as they were.
    ancestors: Vec<(blitz_dom::NodeId, usize)>,
}

fn collect_dirty_tracked_styles(doc: &blitz_dom::BaseDocument, mutated_els: &[blitz_dom::NodeId]) -> DirtyTrackedStyles {
    let mut ancestors: Vec<(blitz_dom::NodeId, usize)> = Vec::new();
    for &el_id in mutated_els {
        let mut cur = doc.get_node(el_id).and_then(|n| n.parent);
        while let Some(id) = cur {
            let Some(node) = doc.get_node(id) else { break };
            if node.element_data().is_some() && !mutated_els.contains(&id) && !ancestors.iter().any(|&(a, _)| a == id) {
                ancestors.push((id, node.primary_styles().map_or(0, |s| (&*s) as *const _ as usize)));
            }
            cur = node.parent;
        }
    }
    DirtyTrackedStyles { subtree: collect_dirty_subtree_styles(doc, mutated_els), ancestors }
}

fn collect_dirty_subtree_styles(
    doc: &blitz_dom::BaseDocument,
    mutated_els: &[blitz_dom::NodeId],
) -> Vec<(blitz_dom::NodeId, usize, bool)> {
    let mut tracked_styles = Vec::new();
    if mutated_els.is_empty() {
        return tracked_styles;
    }
    let mut seen = rustc_hash::FxHashSet::default();
    let mut stack = Vec::new();
    for &el_id in mutated_els {
        if seen.insert(el_id) {
            stack.push(el_id);
        }
        while let Some(nid) = stack.pop() {
            let Some(node) = doc.get_node(nid) else { continue };
            let ptr = node.primary_styles().map_or(0, |s| (&*s) as *const _ as usize);
            let had_bg = node
                .primary_styles()
                .is_some_and(|s| !s.get_background().background_image.0.is_empty());
            tracked_styles.push((nid, ptr, had_bg));
            for &child in &node.children {
                if seen.insert(child) {
                    stack.push(child);
                }
            }
        }
    }
    tracked_styles
}

/// Verifies post-style that every restyle stayed inside `tracked_styles` (no sibling or
/// ancestor selector invalidated an untracked node outside the dirty region).
fn fast_subtree_styles_safe(
    doc: &blitz_dom::BaseDocument,
    tracked_styles: &DirtyTrackedStyles,
    mutated_els: &[blitz_dom::NodeId],
    restyle_delta: u64,
) -> bool {
    if mutated_els.is_empty() {
        return restyle_delta == 0;
    }
    // The traversal's way down to the mutated elements: visited, and styled as before. An
    // ancestor outside the subtree that is not a tile's to repaint has no slack: one whose
    // style changed (a `:has()` rule) refuses the tile, and any node visited beyond these and
    // the subtree's own (a sibling, a popover) exceeds the count below.
    let mut known_inside_styled = 0u64;
    for &(nid, old_ptr) in &tracked_styles.ancestors {
        if tracked_styles.subtree.iter().any(|&(id, ..)| id == nid) {
            continue;
        }
        let Some(node) = doc.get_node(nid) else {
            return false;
        };
        if node.primary_styles().map_or(0, |s| (&*s) as *const _ as usize) != old_ptr {
            return false;
        }
        known_inside_styled += 1;
    }
    for &(nid, old_ptr, had_bg) in &tracked_styles.subtree {
        let Some(node) = doc.get_node(nid) else {
            return false;
        };
        let Some(style) = node.primary_styles() else {
            // A node that has no style of its own, before and after (a text node).
            if old_ptr == 0 && node.element_data().is_none() {
                continue;
            }
            return false;
        };
        if !style_is_dirty_safe(&style, mutated_els.contains(&nid)) {
            return false;
        }
        if !had_bg && !style.get_background().background_image.0.is_empty() {
            return false;
        }
        let new_ptr = (&*style as *const _) as usize;
        if new_ptr != old_ptr || mutated_els.contains(&nid) {
            known_inside_styled += 1;
        }
    }
    restyle_delta <= known_inside_styled
}

/// Finds the paint target for an element mutation: if the element sits inside an
/// inline root (e.g. a `<span>` inside `<p>`), returns that enclosing inline root;
/// otherwise returns the element itself. Rejects elements under `<svg>`, `<math>`,
/// `<style>`, `<script>`, `<textarea>`, `<option>`, or any ancestor with CSS
/// `filter`, `backdrop-filter`, or `mix-blend-mode`.
fn find_safe_dirty_target(doc: &blitz_dom::BaseDocument, el_id: blitz_dom::NodeId) -> Option<blitz_dom::NodeId> {
    let node = doc.get_node(el_id)?;
    let el = node.element_data()?;
    if !is_safe_dirty_element_name(&el.name) {
        return None;
    }
    let style = node.primary_styles()?;
    if !style_is_dirty_safe(&style, true) {
        return None;
    }
    let mut inline_root = None;
    let mut cur = node.parent;
    while let Some(id) = cur {
        let ancestor = doc.get_node(id)?;
        if let Some(ael) = ancestor.element_data() {
            if ael.name.ns == blitz_dom::ns!(svg) || ael.name.ns == blitz_dom::ns!(mathml) {
                return None;
            }
            if matches!(&*ael.name.local, "style" | "script" | "title" | "textarea" | "option") {
                return None;
            }
        }
        if let Some(style) = ancestor.primary_styles() {
            let effects = style.get_effects();
            if !effects.filter.0.is_empty()
                || !effects.backdrop_filter.0.is_empty()
                || effects.mix_blend_mode != style::computed_values::mix_blend_mode::T::Normal
            {
                return None;
            }
        }
        if inline_root.is_none() && ancestor.flags.is_inline_root() {
            inline_root = Some(id);
        }
        cur = ancestor.parent;
    }
    Some(inline_root.unwrap_or(el_id))
}

/// Walks `target_id`'s element subtree (capped at 64 elements), verifying every
/// element is dirty-safe and recording `(node_id, primary_style_ptr, is_target)`
/// so post-layout we can prove no outside element was restyled.
fn collect_safe_subtree_styles(
    doc: &blitz_dom::BaseDocument,
    target_id: blitz_dom::NodeId,
    out: &mut Vec<(blitz_dom::NodeId, usize, bool)>,
) -> bool {
    const MAX_SUBTREE_ELEMENTS: usize = 64;
    let mut stack = vec![target_id];
    let mut seen = rustc_hash::FxHashSet::default();
    for &(existing, ..) in out.iter() {
        seen.insert(existing);
    }
    let mut count = 0usize;
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else { return false };
        if let Some(el) = node.element_data() {
            count += 1;
            if count > MAX_SUBTREE_ELEMENTS {
                return false;
            }
            if el.name.ns == blitz_dom::ns!(svg)
                || el.name.ns == blitz_dom::ns!(mathml)
                || matches!(&*el.name.local, "style" | "script" | "iframe" | "canvas" | "video")
            {
                return false;
            }
            let is_target = id == target_id;
            let Some(style) = node.primary_styles() else { return false };
            if !style_is_dirty_safe(&style, is_target) {
                return false;
            }
            if seen.insert(id) {
                let ptr = (&*style as *const _) as usize;
                out.push((id, ptr, is_target));
            }
        }
        for &child in &node.children {
            stack.push(child);
        }
    }
    true
}

/// Walks up from a text node to its enclosing inline root, rejecting text inside
/// `<style>`, `<script>`, `<title>`, `<textarea>`, `<option>`, `<svg>`, or `<math>`,
/// or under any element with CSS `filter`, `backdrop-filter`, or `mix-blend-mode`.
fn find_safe_inline_root(doc: &blitz_dom::BaseDocument, text_id: blitz_dom::NodeId) -> Option<blitz_dom::NodeId> {
    let mut cur = doc.get_node(text_id)?.parent;
    let mut inline_root = None;
    while let Some(id) = cur {
        let node = doc.get_node(id)?;
        if let Some(el) = node.element_data() {
            if el.name.ns == blitz_dom::ns!(svg) || el.name.ns == blitz_dom::ns!(mathml) {
                return None;
            }
            if matches!(&*el.name.local, "style" | "script" | "title" | "textarea" | "option") {
                return None;
            }
        }
        if let Some(style) = node.primary_styles() {
            let effects = style.get_effects();
            if !effects.filter.0.is_empty()
                || !effects.backdrop_filter.0.is_empty()
                || effects.mix_blend_mode != style::computed_values::mix_blend_mode::T::Normal
            {
                return None;
            }
        }
        if inline_root.is_none() && node.flags.is_inline_root() {
            inline_root = Some(id);
        }
        cur = node.parent;
    }
    inline_root
}

/// A node a fast change repaints: it, whether it is an inline root, its layout size and
/// location, its bounds and its ink on screen, as they were before the change.
type FastTarget = (blitz_dom::NodeId, bool, (f32, f32), (f32, f32), Rect, Rect);

/// The nodes `changes` repaint, as they are now, and the elements they mutate. `None`: a
/// change is not one a dirty tile can show.
fn track_fast_targets(
    m: &mirror::Mirror,
    changes: &[pyro_dom::snapshot::FastDomChange<'_>],
    dpr: f64,
    (scroll_x, scroll_y): (f64, f64),
) -> Option<(Vec<FastTarget>, Vec<blitz_dom::NodeId>)> {
    let mut tracked: Vec<FastTarget> = Vec::new();
    let mut mutated_els: Vec<blitz_dom::NodeId> = Vec::new();
    for change in changes {
        let target_id = match *change {
            pyro_dom::snapshot::FastDomChange::Text { key, .. } => {
                let text_id = m.node(key)?;
                let text_node = m.doc.get_node(text_id)?;
                if text_node.text_data().is_none_or(|t| t.content.is_empty()) {
                    return None;
                }
                find_safe_inline_root(&m.doc, text_id)?
            }
            pyro_dom::snapshot::FastDomChange::PlainElementAttrs { key, attrs, .. } => {
                if attrs.iter().any(|a| matches!(&*a.name.local, "lang" | "start" | "reversed" | "value")) {
                    return None;
                }
                let el_id = m.node(key)?;
                if !mutated_els.contains(&el_id) {
                    mutated_els.push(el_id);
                }
                find_safe_dirty_target(&m.doc, el_id)?
            }
            // (The text node itself is replaced: not judged as a tile; a full paint.)
            pyro_dom::snapshot::FastDomChange::ReplaceSingleText { .. } => return None,
        };
        if tracked.iter().any(|t| t.0 == target_id) {
            continue;
        }
        let node = m.doc.get_node(target_id)?;
        let layout = *node.final_layout();
        let bounds = element_bounds(&m.doc, target_id, dpr)?;
        let ink = node_ink_screen_bbox(&m.doc, target_id, dpr, scroll_x, scroll_y)?;
        tracked.push((
            target_id,
            node.flags.is_inline_root(),
            (layout.size.width, layout.size.height),
            (layout.location.x, layout.location.y),
            bounds,
            ink,
        ));
    }
    Some((tracked, mutated_els))
}

/// After the change and its layout: the union of each target's ink before and now, or `None`
/// when a target's layout, bounds or inline-root status moved (a tile cannot show that).
fn verify_fast_targets(
    m: &mirror::Mirror,
    tracked: &[FastTarget],
    dpr: f64,
    (scroll_x, scroll_y): (f64, f64),
) -> Option<Option<Rect>> {
    let mut dirty: Option<Rect> = None;
    for &(target_id, was_inline_root, old_size, old_loc, old_bounds, old_ink) in tracked {
        let node = m.doc.get_node(target_id)?;
        if node.flags.is_inline_root() != was_inline_root {
            return None;
        }
        let layout = *node.final_layout();
        if (layout.size.width, layout.size.height) != old_size || (layout.location.x, layout.location.y) != old_loc {
            return None;
        }
        if element_bounds(&m.doc, target_id, dpr)? != old_bounds {
            return None;
        }
        let u = old_ink.union(node_ink_screen_bbox(&m.doc, target_id, dpr, scroll_x, scroll_y)?);
        dirty = Some(dirty.map_or(u, |d| d.union(u)));
    }
    Some(dirty)
}

/// Screen-space (viewport-scrolled) ink bounding box of `id` in device pixels,
/// expanded for scrollable overflow, box-shadow, outline, text-shadow, and AA margin.
/// Returns `None` if `id` or any containing block is `position: fixed` while the viewport is
/// scrolled (unscrolled, a fixed box is where its layout says, as any other; an app shell is
/// often one fixed box around the whole page), or has a non-finite transform.
fn node_ink_screen_bbox(
    doc: &blitz_dom::BaseDocument,
    id: blitz_dom::NodeId,
    dpr: f64,
    scroll_x: f64,
    scroll_y: f64,
) -> Option<Rect> {
    let node = doc.get_node(id)?;
    let size = node.final_layout().size;
    let mut chain = Vec::new();
    let mut current = Some(id);
    while let Some(current_id) = current {
        let current_node = doc.get_node(current_id)?;
        if current_node
            .primary_styles()
            .is_some_and(|s| s.get_box().position == style::computed_values::position::T::Fixed)
            && (scroll_x != 0.0 || scroll_y != 0.0)
        {
            return None;
        }
        chain.push(current_id);
        current = current_node.containing_block();
    }
    let mut transform = Affine::IDENTITY;
    for current_id in chain.into_iter().rev() {
        let current_node = doc.get_node(current_id)?;
        let location = current_node.final_layout().location;
        transform = transform
            * Affine::translate((location.x as f64 * dpr, location.y as f64 * dpr))
            * current_node.transform().as_deref().copied().unwrap_or_default();
        if current_id != id {
            let scroll = current_node.scroll_offset();
            transform *= Affine::translate((-scroll.x * dpr, -scroll.y * dpr));
        }
    }
    if !transform.is_finite() {
        return None;
    }
    let mut local =
        Rect::new(0.0, 0.0, size.width as f64 * dpr, size.height as f64 * dpr).union(*node.scrollable_overflow());
    let mut ox = 4.0 * dpr;
    let mut oy = 4.0 * dpr;
    if let Some(style) = node.primary_styles() {
        for s in style.get_effects().box_shadow.0.iter() {
            if !s.inset {
                let extra = s.spread.px().max(0.0) as f64 + s.base.blur.px().max(0.0) as f64 * 2.0;
                ox = ox.max((s.base.horizontal.px().abs() as f64 + extra) * dpr + 4.0 * dpr);
                oy = oy.max((s.base.vertical.px().abs() as f64 + extra) * dpr + 4.0 * dpr);
            }
        }
        let outline = style.get_outline();
        let w = outline.outline_width.0.to_f64_px();
        if w > 0.0 {
            let reach = (w + outline.outline_offset.px(w).max(0.0) + 2.0) * dpr;
            ox = ox.max(reach);
            oy = oy.max(reach);
        }
        for s in style.get_inherited_text().text_shadow.0.iter() {
            let blur = s.blur.px().max(0.0) as f64 * 2.0;
            ox = ox.max((s.horizontal.px().abs() as f64 + blur) * dpr + 4.0 * dpr);
            oy = oy.max((s.vertical.px().abs() as f64 + blur) * dpr + 4.0 * dpr);
        }
    }
    local = local.inflate(ox, oy);
    let doc_bbox = transform.transform_rect_bbox(local);
    let screen = Rect::new(
        doc_bbox.x0 - scroll_x * dpr,
        doc_bbox.y0 - scroll_y * dpr,
        doc_bbox.x1 - scroll_x * dpr,
        doc_bbox.y1 - scroll_y * dpr,
    );
    screen.x0.is_finite().then_some(screen).filter(|r| r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite())
}

fn navigation_urls_of(
    urls: &(Option<String>, Option<String>, Option<String>),
) -> style::device::servo::NavigationUrls {
    let parse = |u: Option<&str>| u.and_then(|s| url::Url::parse(s).ok()).map(style::servo_arc::Arc::new);
    style::device::servo::NavigationUrls {
        at: parse(urls.0.as_deref()),
        from: parse(urls.1.as_deref()),
        to: parse(urls.2.as_deref()),
    }
}

fn viewport_of(snap: &Snapshot) -> BlitzViewport {
    let dpr = snap.device_scale_factor.clamp(0.1, 16.0);
    let physical = |css: u32| (css as f64 * dpr).round() as u32;
    let mut viewport = BlitzViewport::new(
        physical(snap.width),
        physical(snap.height),
        dpr as f32,
        if snap.dark { ColorScheme::Dark } else { ColorScheme::Light },
    );
    viewport.input = snap.input;
    viewport
}

fn restore_screen_viewport(m: &mut mirror::Mirror) -> bool {
    let Some(vp) = m.pending_screen_viewport.take() else {
        return false;
    };
    m.print_layout_size = None;
    m.doc.set_layout_size(None);
    m.doc.set_viewport(vp);
    true
}

fn update_mirror_viewport(m: &mut mirror::Mirror, viewport: (u32, u32, f64, bool, bool)) -> bool {
    let restored = restore_screen_viewport(m);
    let (w, h, dpr, dark, print) = viewport;
    let dpr_bits = dpr.to_bits();
    if (m.viewport.0, m.viewport.1, m.viewport.2, m.viewport.3, m.viewport.4) == (w, h, dpr_bits, dark, print) {
        return restored;
    }
    let clamped_dpr = dpr.clamp(0.1, 16.0);
    let physical = |css: u32| (css as f64 * clamped_dpr).round() as u32;
    let mut vp = BlitzViewport::new(
        physical(w),
        physical(h),
        clamped_dpr as f32,
        if dark { ColorScheme::Dark } else { ColorScheme::Light },
    );
    vp.input = m.viewport.5;
    m.doc.set_viewport(vp);
    m.doc.set_media_type(media_type(print));
    m.viewport.0 = w;
    m.viewport.1 = h;
    m.viewport.2 = dpr_bits;
    m.viewport.3 = dark;
    m.viewport.4 = print;
    m.live_fb_meta = None;
    m.cached_scene_hash = None;
    m.geometry = Default::default();
    true
}

pub type ViewportKey = (u32, u32, u64, bool, bool, InputCapabilities, MediaEnvironment, bool);

fn viewport_key(snap: &Snapshot) -> ViewportKey {
    (snap.width, snap.height, snap.device_scale_factor.to_bits(), snap.dark, snap.print, snap.input, snap.media_environment, default_classic_scrollbars())
}

fn media_type(print: bool) -> style::media_queries::MediaType {
    match print {
        true => style::media_queries::MediaType::print(),
        false => style::media_queries::MediaType::screen(),
    }
}

/// Frames of at least this many device px (3840x2160 is 8.3 M) are rasterized
/// on [`raster_threads`] threads. At 1280x720 (921 K px) worker hand-offs cost
/// extra CPU and IPC contention, so 2M+ px frames use threads while 720p stays
/// single-threaded.
const THREADED_RASTER_PIXELS: usize = 2_000_000;

/// [`THREADED_RASTER_PIXELS`], or `PYRO_THREADED_RASTER_PIXELS`: an interactive host with a few
/// pages (Pyro Studio) rasterizes every frame on threads, since a frame's latency matters there
/// more than the CPU spent on hand-offs.
fn threaded_raster_pixels() -> usize {
    static PIXELS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *PIXELS.get_or_init(|| {
        std::env::var("PYRO_THREADED_RASTER_PIXELS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(THREADED_RASTER_PIXELS)
    })
}

/// Raster threads for large frames: `PYRO_RASTER_THREADS` (0: none, every
/// frame on the render thread), else vello_cpu's default, one less than the
/// cores, at most 8.
pub fn raster_threads() -> u16 {
    static THREADS: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| {
        match std::env::var("PYRO_RASTER_THREADS").ok().and_then(|v| v.trim().parse::<u16>().ok()) {
            Some(n) => n.min(64),
            None => std::thread::available_parallelism().map_or(0, |n| (n.get() - 1).min(8) as u16),
        }
    })
}

fn element_raster_bounds(scaled_size: kurbo::Size, scaled_ink: kurbo::Rect) -> Option<(f64, f64, u32, u32)> {
    let border_w = scaled_size.width.ceil().max(0.0) as u32;
    let border_h = scaled_size.height.ceil().max(0.0) as u32;
    if border_w == 0 || border_h == 0 || border_w > MAX_WIDTH || border_h > MAX_HEIGHT {
        return None;
    }
    let ink_x0 = scaled_ink.x0.floor();
    let ink_y0 = scaled_ink.y0.floor();
    let ink_w = (scaled_ink.x1.ceil() - ink_x0).max(0.0) as u32;
    let ink_h = (scaled_ink.y1.ceil() - ink_y0).max(0.0) as u32;
    if ink_w > 0 && ink_h > 0 && ink_w <= MAX_WIDTH && ink_h <= MAX_HEIGHT {
        Some((ink_x0, ink_y0, ink_w, ink_h))
    } else {
        Some((0.0, 0.0, border_w, border_h))
    }
}

struct CapturedElementScene {
    scene: std::sync::Arc<Scene>,
    size: kurbo::Size,
    ink: kurbo::Rect,
    threshold: Option<u8>,
}

impl pyro_dom::geometry::ElementScene for CapturedElementScene {
    fn rasterize(&self, scale: f64) -> Option<(u32, u32, Vec<u8>, f64, f64)> {
        let scale = scale.clamp(0.1, 16.0);
        let scaled_size = kurbo::Size::new(self.size.width * scale, self.size.height * scale);
        let scaled_ink = kurbo::Rect::new(
            self.ink.x0 * scale,
            self.ink.y0 * scale,
            self.ink.x1 * scale,
            self.ink.y1 * scale,
        );
        let (ox, oy, width, height) = element_raster_bounds(scaled_size, scaled_ink)?;
        let mut data = vec![0u8; width as usize * height as usize * 4];
        let xform = Affine::translate((-ox, -oy)) * Affine::scale(scale);
        with_pooled_cpu_renderer(width, height, self.threshold, |renderer| {
            renderer.render(
                |p| {
                    p.reset();
                    p.append_scene((*self.scene).clone(), xform);
                },
                &mut data,
            );
        });
        Some((width, height, data, ox / scale, oy / scale))
    }
}

/// The renderer in `slot`, made with `threads` raster threads, or resized (keeping them).
fn ensure_cpu(
    slot: &mut Option<(VelloCpuImageRenderer, (u32, u32))>,
    w: u32,
    h: u32,
    threads: u16,
) -> &mut VelloCpuImageRenderer {
    match slot {
        Some((_, size)) if *size == (w, h) => {}
        Some((r, size)) => {
            r.resize(w, h);
            *size = (w, h);
        }
        None => *slot = Some((VelloCpuImageRenderer::with_threads(w, h, threads), (w, h))),
    }
    &mut slot.as_mut().expect("renderer").0
}

#[cfg_attr(not(feature = "gpu"), allow(dead_code))]
fn ensure<R: ImageRenderer>(slot: &mut Option<(R, (u32, u32))>, w: u32, h: u32) -> &mut R {
    match slot {
        Some((_, size)) if *size == (w, h) => {}
        Some((r, size)) => {
            r.resize(w, h);
            *size = (w, h);
        }
        None => *slot = Some((R::new(w, h), (w, h))),
    }
    &mut slot.as_mut().expect("renderer").0
}

#[cfg(test)]
mod settle_resolution_tests {
    use super::chrome_page_geometry;

    /// (paper in, margins in) -> page size pt, origin px, content size pt, measured on Chrome 156.
    #[test]
    fn page_geometry_matches_chrome() {
        for (paper, margins, page, origin, content) in [
            // Letter 0.4 in: margins are 28 pt, the origin 37 px, the content 556 x 736 pt.
            ((8.5, 11.0), [0.4; 4], (612.0, 792.0), (37.0, 37.0), (556.0, 736.0)),
            // 1 cm is 28.35 pt.
            ((8.5, 11.0), [1.0 / 2.54; 4], (612.0, 792.0), (37.0, 37.0), (556.0, 736.0)),
            ((8.5, 11.0), [0.5; 4], (612.0, 792.0), (48.0, 48.0), (540.0, 720.0)),
            ((8.5, 11.0), [0.0; 4], (612.0, 792.0), (0.0, 0.0), (612.0, 792.0)),
            // 29 pt = 38.67 px and 8 pt = 10.67 px round up, 28 pt = 37.33 px down.
            ((8.5, 11.0), [0.41; 4], (612.0, 792.0), (39.0, 39.0), (554.0, 734.0)),
            ((8.5, 11.0), [0.123; 4], (612.0, 792.0), (11.0, 11.0), (596.0, 776.0)),
            // Top, right, bottom, left round on their own.
            ((8.5, 11.0), [0.3, 0.2, 0.7, 0.9], (612.0, 792.0), (28.0, 85.0), (534.0, 721.0)),
            // A4: 596 x 842 pt on a 300 dpi grid.
            ((8.27, 11.69), [0.4; 4], (595.92, 841.92), (37.0, 37.0), (540.0, 786.0)),
            ((8.2677165, 11.6929134), [0.0; 4], (595.92, 841.92), (0.0, 0.0), (596.0, 842.0)),
            ((8.27, 11.69), [0.77, 0.13, 0.21, 0.55], (595.92, 841.92), (73.0, 52.0), (548.0, 772.0)),
            // Playwright's A4: 843 pt is 3512.5 dots, which lands on 3512 (and 1191 pt, 4962.5, on 4963).
            ((8.27, 11.7), [0.0; 4], (595.92, 842.88), (0.0, 0.0), (596.0, 843.0)),
            ((11.7, 16.54), [0.0; 4], (842.88, 1191.12), (0.0, 0.0), (843.0, 1191.0)),
            // 289 x 363 pt.
            ((4.01, 5.03), [0.4; 4], (288.96, 363.12), (37.0, 37.0), (233.0, 307.0)),
        ] {
            let ((w, h), [top, right, bottom, left]) = chrome_page_geometry(paper, margins).unwrap();
            let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
            let at = format!("{paper:?} {margins:?}");
            assert!(close(w * 0.75, page.0) && close(h * 0.75, page.1), "page {at}: {w} {h}");
            assert!(close(top, origin.0) && close(left, origin.1), "origin {at}: {top} {left}");
            assert!(close((w - left - right) * 0.75, content.0), "content width {at}");
            assert!(close((h - top - bottom) * 0.75, content.1), "content height {at}");
        }
    }

    #[test]
    fn an_empty_content_area_has_no_geometry() {
        // Chrome: 0.5 + 0.5 in on 1 in fails; 0.497 in is 35 pt, which leaves 2 pt.
        assert!(chrome_page_geometry((1.0, 1.0), [0.5, 0.0, 0.5, 0.0]).is_none());
        assert!(chrome_page_geometry((1.0, 1.0), [0.497, 0.0, 0.497, 0.0]).is_some());
        assert!(chrome_page_geometry((1.0, 1.0), [0.0, 0.5, 0.0, 0.5]).is_none());
        // 1.001 in rounds up to 73 pt.
        assert!(chrome_page_geometry((1.001, 1.0), [0.0, 0.5, 0.0, 0.5]).is_some());
    }

    use super::*;
    use pyro_dom::parse::{parse_document, DomRef};
    use pyro_dom::snapshot::{render_key, RenderHtml, RenderNodeKind};
    use std::{cell::RefCell, rc::Rc};

    struct NoFetch;
    impl Fetcher for NoFetch {
        fn fetch(&self, _url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
            done(Err("offline".into()));
        }
    }

    fn fixture(html: &str) -> (Snapshot, u64) {
        let dom: DomRef = Rc::new(RefCell::new(pyro_dom::Dom::new()));
        let doc = parse_document(&dom, "http://test/", html);
        let d = dom.borrow();
        let target = render_key(d.get_element_by_id(doc, "box").unwrap().unwrap());
        let tree = d
            .render_tree(
                doc,
                &RenderHtml { style_text: &|_| None, stylesheet_href: &|_| None, mark: None, adopted: None },
            )
            .unwrap();
        let tree = Tree {
            nodes: tree
                .nodes
                .into_iter()
                .map(|node| TreeNode {
                    key: node.key,
                    parent: node.parent,
                    kind: match node.kind {
                        RenderNodeKind::Element { name, attrs } => TreeKind::Element { name, attrs },
                        RenderNodeKind::Text(text) => TreeKind::Text(text),
                    },
                })
                .collect(),
        };
        (
            Snapshot {
                base_url: "http://test/".into(),
                width: 200,
                height: 100,
                device_scale_factor: 1.0,
                live: Some(Live { page: 1, tree: Arc::new(tree), clip: None, interaction: None }),
                ..Default::default()
            },
            target,
        )
    }

    /// A transition tree's boxes are anonymous nodes created flagged (`damaged_descendants`) that no clearing pass
    /// reaches, so their flag stays set after the scope and the root were cleaned. Damage on one of them (a containing
    /// block that lost a hoisted box, the tree's teardown) must still flag its ancestors: `mark_damaged` used to stop at
    /// the box's own set flag, leaving the damage out of reach of every walk that skips a clean subtree (and, with
    /// debug assertions, tripping the "a flagged node's ancestors are flagged" assertion).
    #[test]
    fn damage_in_a_transition_tree_flags_the_scope_and_the_root() {
        let (snap, key) = fixture("<!doctype html><style>body{margin:0}#box{width:50px;height:20px;view-transition-name:t}</style><div id=box></div>");
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let tile = TransitionBox { key, name: "t".into(), size: (50.0, 20.0), transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], transform_3d: None, ink: [0.0; 4], image: None, group_styles: String::new(), group_classes: Vec::new(), containing_group: None, children_border: String::new(), children_border_insets: [0.0, 0.0] };
        assert!(renderer.set_transition_boxes(1, key, &[tile.clone()], &[tile]).is_some());
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let doc = &renderer.mirrors[&1].doc;
        let scope = renderer.mirrors[&1].node(key).unwrap();
        let boxes: Vec<_> = doc.tree().iter().filter(|(_, n)| n.is_anonymous() && n.parent == Some(scope)).map(|(id, _)| id).collect();
        assert!(!boxes.is_empty(), "the tree's root box hangs off the scope");
        assert!(!doc.get_node(scope).unwrap().has_damaged_descendants(), "the resolve cleaned the scope");
        assert!(!doc.root_element().has_damaged_descendants(), "and the root");
        let tree_box = doc.get_node(boxes[0]).unwrap();
        assert!(tree_box.has_damaged_descendants(), "a tree box keeps the flag it was created with");
        tree_box.mark_damaged();
        assert!(doc.get_node(scope).unwrap().has_damaged_descendants(), "damage in the tree reaches the scope");
        assert!(doc.root_element().has_damaged_descendants(), "and the root");
    }

    #[test]
    fn settled_clean_prepare_resolves_once_with_identical_geometry_and_paint() {
        let (snap, key) = fixture("<!doctype html><style>body{margin:0}#box{width:50px;height:20px;background:blue}</style><div id=box></div>");
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        let before = renderer.paint(&snap, Area::Viewport, &fetcher).unwrap().hash;
        let generation = renderer.mirrors[&1].doc.root_node().tree().geometry_generation();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let advances = renderer.mirrors[&1].doc.root_node().tree().geometry_generation() - generation;
        let bounds = renderer.element_box(1, key).unwrap();
        assert_eq!((bounds.x, bounds.y, bounds.width, bounds.height), (0.0, 0.0, 50.0, 20.0));
        assert_eq!(renderer.paint(&snap, Area::Viewport, &fetcher).unwrap().hash, before);
        eprintln!("clean prepare full resolve generation advances={advances}");
        assert_eq!(advances, 0, "unchanged document does not bump geometry_generation");
    }

    #[test]
    fn rootless_live_prepare_and_delta_remain_safe() {
        let (snap, _) = fixture("<!doctype html><div id=box></div>");
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let mut empty = snap.clone();
        empty.live.as_mut().unwrap().tree = Arc::new(Tree::default());
        renderer.sync_layout(&empty, &fetcher).unwrap();
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        renderer
            .sync_delta(
                1,
                &[DeltaOp::Children { parent: None, kids: Vec::new(), nodes: Vec::new() }],
                (200, 100, 1.0, false, false),
                false,
            )
            .unwrap();
    }

    type Delivery = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;
    #[derive(Default)]
    struct PartialState {
        trigger: bool,
        delivered: bool,
        image: Option<Delivery>,
    }
    #[derive(Default)]
    struct PartialResources {
        state: Mutex<PartialState>,
        held: Mutex<Vec<Delivery>>,
    }
    impl Fetcher for PartialResources {
        fn fetch(&self, url: String, done: Delivery) {
            let image = if url.ends_with("late.svg") {
                let mut state = self.state.lock().unwrap();
                if state.trigger {
                    state.delivered = true;
                    Some(done)
                } else {
                    state.image = Some(done);
                    None
                }
            } else if url.ends_with("trigger.ttf") {
                let image = {
                    let mut state = self.state.lock().unwrap();
                    state.trigger = true;
                    let image = state.image.take();
                    state.delivered |= image.is_some();
                    image
                };
                self.held.lock().unwrap().push(done);
                image
            } else {
                self.held.lock().unwrap().push(done);
                None
            };
            if let Some(done) = image {
                done(Ok(br#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20"><rect width="60" height="20" fill="blue"/></svg>"#.to_vec()));
            }
        }
    }

    #[test]
    fn late_resource_after_fallback_is_resolved_when_another_resource_times_out() {
        // The font is first requested during fallback resolution. Deliver A
        // into Bridge's channel then, while B/font remain pending. Bridge
        // handles A on its next receive, then reaches the deadline with prior
        // positive passes: the final resolve must apply A's intrinsic size.
        let (snap,key) = fixture("<!doctype html><style>@font-face{font-family:SettlePartial;src:url(trigger.ttf)}body{margin:0;font-family:SettlePartial,serif}img{display:block}</style>font trigger<img id=box src=late.svg><img src=never.svg>");
        let partial = Arc::new(PartialResources::default());
        let fetcher: Arc<dyn Fetcher> = partial.clone();
        let mut renderer = Renderer::new();
        renderer.fetch_timeout = Duration::from_millis(80);
        renderer.first_layout_wait = Duration::ZERO;
        let timings = renderer.sync_layout(&snap, &fetcher).unwrap();
        let state = partial.state.lock().unwrap();
        assert!(state.trigger && state.delivered, "the late-resource control must actually deliver A during layout");
        assert!(timings.layout_passes > 0, "the timeout must follow a fallback pass");
        let bounds = renderer.element_box(1, key).unwrap();
        assert_eq!(
            (bounds.width, bounds.height),
            (60.0, 20.0),
            "newly handled image bytes need their final layout even with prior passes"
        );
    }

    #[test]
    fn style_only_color_delta_updates_style_without_full_resolve() {
        let source = "<!doctype html><style>body{margin:0}</style><div id=box style='width:50px;height:20px;color:blue'>text</div>";
        let (snap, key) = fixture(source);
        let (red, red_key) = fixture(&source.replace("color:blue", "color:red"));
        assert_eq!(key, red_key);
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let old_color = renderer.element_style(1, key).unwrap().clone_color();
        let before = renderer.element_box(1, key).unwrap();
        let generation = renderer.mirrors[&1].doc.root_node().tree().geometry_generation();
        let kind = red.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        renderer.sync_delta(1, &[DeltaOp::Node { key, kind }], (200, 100, 1.0, false, false), true).unwrap();
        let advances = renderer.mirrors[&1].doc.root_node().tree().geometry_generation() - generation;
        let color = renderer.element_style(1, key).unwrap().clone_color();
        let mut whole = Renderer::new();
        whole.sync_layout(&red, &fetcher).unwrap();
        assert_ne!(color, old_color);
        assert_eq!(color, whole.element_style(1, key).unwrap().clone_color());
        assert_eq!(renderer.element_box(1, key).unwrap(), before);
        eprintln!("style-only color delta full resolve generation advances={advances}");
        assert_eq!(advances, 0, "a color-only style read must not perform a full layout");
    }

    /// A text field switching between the plain text states (Danex's search box toggles
    /// text/search) updates in place: the delta applies instead of rebuilding the document, and
    /// the result matches a fresh build. A switch to another kind of control still does not fit.
    #[test]
    fn input_type_switch_within_text_fields_applies_as_a_delta() {
        let source = "<!doctype html><style>input{width:80px} input[type=search]{width:140px}</style><input id=box type=text value=abc>";
        let (snap, key) = fixture(source);
        let (search, _) = fixture(&source.replace("type=text", "type=search"));
        let (checkbox, _) = fixture(&source.replace("type=text", "type=checkbox"));
        let kind_of = |s: &Snapshot| s.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let id = renderer.mirrors[&1].node(key).unwrap();
        renderer
            .sync_delta(1, &[DeltaOp::Node { key, kind: kind_of(&search) }], (200, 100, 1.0, false, false), false)
            .expect("text -> search applies as a delta");
        assert_eq!(renderer.mirrors[&1].node(key), Some(id), "the input is updated, not replaced");
        let mut whole = Renderer::new();
        whole.sync_layout(&search, &fetcher).unwrap();
        assert_eq!(renderer.element_box(1, key).unwrap(), whole.element_box(1, key).unwrap());
        assert!(
            renderer.sync_delta(1, &[DeltaOp::Node { key, kind: kind_of(&checkbox) }], (200, 100, 1.0, false, false), false).is_err(),
            "a checkbox is another control: the document is built again"
        );
    }

    /// Danex lab canvas: the containing block of an absolutely positioned chain turned
    /// `display: none` in the sync that removed the innermost box. Laid out hidden, the block kept
    /// its hoisted list, rounding walked it to the removed (dropped) box: `invalid SlotMap key`.
    #[test]
    fn hidden_containing_block_drops_its_hoisted_boxes() {
        let source = "<!doctype html><div id=box style='position:relative;width:200px;height:200px'><div style='position:absolute;top:0;left:0;width:100px;height:100px'><div style='position:absolute;top:5px;left:5px;width:10px;height:10px'></div></div></div>";
        let (snap, key) = fixture(source);
        let tree = &snap.live.as_ref().unwrap().tree;
        let index = tree.nodes.iter().position(|n| n.key == key).unwrap() as u32;
        let inner = tree.nodes.iter().find(|n| n.parent == index && matches!(n.kind, TreeKind::Element { .. })).unwrap().key;
        let (hidden, _) = fixture(&source.replace("position:relative;", "position:relative;display:none;"));
        let kind = hidden.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let cb = renderer.mirrors[&1].node(key).unwrap();
        assert_eq!(renderer.mirrors[&1].doc.get_node(cb).unwrap().hoisted_children.borrow().len(), 1);
        let ops = [DeltaOp::Children { parent: Some(inner), kids: Vec::new(), nodes: Vec::new() }, DeltaOp::Node { key, kind }];
        renderer.sync_delta(1, &ops, (200, 100, 1.0, false, false), false).unwrap();
        let doc = &renderer.mirrors[&1].doc;
        let hoisted = doc.get_node(cb).unwrap().hoisted_children.borrow().clone();
        assert!(hoisted.is_empty(), "a display: none block keeps hoisted boxes {hoisted:?}");
    }

    #[test]
    fn style_only_width_delta_keeps_dirty_geometry_for_the_next_full_sync() {
        let source = "<!doctype html><div id=box style='width:50px;height:20px'></div>";
        let (snap, key) = fixture(source);
        let (wide, _) = fixture(&source.replace("width:50px", "width:130px"));
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let kind = wide.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        renderer.sync_delta(1, &[DeltaOp::Node { key, kind }], (200, 100, 1.0, false, false), true).unwrap();
        let root = renderer.mirrors[&1].doc.root_element();
        assert!(
            root.has_damaged_descendants() || root.damage().is_some_and(|d| !d.is_empty()),
            "style-only sync must retain the width's layout damage"
        );
        renderer.sync_delta(1, &[], (200, 100, 1.0, false, false), false).unwrap();
        assert_eq!(renderer.element_box(1, key).unwrap().width, 130.0);
    }

    #[test]
    fn style_only_delta_still_resolves_used_container_query_geometry() {
        let source="<!doctype html><style>#box{container-type:inline-size;height:20px}#inner{width:10px;height:10px}@container(width>=150px){#inner{width:60px}}</style><div id=box style='width:200px'><div id=inner></div></div>";
        let (snap, key) = fixture(source);
        let (narrow, _) = fixture(&source.replace("width:200px", "width:100px"));
        let inner = snap
            .live
            .as_ref()
            .unwrap()
            .tree
            .nodes
            .iter()
            .find_map(|n| match &n.kind {
                TreeKind::Element { attrs, .. }
                    if attrs.iter().any(|(name, value)| &*name.local == "id" && value == "inner") =>
                {
                    Some(n.key)
                }
                _ => None,
            })
            .unwrap();
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        assert_eq!(renderer.element_box(1, inner).unwrap().width, 60.0);
        let kind = narrow.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        renderer.sync_delta(1, &[DeltaOp::Node { key, kind }], (200, 100, 1.0, false, false), true).unwrap();
        assert_eq!(renderer.element_box(1, key).unwrap().width, 100.0);
        assert_eq!(
            renderer.element_box(1, inner).unwrap().width,
            10.0,
            "query-dependent styles must use current container geometry"
        );
    }
    #[derive(Default)]
    struct RecordedResources(Mutex<Vec<String>>);
    impl Fetcher for RecordedResources {
        fn fetch(&self, url: String, done: Delivery) {
            self.0.lock().unwrap().push(url);
            done(Err("offline asset guard".into()));
        }
        // (A mask image is fetched in CORS mode.)
        fn fetch_cors(&self, url: String, done: Delivery) {
            self.fetch(url, done)
        }
    }

    #[test]
    fn style_only_delta_discovers_background_and_mask_resources_without_layout() {
        let source = "<!doctype html><div id=box style='width:50px;height:20px'></div>";
        let (snap, key) = fixture(source);
        let (images, _) = fixture(
            &source.replace("height:20px", "height:20px;background-image:url(bg.svg);mask-image:url(mask.svg)"),
        );
        let recorded = Arc::new(RecordedResources::default());
        let fetcher: Arc<dyn Fetcher> = recorded.clone();
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let before = renderer.element_box(1, key).unwrap();
        let generation = renderer.mirrors[&1].doc.root_node().tree().geometry_generation();
        let kind = images.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        renderer.sync_delta(1, &[DeltaOp::Node { key, kind }], (200, 100, 1.0, false, false), true).unwrap();
        let calls = recorded.0.lock().unwrap();
        assert!(calls.iter().any(|url| url.ends_with("bg.svg")), "style-only background resource must be discovered");
        assert!(calls.iter().any(|url| url.ends_with("mask.svg")), "style-only mask resource must be discovered");
        assert_eq!(renderer.mirrors[&1].doc.root_node().tree().geometry_generation() - generation, 0);
        assert_eq!(renderer.element_box(1, key).unwrap(), before);
    }
    #[test]
    fn settled_full_delta_resolves_once_with_current_geometry_and_paint() {
        let source="<!doctype html><style>body{margin:0}</style><div id=box style='width:50px;height:20px;background:blue'></div>";
        let (snap, key) = fixture(source);
        let (wide, _) = fixture(&source.replace("width:50px", "width:130px"));
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let before = renderer.element_box(1, key).unwrap();
        let generation = renderer.mirrors[&1].doc.root_node().tree().geometry_generation();
        let kind = wide.live.as_ref().unwrap().tree.nodes.iter().find(|n| n.key == key).unwrap().kind.clone();
        renderer.sync_delta(1, &[DeltaOp::Node { key, kind }], (200, 100, 1.0, false, false), false).unwrap();
        let advances = renderer.mirrors[&1].doc.root_node().tree().geometry_generation() - generation;
        let after = renderer.element_box(1, key).unwrap();
        let mut whole = Renderer::new();
        whole.sync_layout(&wide, &fetcher).unwrap();
        assert_ne!(before, after, "real width mutation must be applied");
        assert_eq!(after, whole.element_box(1, key).unwrap());
        assert_eq!((after.width, after.height), (130.0, 20.0));
        assert_eq!(
            renderer.paint(&wide, Area::Viewport, &fetcher).unwrap().hash,
            whole.paint(&wide, Area::Viewport, &fetcher).unwrap().hash
        );
        eprintln!("clean full delta resolve generation advances={advances}");
        assert_eq!(advances, 1, "normal successful settling already resolved this mutation");
    }

    #[test]
    fn inline_svg_stays_pending_on_geometry_sync_and_materializes_on_paint() {
        let source = "<!doctype html><style>body{margin:0}</style><svg id=box width='120' height='60' viewBox='0 0 120 60'><rect id=r width='120' height='60' fill='red'/></svg>";
        let (snap, svg_key) = fixture(source);
        let (blue_snap, _) = fixture(&source.replace("fill='red'", "fill='blue'"));
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let bounds = renderer.element_box(1, svg_key).unwrap();
        assert_eq!((bounds.width, bounds.height), (120.0, 60.0));
        {
            let doc = &renderer.mirrors[&1].doc;
            let svg_id = renderer.mirrors[&1].node(svg_key).unwrap();
            let img = doc.get_node(svg_id).unwrap().element_data().unwrap().image_data();
            assert!(
                matches!(img, Some(blitz_dom::node::ImageData::InlineSvgPending(_))),
                "geometry-only sync should defer inline SVG usvg parsing"
            );
        }
        let red_hash = renderer.paint(&snap, Area::Viewport, &fetcher).unwrap().hash;
        {
            let doc = &renderer.mirrors[&1].doc;
            let svg_id = renderer.mirrors[&1].node(svg_key).unwrap();
            let img = doc.get_node(svg_id).unwrap().element_data().unwrap().image_data();
            assert!(
                matches!(img, Some(blitz_dom::node::ImageData::Svg(_))),
                "paint must materialize inline SVG"
            );
        }
        let gen_before = renderer.mirrors[&1].doc.root_node().tree().geometry_generation();
        let blue_nodes = &blue_snap.live.as_ref().unwrap().tree.nodes;
        let rect_node = blue_nodes
            .iter()
            .find(|n| matches!(&n.kind, TreeKind::Element { attrs, .. } if attrs.iter().any(|(k, v)| &*k.local == "id" && v == "r")))
            .unwrap();
        renderer
            .sync_delta(
                1,
                &[DeltaOp::Node { key: rect_node.key, kind: rect_node.kind.clone() }],
                (200, 100, 1.0, false, false),
                false,
            )
            .unwrap();
        assert_eq!(
            renderer.mirrors[&1].doc.root_node().tree().geometry_generation(),
            gen_before,
            "paint-only SVG descendant edit must not invalidate layout geometry"
        );
        let blue_hash = renderer.paint(&blue_snap, Area::Viewport, &fetcher).unwrap().hash;
        assert_ne!(red_hash, blue_hash, "materialized inline SVG repaint must reflect updated fill");
    }

    /// The blitz node of the element with `id` in `page`'s mirrored document.
    fn blitz_by_id(renderer: &Renderer, page: u64, id: &str) -> blitz_dom::NodeId {
        let doc = &renderer.mirrors[&page].doc;
        let attr = blitz_dom::local_name!("id");
        doc.root_node()
            .tree()
            .iter()
            .find(|(_, node)| node.element_data().is_some_and(|el| el.attr(attr.clone()) == Some(id)))
            .map(|(node_id, _)| node_id)
            .unwrap()
    }

    fn set_style(renderer: &mut Renderer, page: u64, node: blitz_dom::NodeId, style: &str) {
        let doc = &mut renderer.mirrors.get_mut(&page).unwrap().doc;
        let name = blitz_dom::QualName::new(None, blitz_dom::ns!(), blitz_dom::local_name!("style"));
        doc.mutate().set_attribute(node, name, style);
    }

    fn resolve(renderer: &mut Renderer, page: u64) {
        renderer.mirrors.get_mut(&page).unwrap().doc.resolve(0.0);
    }

    const STACKED: &str =
        "<!doctype html><style>body{margin:0}div{position:absolute;left:0;top:0;width:50px;height:50px}</style>\
        <div id=box style=z-index:1></div><div id=other style=z-index:2></div><p id=far style=margin-top:80px>x</p>";

    #[test]
    fn resolve_leaves_the_paint_tree_to_the_first_hit_test() {
        let (snap, _) = fixture(STACKED);
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let other = blitz_by_id(&renderer, 1, "other");
        // `sync_layout` resolves but neither paints nor hit-tests.
        let doc = &mut renderer.mirrors.get_mut(&1).unwrap().doc;
        assert!(doc.get_node(other).unwrap().stacking_context.is_none(), "resolve built the paint tree");
        doc.ensure_paint_tree();
        assert!(doc.get_node(other).unwrap().stacking_context.is_some());
        assert!(doc.paint_tree_matches_fresh_build());
        // Further resolves leave the built tree as it was until the next build.
        set_style(&mut renderer, 1, other, "z-index:2;opacity:0.5");
        resolve(&mut renderer, 1);
        let doc = &mut renderer.mirrors.get_mut(&1).unwrap().doc;
        assert!(doc.get_node(other).unwrap().flags.contains(blitz_dom::node::NodeFlags::PAINT_TREE_DIRTY));
        doc.ensure_paint_tree();
        assert!(!doc.get_node(other).unwrap().flags.contains(blitz_dom::node::NodeFlags::PAINT_TREE_DIRTY));
        assert!(doc.paint_tree_matches_fresh_build());
    }

    /// A fixed box without a `z-index` inside an `opacity` (or `isolation`) wrapper paints with
    /// the wrapper (its stacking context), not with its containing block (the viewport): Blitz's
    /// hit test finds it where it is painted, under a window scroll too (Blitz hit-tests document
    /// coordinates: the box's viewport position plus the scroll). Without its paint offset it was
    /// hit as if its viewport position were the wrapper's.
    #[test]
    fn a_fixed_box_moved_into_a_stacking_context_is_hit_where_it_is_painted() {
        for wrapper in ["opacity:.5", "isolation:isolate"] {
            let (mut snap, key) = fixture(&format!(
                "<!doctype html><style>body{{margin:0}}</style><div style='height:30px'></div>\
                 <div style='{wrapper};margin-left:40px;height:20px'>\
                 <div id=box style='position:fixed;left:120px;top:50px;width:30px;height:30px;background:blue'></div></div>\
                 <div style='height:1000px'></div>"
            ));
            for scroll in [0.0, 25.0] {
                snap.scroll_y = scroll;
                let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
                let mut renderer = Renderer::new();
                renderer.paint(&snap, Area::Viewport, &fetcher).unwrap();
                let what = format!("{wrapper}, scrolled {scroll}");
                let hit = |renderer: &mut Renderer, x: f64, y: f64| {
                    renderer.elements_from_point(1, x, y + scroll).first().copied()
                };
                assert_eq!(hit(&mut renderer, 135.0, 65.0), Some(key), "{what}: where it is painted");
                assert_eq!(hit(&mut renderer, 121.0, 51.0), Some(key), "{what}: its top left corner");
                assert_ne!(hit(&mut renderer, 175.0, 90.0), Some(key), "{what}: moved by the wrapper");
                assert_ne!(hit(&mut renderer, 135.0, 40.0), Some(key), "{what}: moved by the scroll");
            }
        }
    }

    #[test]
    fn element_from_point_sees_every_resolve_since_the_last_paint() {
        let (snap, key) = fixture(STACKED);
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.paint(&snap, Area::Viewport, &fetcher).unwrap();
        let (bx, other, far) =
            (blitz_by_id(&renderer, 1, "box"), blitz_by_id(&renderer, 1, "other"), blitz_by_id(&renderer, 1, "far"));
        let other_key = renderer.mirrors[&1].key_of(other).unwrap();
        assert_eq!(renderer.elements_from_point(1, 10.0, 10.0).first(), Some(&other_key));

        // Raise #box, then make an unrelated change in a second resolve: the
        // hit test (no paint in between) must still see the first one.
        set_style(&mut renderer, 1, bx, "z-index:3");
        resolve(&mut renderer, 1);
        set_style(&mut renderer, 1, far, "margin-top:81px");
        resolve(&mut renderer, 1);
        assert_eq!(renderer.elements_from_point(1, 10.0, 10.0).first(), Some(&key));
        assert!(renderer.mirrors.get_mut(&1).unwrap().doc.paint_tree_matches_fresh_build());

        // Lower it again across two resolves, then drop #other: #box is on top.
        set_style(&mut renderer, 1, bx, "z-index:1");
        resolve(&mut renderer, 1);
        resolve(&mut renderer, 1);
        assert_eq!(renderer.elements_from_point(1, 10.0, 10.0).first(), Some(&other_key));
        renderer.mirrors.get_mut(&1).unwrap().doc.mutate().remove_node(other);
        resolve(&mut renderer, 1);
        set_style(&mut renderer, 1, far, "margin-top:82px");
        resolve(&mut renderer, 1);
        assert_eq!(renderer.elements_from_point(1, 10.0, 10.0).first(), Some(&key));
        assert!(renderer.mirrors.get_mut(&1).unwrap().doc.paint_tree_matches_fresh_build());
    }

    /// A positioned inline box that is not atomic is listed in the paint tree as a positioned entry,
    /// in tree order with the positioned boxes around it (blitz-dom `positioned_inline_spans`), and
    /// the tree rebuilt after it stops and starts being positioned equals a fresh build.
    #[test]
    fn positioned_inline_spans_are_paint_tree_entries_in_tree_order() {
        let (snap, _) = fixture(
            "<!doctype html><style>body{margin:0}</style><div id=root style='position:relative'>\
             <span id=before style='position:absolute'>a</span>\
             text <span id=box style='position:relative'>b</span> more\
             <span id=after style='position:absolute'>c</span></div>",
        );
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let ids: Vec<_> = ["root", "before", "box", "after"].iter().map(|id| blitz_by_id(&renderer, 1, id)).collect();
        let order = |renderer: &mut Renderer| {
            let doc = &mut renderer.mirrors.get_mut(&1).unwrap().doc;
            doc.ensure_paint_tree();
            assert!(doc.paint_tree_matches_fresh_build());
            let children = doc.get_node(ids[0]).unwrap().paint_children.borrow().clone().unwrap_or_default();
            ids[1..].iter().filter_map(|id| children.iter().position(|child| child == id)).collect::<Vec<_>>()
        };
        let listed = order(&mut renderer);
        assert_eq!(listed.len(), 3, "the span is listed with the positioned boxes");
        assert!(listed[0] < listed[1] && listed[1] < listed[2], "in tree order: {listed:?}");
        set_style(&mut renderer, 1, ids[2], "");
        resolve(&mut renderer, 1);
        assert_eq!(order(&mut renderer).len(), 2, "a static span is not listed");
        set_style(&mut renderer, 1, ids[2], "position:sticky");
        resolve(&mut renderer, 1);
        assert_eq!(order(&mut renderer).len(), 3, "a sticky span is listed again");
    }

    /// Floats are lifted out of the blocks that paint in their painter's phases (blitz-dom
    /// `Node::paints_in_ancestor_phases`): the paint tree rebuilt after changes to those blocks
    /// (one becomes a layer root, a flex container, the float stops floating) equals a fresh build.
    #[test]
    fn floats_lifted_to_their_painter_match_a_fresh_build_after_changes() {
        let (snap, _) = fixture(
            "<!doctype html><style>body{margin:0}</style><div id=outer><div id=mid>0\
             <span id=box style='float:left;width:20px;height:20px'></span></div>\
             <span><div style='height:30px'></div></span></div>",
        );
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        renderer.sync_layout(&snap, &fetcher).unwrap();
        let (outer, mid, float) =
            (blitz_by_id(&renderer, 1, "outer"), blitz_by_id(&renderer, 1, "mid"), blitz_by_id(&renderer, 1, "box"));
        let check = |renderer: &mut Renderer, what: &str| {
            let doc = &mut renderer.mirrors.get_mut(&1).unwrap().doc;
            doc.ensure_paint_tree();
            assert!(doc.paint_tree_matches_fresh_build(), "{what}");
        };
        check(&mut renderer, "first build");
        let lifted = |renderer: &Renderer| {
            renderer.mirrors[&1].doc.get_node(mid).unwrap().paint_children.borrow().as_ref().is_none_or(|c| !c.contains(&float))
        };
        assert!(lifted(&renderer), "the float is lifted out of the block");
        for (node, style, what) in [
            (mid, "position:relative", "the block becomes a layer root"),
            (mid, "", "and back"),
            (outer, "display:flex", "its parent becomes a flex container"),
            (outer, "", "and back"),
            (float, "width:20px;height:20px", "the float stops floating"),
            (float, "float:left;width:20px;height:20px", "and floats again"),
        ] {
            set_style(&mut renderer, 1, node, style);
            resolve(&mut renderer, 1);
            check(&mut renderer, what);
        }
        assert!(lifted(&renderer), "the float is lifted again");
    }
}

#[cfg(test)]
mod deferred_html_scroll_tests {
    use super::*;

    struct NoFetch;
    impl Fetcher for NoFetch {
        fn fetch(&self, _url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
            done(Err("unexpected resource".into()));
        }
    }
    fn pixels(html: &str) -> RgbaImage {
        let snapshot = Snapshot {
            html: format!("<!doctype html><style>body{{margin:0;background:white}}</style>{html}"),
            base_url: "http://test/".into(),
            width: 80,
            height: 80,
            device_scale_factor: 1.0,
            ..Default::default()
        };
        Renderer::new()
            .render(&snapshot, Area::FullPage, Backend::Cpu, &(Arc::new(NoFetch) as Arc<dyn Fetcher>))
            .unwrap()
            .0
    }
    fn at(image: &RgbaImage, x: usize, y: usize) -> &[u8] {
        let start = (y * image.width as usize + x) * 4;
        &image.data[start..start + 4]
    }
    #[test]
    fn full_page_is_the_document_height_at_any_device_scale_factor() {
        // A document 200 CSS px tall in an 80x80 viewport: 80x200 device px at
        // 1, 240x600 at 3 (the scrollable overflow is in device px).
        for (dpr, w, h) in [(1.0, 80, 200), (3.0, 240, 600)] {
            let snapshot = Snapshot {
                html: "<!doctype html><style>body{margin:0;background:white}</style><div style=\"height:200px;background:red\"></div>".into(),
                base_url: "http://test/".into(),
                width: 80,
                height: 80,
                device_scale_factor: dpr,
                ..Default::default()
            };
            let (image, ..) = Renderer::new()
                .render(&snapshot, Area::FullPage, Backend::Cpu, &(Arc::new(NoFetch) as Arc<dyn Fetcher>))
                .unwrap();
            assert_eq!((image.width, image.height), (w, h), "device scale factor {dpr}");
            assert_eq!(at(&image, 10, h as usize - 2), &[255, 0, 0, 255]);
        }
    }
    #[test]
    fn deferred_html_nested_scroll_preserves_both_axes_and_clipping() {
        let image = pixels(
            r#"<div data-pyro-scroll-left="40" data-pyro-scroll-top="40" style="width:40px;height:40px;overflow:hidden"><div style="position:relative;width:80px;height:80px;background:red"><div data-pyro-scroll-top="40" style="position:absolute;left:40px;top:40px;width:40px;height:40px;overflow:hidden"><div style="height:40px;background:blue"></div><div style="height:40px;background:green"></div></div></div></div>"#,
        );
        assert_eq!(at(&image, 20, 20), &[0, 128, 0, 255]);
        assert_eq!(at(&image, 60, 20), &[255, 255, 255, 255]);
        assert_eq!(at(&image, 20, 60), &[255, 255, 255, 255]);
    }
    #[test]
    fn deferred_html_zero_or_invalid_offsets_do_not_move_content() {
        let plain = pixels(
            r#"<div style="width:40px;height:40px;overflow:hidden"><div style="height:80px;background:red"></div></div>"#,
        );
        let invalid = pixels(
            r#"<div data-pyro-scroll-left="NaN" data-pyro-scroll-top="Infinity" style="width:40px;height:40px;overflow:hidden"><div style="height:80px;background:red"></div></div>"#,
        );
        assert_eq!(plain, invalid);
        assert_eq!(at(&plain, 20, 20), &[255, 0, 0, 255]);
    }
    #[test]
    fn deferred_html_time_input_values_are_visible() {
        let morning = pixels(r#"<input type="time" value="08:00" style="width:70px;height:24px;font:12px Arial">"#);
        let afternoon = pixels(r#"<input type="time" value="14:00" style="width:70px;height:24px;font:12px Arial">"#);
        let empty = pixels(r#"<input type="time" value="" style="width:70px;height:24px;font:12px Arial">"#);
        assert_ne!(morning, empty, "a time value must not paint as an empty field");
        assert_ne!(morning, afternoon, "changing the saved time must change the rendered pixels");
    }
}

/// Parses SVG images with a `<foreignObject>` into documents of their own (blitz-dom
/// `svg_image_documents`); nothing else: frames and `innerHTML` stay pyro-dom's.
fn clear_vtt_overlays(doc: &mut blitz_dom::BaseDocument, depth: usize) {
    if depth >= 64 {
        return;
    }
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        if let Some(node) = doc.get_node_mut(id) {
            stack.extend(node.children.iter().copied());
            if let Some(el) = node.element_data_mut() {
                if el.vtt_overlay().is_some() {
                    el.set_vtt_overlay(None);
                }
            }
        }
    }
    for owner in doc.sub_document_node_ids() {
        if let Some(mut sub) = doc.subdoc_mut(owner).map(|d| d.inner_mut()) {
            clear_vtt_overlays(&mut sub, depth + 1);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn attach_vtt_overlays_for_doc<'a>(
    doc: &mut blitz_dom::BaseDocument,
    sheet_css: impl Iterator<Item = &'a str>,
    cue_nodes: &[(blitz_dom::NodeId, &str)],
    dpr: f32,
    snap: &Snapshot,
    font_ctx: &parley::FontContext,
    fetcher: &Arc<dyn Fetcher>,
    resources: &mut net::ResourceCache,
    fetch_timeout: Duration,
) {
    if cue_nodes.is_empty() {
        return;
    }
    let mut doc_css: Vec<String> = sheet_css.filter(|s| !s.is_empty()).map(str::to_owned).collect();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else { continue };
        for &child in node.children.iter().rev() {
            stack.push(child);
        }
        if let Some(el) = node.element_data() {
            if &*el.name.local == "style" {
                let text = node.text_content();
                if !text.is_empty() {
                    doc_css.push(text);
                }
            }
        }
    }
    let mut targets = Vec::with_capacity(cue_nodes.len());
    for &(node_id, json) in cue_nodes {
        let (w, h, container_css, media_props) = doc
            .get_node(node_id)
            .map(|n| {
                let s = n.final_layout().content_box_size();
                let mut c_css = String::new();
                let mut m_props: Vec<(&'static str, String)> = Vec::new();
                if let Some(st) = n.primary_styles() {
                    use style::properties::LonghandId;
                    use style::values::specified::box_::ContainerType;
                    let ct = st.get_box().container_type;
                    if ct.contains(ContainerType::SIZE) {
                        c_css.push_str("container-type:size;");
                    } else if ct.contains(ContainerType::INLINE_SIZE) {
                        c_css.push_str("container-type:inline-size;");
                    }
                    let names = &st.get_box().container_name.0;
                    if !names.is_empty() {
                        c_css.push_str("container-name:");
                        for (i, name) in names.iter().enumerate() {
                            if i > 0 {
                                c_css.push(' ');
                            }
                            c_css.push_str(name.0.as_ref());
                        }
                        c_css.push(';');
                    }
                    const MEDIA_LONGHANDS: &[(&str, LonghandId, bool)] = &[
                        ("color", LonghandId::Color, false),
                        ("font-family", LonghandId::FontFamily, false),
                        ("font-size", LonghandId::FontSize, false),
                        ("font-style", LonghandId::FontStyle, true),
                        ("font-variant-caps", LonghandId::FontVariantCaps, true),
                        ("font-weight", LonghandId::FontWeight, true),
                        ("line-height", LonghandId::LineHeight, true),
                        ("text-shadow", LonghandId::TextShadow, true),
                        ("visibility", LonghandId::Visibility, true),
                        ("white-space-collapse", LonghandId::WhiteSpaceCollapse, false),
                        ("text-wrap-mode", LonghandId::TextWrapMode, false),
                        ("background-color", LonghandId::BackgroundColor, false),
                        ("background-image", LonghandId::BackgroundImage, false),
                        ("background-repeat", LonghandId::BackgroundRepeat, false),
                        ("background-position-x", LonghandId::BackgroundPositionX, false),
                        ("background-position-y", LonghandId::BackgroundPositionY, false),
                        ("background-size", LonghandId::BackgroundSize, false),
                        ("background-clip", LonghandId::BackgroundClip, false),
                        ("background-origin", LonghandId::BackgroundOrigin, false),
                        ("background-attachment", LonghandId::BackgroundAttachment, false),
                        ("outline-width", LonghandId::OutlineWidth, false),
                        ("outline-style", LonghandId::OutlineStyle, false),
                        ("outline-color", LonghandId::OutlineColor, false),
                        ("outline-offset", LonghandId::OutlineOffset, false),
                        ("text-decoration-line", LonghandId::TextDecorationLine, false),
                        ("text-decoration-color", LonghandId::TextDecorationColor, false),
                        ("text-decoration-style", LonghandId::TextDecorationStyle, false),
                        ("text-decoration-thickness", LonghandId::TextDecorationThickness, false),
                    ];
                    for &(name, id, inherit_on_body) in MEDIA_LONGHANDS {
                        let mut val = String::new();
                        if st.computed_or_resolved_value(id, None, &mut val).is_ok() && !val.is_empty() {
                            if inherit_on_body {
                                c_css.push_str(name);
                                c_css.push(':');
                                c_css.push_str(&val);
                                c_css.push(';');
                            }
                            m_props.push((name, val));
                        }
                    }
                }
                (s.width.round().max(0.0) as u32, s.height.round().max(0.0) as u32, c_css, m_props)
            })
            .unwrap_or_else(|| (300, 150, String::new(), Vec::new()));
        targets.push((node_id, json, w, h, container_css, media_props));
    }
    let overlays: Vec<_> = {
        let device = doc.stylist_device();
        targets
            .into_iter()
            .map(|(node_id, json, w, h, container_css, media_props)| {
                let overlay = vtt::build_overlay(
                    json,
                    w,
                    h,
                    dpr,
                    snap,
                    &doc_css,
                    &container_css,
                    &media_props,
                    Some(device),
                    font_ctx.clone(),
                    fetcher,
                    resources,
                    fetch_timeout,
                );
                (node_id, overlay)
            })
            .collect()
    };
    for (node_id, overlay) in overlays {
        if let Some(el) = doc.get_node_mut(node_id).and_then(|n| n.element_data_mut()) {
            el.set_vtt_overlay(overlay);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn attach_frame_vtt_overlays(
    doc: &mut blitz_dom::BaseDocument,
    frames: &FrameTable,
    dpr: f32,
    snap: &Snapshot,
    font_ctx: &parley::FontContext,
    fetcher: &Arc<dyn Fetcher>,
    resources: &mut net::ResourceCache,
    fetch_timeout: Duration,
    depth: usize,
) {
    if depth >= 64 {
        return;
    }
    for owner in doc.sub_document_node_ids() {
        let Some(marker) = doc.get_node(owner).and_then(|n| n.reserved_attr(blitz_dom::FRAME_ATTRIBUTE)) else {
            continue;
        };
        let Some(entry) = frames.lookup(marker).cloned() else {
            continue;
        };
        let Some(mut sub_doc) = doc.subdoc_mut(owner).map(|d| d.inner_mut()) else {
            continue;
        };
        if let Some((_, cues)) = snap.frame_video_cues.iter().find(|(client, _)| client == &entry.client) {
            if !cues.is_empty() {
                let keys: rustc_hash::FxHashMap<u64, blitz_dom::NodeId> = sub_doc
                    .engine_nodes("data-pyro-key")
                    .into_iter()
                    .filter_map(|id| Some((sub_doc.engine_attr(id, "data-pyro-key")?.parse::<u64>().ok()?, id)))
                    .collect();
                let cue_nodes: Vec<(blitz_dom::NodeId, &str)> = cues
                    .iter()
                    .filter_map(|(k, json)| Some((*keys.get(k)?, json.as_str())))
                    .collect();
                attach_vtt_overlays_for_doc(
                    &mut sub_doc,
                    entry.sheets.values().map(String::as_str),
                    &cue_nodes,
                    dpr,
                    snap,
                    font_ctx,
                    fetcher,
                    resources,
                    fetch_timeout,
                );
            }
        }
        attach_frame_vtt_overlays(
            &mut sub_doc,
            &entry.frames,
            dpr,
            snap,
            font_ctx,
            fetcher,
            resources,
            fetch_timeout,
            depth + 1,
        );
    }
}

struct SvgImageParser;

impl blitz_dom::HtmlParserProvider for SvgImageParser {
    fn parse_inner_html<'m, 'doc>(
        &self,
        _mutr: &'m mut blitz_dom::DocumentMutator<'doc>,
        _element_id: blitz_dom::NodeId,
        _html: &str,
    ) {
    }

    fn parse_svg_document(&self, svg: &str, config: DocumentConfig) -> Option<Box<dyn blitz_dom::Document>> {
        blitz_html::HtmlProvider.parse_svg_document(svg, config)
    }

    /// A frame's document (the render snapshot's `srcdoc`), with the page's own UA additions.
    fn parse_document(&self, html: &str, mut config: DocumentConfig) -> Box<dyn blitz_dom::Document> {
        config.ua_stylesheets.push(NO_TRANSITIONS.clone());
        config.ua_stylesheets.push(FILE_INPUT.clone());
        let is_xml_svg = is_xml_svg_snapshot(html);
        config.ua_stylesheets.retain(|sheet| sheet != &*ISO_8859_8_BIDI);
        if is_xml_svg {
            config.xml_document = true;
            config.ua_stylesheets.retain(|sheet| sheet != &*HTML_ONLY);
        } else if !config.xml_document && !config.ua_stylesheets.contains(&HTML_ONLY) {
            // A frame is rebuilt from its HTML serialization (`xml_document` is false here) and
            // inherits its parent's sheets: an HTML parent's already hold HTML_ONLY.
            config.ua_stylesheets.push(HTML_ONLY.clone());
        }
        config.html_parser_provider = Some(Arc::new(SvgImageParser));
        let mut doc = if config.xml_document {
            blitz_html::HtmlDocument::from_xml(html, config)
        } else {
            blitz_html::HtmlDocument::from_html(html, config)
        };
        // The frame's scrolled elements and moved sticky boxes, as the page has them.
        // The frame's scrolled elements and moved sticky boxes, as the page has them (by their
        // engine attributes, with the frame document's nonce).
        apply_engine_offsets(&mut doc);
        Box::new(doc)
    }
}

/// Whether `html` is the render-snapshot serialization of an XML `<svg>` document (no `<html>`
/// or `<body>`, at most leading XML processing-instruction `<link>`/`<style>` elements before `<svg>`).
fn is_xml_svg_snapshot(html: &str) -> bool {
    let mut rest = html.trim_start();
    loop {
        if rest.starts_with("<link") && rest.as_bytes().get(5).is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/') {
            let Some(end) = rest.find('>') else { return false };
            rest = rest[end + 1..].trim_start();
            if let Some(after) = rest.strip_prefix("</link>") {
                rest = after.trim_start();
            }
        } else if rest.starts_with("<style") && rest.as_bytes().get(6).is_some_and(|b| b.is_ascii_whitespace() || *b == b'>') {
            let Some(end) = rest.find("</style>") else { return false };
            rest = rest[end + 8..].trim_start();
        } else {
            break;
        }
    }
    rest.starts_with("<svg")
        && rest.as_bytes().get(4).is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
}

/// Natural CSS-pixel `(width, height)` of an image item in a `::marker` `content` list.
fn marker_content_image_size(
    doc: &blitz_dom::BaseDocument,
    marker: &blitz_dom::node::Marker,
    img: &style::values::computed::Image,
) -> Option<(f32, f32)> {
    use blitz_dom::node::{ImageData, Marker, Status};
    use style::url::ComputedUrl;
    use style::values::computed::Image;
    let url = match img {
        Image::Url(ComputedUrl::Valid(url, _)) => url.as_str(),
        _ => {
            return match *marker {
                Marker::Image { width, height } => Some((width, height)),
                _ => None,
            };
        }
    };
    let image_size = |data: &ImageData| match data {
        ImageData::Raster(r) => {
            let (dx, dy) = r.shown_density(false);
            Some((r.width as f32 / dx, r.height as f32 / dy))
        }
        ImageData::Svg(s) => Some((s.tree.size().width(), s.tree.size().height())),
        ImageData::InlineSvgPending(_) | ImageData::None => None,
    };
    let mut stack = vec![doc.root_node().id];
    while let Some(nid) = stack.pop() {
        let Some(node) = doc.get_node(nid) else { continue };
        stack.extend(node.children.iter().copied());
        stack.extend(node.before());
        stack.extend(node.after());
        let Some(el) = node.element_data() else { continue };
        for res in el
            .list_style_images()
            .iter()
            .chain(el.background_images().iter())
            .flatten()
        {
            if matches!(res.status, Status::Ok) && res.url.as_str() == url {
                if let Some(size) = image_size(&res.image) {
                    return Some(size);
                }
            }
        }
        if el.content_image().as_ref().is_some_and(|(cu, _)| cu == url) {
            if let Some(size) = el.image_data().and_then(image_size) {
                return Some(size);
            }
        }
    }
    match *marker {
        Marker::Image { width, height } => Some((width, height)),
        _ => None,
    }
}

/// CSS-pixel advance width of `text` in a `::marker` whose `content` mixes strings and images.
fn measure_marker_text_width(
    layout: &parley::Layout<blitz_dom::node::TextBrush>,
    style: &style::properties::ComputedValues,
    scale: f32,
    text: &str,
) -> f32 {
    let Some(font_data) = layout
        .lines()
        .next()
        .and_then(|l| l.runs().next())
        .map(|r| r.font().data.clone())
    else {
        return 0.0;
    };
    let mut fcx = blitz_dom::build_single_font_ctx(font_data.as_ref());
    let mut lcx = parley::LayoutContext::<blitz_dom::node::TextBrush>::new();
    let mut builder = lcx.ranged_builder(&mut fcx, text, scale, false);
    builder.push_default(parley::StyleProperty::FontSize(
        style.get_font().font_size.computed_size().px(),
    ));
    let built = builder.build(text);
    built.calculate_content_widths().max / scale
}

#[cfg(test)]
mod svg_shape_alpha_tests {
    use super::svg_shape_alpha;
    use anyrender_svg::usvg;

    fn alpha(svg: &str, w: u32, h: u32) -> Vec<u8> {
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).expect("svg");
        svg_shape_alpha(&tree, w, h, &Default::default()).expect("alpha")
    }

    /// A stroke-only SVG is opaque along its stroke (the filled paths alone gave nothing), and
    /// a masked fill transparent where the mask is.
    #[test]
    fn strokes_and_masks_count() {
        let a = alpha(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect x="10" y="10" width="80" height="80" fill="none" stroke="black" stroke-width="10"/></svg>"#,
            100,
            100,
        );
        assert!(a[50 * 100 + 10] > 200, "on the stroke");
        assert_eq!(a[50 * 100 + 50], 0, "inside the stroke");
        let a = alpha(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><mask id="m"><rect width="50" height="100" fill="white"/></mask><rect width="100" height="100" fill="black" mask="url(#m)"/></svg>"#,
            200,
            100,
        );
        assert!(a[50 * 200 + 40] > 200, "left half, scaled to 200px wide");
        assert_eq!(a[50 * 200 + 150], 0, "masked out");
    }

    #[test]
    fn unpremultiply_lut_exact_8bit_parity() {
        let mut block = Vec::with_capacity(256 * 256 * 4);
        for a in 0u32..=255 {
            for c in 0u32..=255 {
                let mut px = [c as u8, c as u8, c as u8, a as u8];
                super::unpremultiply(&mut px);
                let expected = if a == 0 || a == 255 {
                    c as u8
                } else {
                    ((c * 255 + a / 2) / a).min(255) as u8
                };
                assert_eq!(px[0], expected, "scalar mismatch for c={c}, a={a}");
                assert_eq!(px[1], expected);
                assert_eq!(px[2], expected);
                assert_eq!(px[3], a as u8);
                block.extend_from_slice(&[c as u8, c as u8, c as u8, a as u8]);
            }
        }
        // Exercise the 16-pixel NEON fast path over all 65,536 (c, a) pairs.
        super::unpremultiply(&mut block);
        for a in 0u32..=255 {
            for c in 0u32..=255 {
                let off = ((a * 256 + c) * 4) as usize;
                let expected = if a == 0 || a == 255 {
                    c as u8
                } else {
                    ((c * 255 + a / 2) / a).min(255) as u8
                };
                assert_eq!(block[off], expected, "NEON mismatch for c={c}, a={a}");
                assert_eq!(block[off + 1], expected);
                assert_eq!(block[off + 2], expected);
                assert_eq!(block[off + 3], a as u8);
            }
        }
    }

    #[test]
    fn parse_css_canvas_filter_cases() {
        assert!(super::parse_css_canvas_filter("blur(4px) brightness(120%) contrast(0.8)").is_some());
        assert!(super::parse_css_canvas_filter("grayscale(1) sepia(50%) saturate(2) invert(100%) opacity(0.5) hue-rotate(90deg)").is_some());
        assert!(super::parse_css_canvas_filter("url(#my-filter)").is_none());
        assert!(super::parse_css_canvas_filter("none").is_none());
        assert!(super::parse_css_canvas_filter("drop-shadow(2px 2px 4px rgb(0, 0, 0))").is_none());
    }

    #[test]
    fn svg_canvas_image_draws_mathml_link_in_foreign_object_unvisited() {
        super::register_hooks();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="50">
          <foreignObject width="100%" height="100%">
            <div xmlns="http://www.w3.org/1999/xhtml">
              <style>
                a:any-link > mspace { background: rgb(0, 255, 0); }
                a:visited > mspace { background: rgb(255, 0, 0); }
              </style>
              <math xmlns="http://www.w3.org/1998/Math/MathML">
                <a href=""><mspace width="200px" height="50px"/></a>
              </math>
            </div>
          </foreignObject>
        </svg>"#;
        let (rgba, w, h, _charge) = super::svg_canvas_image(svg.as_bytes(), None, &Default::default()).expect("svg");
        assert_eq!((w, h), (200, 50));
        let idx = (25 * w as usize + 100) * 4;
        assert_eq!(&rgba[idx..idx + 4], &[0, 255, 0, 255]);
    }

    #[test]
    fn smil_animated_svg_image_viewbox() {
        use crate::{Area, Backend, Fetcher, Renderer, Snapshot};
        use std::sync::Arc;
        let html = r#"<!doctype html><style>body { margin: 0; }</style><svg width="220" height="120"><rect x="10" y="10" width="200" height="100" fill="red"/><image x="10" y="10" width="200" height="100" preserveAspectRatio="none" href="data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'><set attributeName='viewBox' to='50 0 50 100' begin='0.2s' fill='freeze'/><rect width='50' height='100' fill='red'/><rect x='50' width='50' height='100' fill='rgb(0,128,0)'/></svg>"/></svg>"#;
        let snap = Snapshot {
            base_url: "http://test/".into(),
            html: html.into(),
            width: 220,
            height: 120,
            device_scale_factor: 1.0,
            image_time_ms: 500.0,
            ..Default::default()
        };
        struct NoFetch;
        impl Fetcher for NoFetch {
            fn fetch(&self, _url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
                done(Err("offline".into()));
            }
        }
        let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
        let mut renderer = Renderer::new();
        let (img, _, _) = renderer.render(&snap, Area::Viewport, Backend::Cpu, &fetcher).expect("render");
        let px = |x: u32, y: u32| -> [u8; 4] {
            let off = ((y * 220 + x) * 4) as usize;
            [img.data[off], img.data[off + 1], img.data[off + 2], img.data[off + 3]]
        };
        assert_eq!(px(50, 50), [0, 128, 0, 255]);
        assert_eq!(px(150, 50), [0, 128, 0, 255]);
    }
}

/// pyro: the scroll offsets (`data-pyro-scroll-left`/`-top`) and sticky offsets
/// (`data-pyro-sticky="x y"`) the snapshot wrote, applied to their elements: only elements with
/// the document's nonce (`BaseDocument::engine_attr`), found by an engine walk (no selector sees
/// the reserved family).
fn apply_engine_offsets(doc: &mut blitz_dom::BaseDocument) {
    let mut ids = doc.engine_nodes("data-pyro-scroll-left");
    ids.extend(doc.engine_nodes("data-pyro-scroll-top"));
    ids.extend(doc.engine_nodes("data-pyro-sticky"));
    ids.sort_unstable();
    ids.dedup();
    let number = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
    for id in ids {
        let left = doc.engine_attr(id, "data-pyro-scroll-left").map(|s| number(s));
        let top = doc.engine_attr(id, "data-pyro-scroll-top").map(|s| number(s));
        let sticky = doc.engine_attr(id, "data-pyro-sticky").and_then(|value| {
            let mut parts = value.split(' ').map(number);
            Some((parts.next()??, parts.next()??))
        });
        let Some(node) = doc.get_node_mut(id) else { continue };
        if left.is_some() || top.is_some() {
            *node.scroll_offset_mut() =
                blitz_dom::Point { x: left.flatten().unwrap_or(0.0), y: top.flatten().unwrap_or(0.0) };
        }
        if let Some((x, y)) = sticky {
            node.set_sticky_offset(blitz_dom::Point { x, y });
        }
    }
}
